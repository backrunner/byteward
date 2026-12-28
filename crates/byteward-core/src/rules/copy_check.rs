//! Opt-in, local byte comparison of a selected directory and an independent
//! user-chosen copy. Never called by scanning, ranking or snapshot generation.
//! This checks names and regular-file data, not permissions, xattrs or provenance.
use crate::{model::is_hard_protected_path, scanner::evidence};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::{fs::MetadataExt, fs::OpenOptionsExt, io::AsRawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 1 << 30;
const MAX_NAME_BYTES: usize = 16 << 20;
const MAX_DEPTH: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(60);
const UNAVAILABLE: &str = "无法完整读取两个本机目录，或比对期间文件发生变化，请重新核对";
const UNSUPPORTED: &str = "只核对已下载的本机普通文件，不支持链接、跨卷子目录、凭证或特殊文件";
const TRASH: &str = "副本位于废纸篓中，清倒后会一起丢失，请另选副本";
const OVERLAP: &str = "请选择独立副本，两个目录不能相同或相互包含";
const LIMIT: &str = "目录超过核对上限（1 GiB、10 万项、64 层或 60 秒），请保留并另行核对";

type Check<T> = Result<T, &'static str>;

/// Only a difference between two readable inventories is a mismatch.
/// Unavailable or unsupported paths must not be reported as differing data.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum CheckError {
    Blocked(&'static str),
    Different(String),
}

impl From<&'static str> for CheckError {
    fn from(reason: &'static str) -> Self {
        Self::Blocked(reason)
    }
}

fn difference(reason: &str, relative: &Path) -> CheckError {
    // Render just one relative name. Escape controls (including bidi overrides)
    // so a filename cannot inject extra lines into a warning.
    let name = relative.to_string_lossy();
    CheckError::Different(format!("{reason}「{}」，请保留并检查", name.escape_debug()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
    modified: (i64, i64),
    length: u64,
    directory: bool,
}

impl Stamp {
    fn from(meta: &Metadata) -> Check<Self> {
        if !(meta.is_dir() || meta.is_file() && meta.nlink() == 1) || evidence::is_dataless(meta) {
            return Err(UNSUPPORTED);
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
            length: if meta.is_dir() { 0 } else { meta.len() },
            directory: meta.is_dir(),
        })
    }

    fn at(path: &Path) -> Check<Self> {
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(UNSUPPORTED)?;
        if is_hard_protected_path(path.to_str().ok_or(UNSUPPORTED)?, name) {
            return Err(UNSUPPORTED);
        }
        Self::from(&fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?)
    }

    fn verify(&self, file: &File) -> Check<()> {
        if Self::from(&file.metadata().map_err(|_| UNAVAILABLE)?)? != *self {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    fn open(&self, path: &Path) -> Check<File> {
        // Reject a symlink swap in ANY component before reading. Nonblocking
        // opens also prevent a FIFO substituted after enumeration from hanging.
        let mut flags = libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_NOCTTY;
        if self.directory {
            flags |= libc::O_DIRECTORY;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .map_err(|_| UNAVAILABLE)?;
        self.verify(&file)?;
        Ok(file)
    }
}

fn root_stamp(root: &Path) -> Check<Stamp> {
    if !root.is_absolute() || fs::canonicalize(root).map_err(|_| UNAVAILABLE)?.as_os_str() != root.as_os_str()
    {
        return Err(UNSUPPORTED);
    }
    let stamp = Stamp::at(root)?;
    if !stamp.directory {
        return Err(UNSUPPORTED);
    }
    let dir = stamp.open(root)?;
    let mut volume = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor stays open and fstatfs fills the structure on success.
    let local = unsafe {
        libc::fstatfs(dir.as_raw_fd(), volume.as_mut_ptr()) == 0
            && volume.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
    };
    if !local {
        return Err(UNSUPPORTED);
    }
    Ok(stamp)
}

fn check_time(started: Instant) -> Check<()> {
    if started.elapsed() >= TIMEOUT {
        return Err(LIMIT);
    }
    Ok(())
}

type Inventory = BTreeMap<PathBuf, Stamp>;

fn inventory(root: &Path, stamp: Stamp, started: Instant) -> Check<Inventory> {
    let mut todo = vec![PathBuf::new()];
    let mut items = Inventory::from([(PathBuf::new(), stamp)]);
    let mut size = 0u64;
    let mut names = 0usize;
    while let Some(relative) = todo.pop() {
        let dir = root.join(&relative);
        let handle = items[&relative].open(&dir)?;
        for entry in fs::read_dir(&dir).map_err(|_| UNAVAILABLE)? {
            check_time(started)?;
            let entry = entry.map_err(|_| UNAVAILABLE)?;
            let key = relative.join(entry.file_name());
            names = names.saturating_add(key.as_os_str().len());
            if items.len() > MAX_ENTRIES || names > MAX_NAME_BYTES || key.components().count() > MAX_DEPTH {
                return Err(LIMIT);
            }
            let item = Stamp::at(&entry.path())?;
            if item.device != stamp.device {
                return Err(UNSUPPORTED);
            }
            if item.directory {
                todo.push(key.clone());
            } else {
                size = size.saturating_add(item.length);
                if size > MAX_BYTES {
                    return Err(LIMIT);
                }
            }
            if items.insert(key, item).is_some() {
                return Err(UNAVAILABLE);
            }
        }
        items[&relative].verify(&handle)?;
    }
    Ok(items)
}

/// Compare exact directory entries even on a case-insensitive volume. Collect
/// both inventories before opening any payload file. Empty folders matter too.
pub(super) fn compare(source: &Path, reference: &Path) -> Result<(), CheckError> {
    let started = Instant::now();
    // Emptying the Trash would discard the original and the reference.
    // Check both per-user startup and per-volume Trash spellings.
    if reference.iter().any(|part| {
        let name = part.as_encoded_bytes();
        name.eq_ignore_ascii_case(b".Trash") || name.eq_ignore_ascii_case(b".Trashes")
    }) {
        return Err(TRASH.into());
    }
    let left_root = root_stamp(source)?;
    let right_root = root_stamp(reference)?;
    if source.starts_with(reference) || reference.starts_with(source) || left_root == right_root {
        return Err(OVERLAP.into());
    }
    let left = inventory(source, left_root, started)?;
    let right = inventory(reference, right_root, started)?;
    // Entries are ordered. At the first unequal key the smaller key is
    // missing on the other side, even when the total entry counts match.
    let mut saved = right.iter();
    for (key, l) in &left {
        let Some((other, r)) = saved.next() else {
            return Err(difference("副本中缺少", key));
        };
        if key < other {
            return Err(difference("副本中缺少", key));
        }
        if key > other {
            return Err(difference("原目录中缺少", other));
        }
        if l.directory != r.directory {
            return Err(difference("条目类型不同", key));
        }
        if l.length != r.length {
            return Err(difference("文件大小不同", key));
        }
    }
    if let Some((extra, _)) = saved.next() {
        return Err(difference("原目录中缺少", extra));
    }
    let mut a = vec![0; 64 * 1024];
    let mut b = vec![0; a.len()];
    for ((key, l), (_, r)) in left.iter().zip(&right) {
        if l.directory {
            continue;
        }
        check_time(started)?;
        let mut first = l.open(&source.join(key))?;
        let mut second = r.open(&reference.join(key))?;
        let mut remaining = l.length;
        while remaining != 0 {
            check_time(started)?;
            let n = remaining.min(a.len() as u64) as usize;
            first.read_exact(&mut a[..n]).map_err(|_| UNAVAILABLE)?;
            second.read_exact(&mut b[..n]).map_err(|_| UNAVAILABLE)?;
            if a[..n] != b[..n] {
                l.verify(&first)?;
                r.verify(&second)?;
                return Err(difference("文件内容不同", key));
            }
            remaining -= n as u64;
        }
        l.verify(&first)?;
        r.verify(&second)?;
    }
    // Recheck early files and parent directories too. Directory timestamps
    // catch added/deleted entries, and file ctime catches restored mtimes.
    for (base, items) in [(source, &left), (reference, &right)] {
        for (key, original) in items.iter().rev() {
            check_time(started)?;
            if Stamp::at(&base.join(key))? != *original {
                return Err(UNAVAILABLE.into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("byteward-copy-{id}"));
            for name in ["original", "copy"] {
                fs::create_dir_all(root.join(name)).unwrap();
            }
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn exact_names_empty_directories_and_zero_bytes_count() {
        let fixture = Fixture::new();
        let a = fixture.0.join("original");
        let b = fixture.0.join("copy");
        fs::create_dir(a.join("空目录")).unwrap();
        assert_eq!(
            compare(&a, &b),
            Err(difference("副本中缺少", Path::new("空目录")))
        );
        assert_eq!(
            compare(&b, &a),
            Err(difference("原目录中缺少", Path::new("空目录")))
        );
        fs::create_dir(b.join("空目录")).unwrap();
        fs::write(a.join("file.cache"), []).unwrap();
        fs::write(b.join("File.cache"), []).unwrap();
        assert_eq!(
            compare(&a, &b),
            Err(difference("原目录中缺少", Path::new("File.cache")))
        );
        assert_eq!(
            compare(&b, &a),
            Err(difference("副本中缺少", Path::new("File.cache")))
        );
        fs::remove_file(b.join("File.cache")).unwrap();
        fs::write(b.join("file.cache"), []).unwrap();
        assert_eq!(compare(&a, &b), Ok(()));
        fs::write(b.join("file.cache"), [0]).unwrap();
        assert_eq!(
            compare(&a, &b),
            Err(difference("文件大小不同", Path::new("file.cache")))
        );
        fs::remove_file(a.join("file.cache")).unwrap();
        fs::create_dir(a.join("file.cache")).unwrap();
        assert_eq!(
            compare(&a, &b),
            Err(difference("条目类型不同", Path::new("file.cache")))
        );
    }

    #[test]
    fn report_one_relative_difference_without_rendering_control_characters() {
        let fixture = Fixture::new();
        let a = fixture.0.join("original");
        let b = fixture.0.join("copy");
        for (root, data) in [(&a, b"A"), (&b, b"B")] {
            fs::create_dir(root.join("模块")).unwrap();
            fs::write(root.join("模块/a\n\u{202e}b.js"), data).unwrap();
            fs::write(root.join("模块/z.js"), data).unwrap();
        }
        assert_eq!(
            compare(&a, &b),
            Err(CheckError::Different(
                r"文件内容不同「模块/a\n\u{202e}b.js」，请保留并检查".into()
            ))
        );
    }

    #[test]
    fn enforce_work_limits_before_reading_sparse_or_deep_trees() {
        let fixture = Fixture::new();
        let a = fixture.0.join("original");
        let b = fixture.0.join("copy");
        let sparse = a.join("large");
        File::create(&sparse).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(LIMIT)));
        fs::remove_file(sparse).unwrap();
        let mut deepest = a.clone();
        for _ in 0..=MAX_DEPTH {
            deepest.push("d");
        }
        fs::create_dir_all(deepest).unwrap();
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(LIMIT)));
        assert_eq!(check_time(Instant::now() - TIMEOUT), Err(LIMIT));
    }

    #[test]
    fn a_nested_copy_does_not_bypass_credential_protection() {
        let fixture = Fixture::new();
        let original = fixture.0.join("original");
        for (name, protected) in [
            (".env.production", true),
            ("credentials", true),
            ("signing.p12", true),
            (".environment", false),
        ] {
            let nested = fixture.0.join(name).join("nested/copy");
            fs::create_dir_all(&nested).unwrap();
            let result = if protected {
                Err(CheckError::Blocked(UNSUPPORTED))
            } else {
                Ok(())
            };
            assert_eq!(compare(&original, &nested), result, "{name}");
            assert_eq!(compare(&nested, &original), result, "{name}");
        }
    }

    #[test]
    fn emptying_trash_must_not_remove_the_only_reference() {
        let fixture = Fixture::new();
        let original = fixture.0.join("original");
        fs::write(original.join("item"), b"saved").unwrap();
        for name in [".Trash/copy", ".TRASHES/501/copy", ".trash-old/copy"] {
            let saved = fixture.0.join(name);
            fs::create_dir_all(&saved).unwrap();
            fs::write(saved.join("item"), b"saved").unwrap();
            let expected = if name.starts_with(".trash-old") {
                Ok(())
            } else {
                Err(TRASH.into())
            };
            assert_eq!(compare(&original, &saved), expected);
        }
    }

    #[test]
    fn linked_identical_inodes_and_ancestor_swaps_are_not_independent() {
        let fixture = Fixture::new();
        let a = fixture.0.join("original");
        let b = fixture.0.join("copy");
        let leaf = a.join("data");
        fs::write(&leaf, b"identical").unwrap();
        fs::hard_link(&leaf, b.join("data")).unwrap();
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(UNSUPPORTED)));
        fs::remove_file(b.join("data")).unwrap();

        // An ancestor link pointing back at the very same inode defeats
        // simple metadata equality. O_NOFOLLOW_ANY must still deny the open.
        let stamp = Stamp::at(&leaf).unwrap();
        let moved = fixture.0.join("moved");
        fs::rename(&a, &moved).unwrap();
        symlink(&moved, &a).unwrap();
        assert_eq!(stamp, Stamp::at(&leaf).unwrap());
        assert_eq!(stamp.open(&leaf).unwrap_err(), UNAVAILABLE);
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(UNSUPPORTED)));
    }

    #[test]
    fn special_files_and_protected_names_fail_closed() {
        let fixture = Fixture::new();
        let a = fixture.0.join("original");
        let b = fixture.0.join("copy");
        fs::write(a.join(".env.production"), []).unwrap();
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(UNSUPPORTED)));
        fs::remove_file(a.join(".env.production")).unwrap();
        let fifo = CString::new(a.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: this private test directory owns the NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(compare(&a, &b), Err(CheckError::Blocked(UNSUPPORTED)));
    }
}
