//! Shared, content-free evidence for the space view and targeted cleaner.
//! Masks match macos_fastfs.c except NESTED_MANIFEST (Rust aggregation). Never infer absence from byte
//! percentages: a zero-byte placeholder or a single backup still matters.
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, io};

pub const BACKUP: u32 = 1;
pub const OBJECT: u32 = 2;
pub const DATABASE: u32 = 4;
pub const MODEL: u32 = 8;
pub const PRIVATE: u32 = 16;
pub const INCOMPLETE: u32 = 32;
pub const PERSONAL: u32 = 64;
pub const NESTED_MANIFEST: u32 = 128;
pub const CODE: u32 = 256;
pub const ARCHIVE: u32 = 512;
pub const DOCUMENT_OR_IMAGE: u32 = 1024;
pub const PACKAGE_JSON: u32 = 2048;
pub const LOCAL_EDIT: u32 = 4096;
pub const LOG: u32 = 8192;
pub const OPAQUE: u32 = 16384;
pub const FILE_PROTECTED: u32 = 32768;
pub const PARTIAL_DOWNLOAD: u32 = 1 << 16;
pub const UNKNOWN_DATA: u32 = 1 << 17;
pub const DOWNLOAD_ORIGIN: u32 = 1 << 18;
pub const EXTRA_DATA: u32 = 1 << 19;
pub const LINKED: u32 = 1 << 20;
pub const SPECIAL_FILE: u32 = 1 << 21;
pub const OUTPUT_TREE: u32 = 1 << 26;
pub const APP_BUNDLE: u32 = 1 << 27;
pub const TRASH: u32 = 1 << 28;
pub const VENV_NAME: u32 = 1 << 29;
pub const PY_MODULE: u32 = 1 << 30;
pub const DEPENDENCY_TREE: u32 = 1 << 31;

// Mirror the high bits of bw_project_marker. A lock from another package
// manager and an installation marker from a nested project never count.
const NPM: u32 = 1 << 16;
const PNPM: u32 = 1 << 17;
const YARN: u32 = 1 << 18;
const BUN: u32 = 1 << 19;
const UV: u32 = 1 << 20;
const POETRY: u32 = 1 << 21;
const PIPENV: u32 = 1 << 22;
const PYPROJECT: u32 = 1 << 23;
const PIPFILE: u32 = 1 << 24;
const VENV_CONFIG: u32 = 1 << 28;
const INVALID_INPUT: u32 = 1 << 29;
const JS_RECEIPTS: u32 = (NPM | PNPM | YARN) << 9;

/// Only payload times and Python distribution records propagate up a tree.
/// The installer marker itself always belongs to this directory.
#[derive(Clone, Copy, Debug, Default)]
pub struct Installation {
    pub local_markers: u32,
    pub receipt_ns: u64,
    pub record_ns: u64,
    pub payload_ns: u64,
}

impl Installation {
    pub fn inspect(self, name: &str, project: Project, signals: u32) -> Result<&'static str, &'static str> {
        let markers = project.markers;
        if markers & INVALID_INPUT != 0 {
            return Err("工程清单或锁文件为空、未下载或有多个硬链接，请核对安装来源");
        }
        let (manager, installed) = if name == "node_modules" {
            let locks = markers & (NPM | PNPM | YARN | BUN);
            let manager = match locks {
                NPM => "找到 npm 安装记录，重装前请确认没有手工修改的文件",
                PNPM => "找到 pnpm 安装记录，重装前请确认没有手工修改的文件",
                YARN => "找到 Yarn 安装记录，重装前请确认没有手工修改的文件",
                BUN => return Err("未核实 Bun 安装记录，请确认依赖可以重新安装"),
                _ => return Err("存在多个包管理器的锁文件，请确认实际安装来源"),
            };
            if self.local_markers & JS_RECEIPTS != locks << 9
                || self.receipt_ns == 0
                || signals & PACKAGE_JSON == 0
            {
                return Err("缺少与锁文件匹配的安装记录或包清单，请检查是否有本地依赖");
            }
            (manager, self.receipt_ns)
        } else {
            let manager = match markers & (UV | POETRY | PIPENV) {
                UV if markers & PYPROJECT != 0 => "找到 uv 安装记录，重装前请确认没有手工修改的文件",
                POETRY if markers & PYPROJECT != 0 => "找到 Poetry 安装记录，重装前请确认没有手工修改的文件",
                PIPENV if markers & PIPFILE != 0 => "找到 Pipenv 安装记录，重装前请确认没有手工修改的文件",
                _ => return Err("Python 工程清单与锁文件不匹配或来源不唯一，请检查虚拟环境"),
            };
            if self.local_markers & VENV_CONFIG == 0 || self.receipt_ns == 0 || self.record_ns == 0 {
                return Err("缺少虚拟环境配置或包安装记录，请检查是否有本地文件");
            }
            (manager, self.record_ns)
        };
        if self.payload_ns > installed
            || project.input_ns > installed
            || project.modified > (installed / 1_000_000_000) as i64
        {
            return Err("工程或依赖文件晚于安装记录，可能有未保存到其他位置的改动");
        }
        Ok(manager)
    }
}

/// Limit additional metadata reads for a targeted project scan. Full scans
/// use the same bound so a selection can be verified before moving it.
pub const MAX_ACTIVITY_ENTRIES: u64 = 4096;
// Directory-local project markers and propagated tree evidence are separate
// bit fields. Mirror BW_SOURCE_SHIFT and BW_TREE_SOURCE_SHIFT in the scanner.
const SOURCE_SHIFT: u32 = 12;
const TREE_SOURCE_SHIFT: u32 = 22;
pub const UNVERIFIED_PROJECT: u32 = 1 << 30;
const ENVIRONMENT_ROOT: u32 = 1 << 31;

extern "C" {
    fn bw_file_locked(flags: u32) -> bool;
    fn bw_path_evidence(path: *const libc::c_char, file_id: u64, flags: u32) -> u32;
    fn bw_entry_token(ino: u64, seconds: i64, nanoseconds: i64) -> u64;
    fn bw_directory_signals(name: *const u8, len: u32) -> u32;
    fn bw_artifact_family(name: *const u8, len: u32, fold_case: bool) -> u32;
    fn bw_file_classification(name: *const u8, len: u32) -> u32;
    fn bw_source_family(name: *const u8, len: u32) -> u32;
    fn bw_project_marker(name: *const u8, len: u32, is_dir: bool) -> u32;
}

pub(crate) fn is_dataless(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    // SF_DATALESS is not exposed by the libc crate.
    meta.st_flags() & 0x4000_0000 != 0
}

pub(crate) fn is_protected(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    unsafe { bw_file_locked(meta.st_flags()) }
}

pub(crate) fn path_signals(path: &Path, meta: &fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
        return INCOMPLETE;
    };
    unsafe { bw_path_evidence(path.as_ptr(), meta.ino(), meta.st_flags()) }
}

pub(crate) fn file_change_token(meta: &fs::Metadata) -> u64 {
    unsafe { bw_entry_token(meta.ino(), meta.ctime(), meta.ctime_nsec()) }
}

/// A standalone scan has no parent summaries. Inherit only evidence from
/// the names on the path, never an unrelated sibling's contents.
pub fn ancestor_signals(path: &Path) -> u32 {
    let Some(parent) = path.parent() else { return 0 };
    let home = std::env::var_os("HOME");
    let relative = home
        .as_ref()
        .and_then(|root| parent.strip_prefix(root).ok())
        .unwrap_or(parent);
    relative.iter().fold(0, |flags, part| {
        let bytes = part.as_encoded_bytes();
        // SAFETY: the classifier reads at most this component's byte length.
        flags | unsafe { bw_directory_signals(bytes.as_ptr(), bytes.len() as u32) }
    })
}

pub fn directory_signals(name: &str) -> u32 {
    // SAFETY: the C entry point uses the given length and pads short names.
    unsafe { bw_directory_signals(name.as_ptr(), name.len() as u32) }
}

pub fn classify(name: &str) -> (usize, u32) {
    // The classifiers take a bounded byte slice, not a NUL-terminated string.
    let bits = unsafe { bw_file_classification(name.as_ptr(), name.len() as u32) };
    ((bits & 7) as usize, bits >> 8)
}

pub fn project_marker(name: &str, is_dir: bool) -> u32 {
    unsafe { bw_project_marker(name.as_ptr(), name.len() as u32, is_dir) }
}

fn source_family(name: &str) -> u32 {
    if classify(name).0 != super::arena::EXT_BUCKET_SOURCE {
        return 0;
    }
    // SAFETY: the classifier only reads the provided byte slice.
    unsafe { bw_source_family(name.as_ptr(), name.len() as u32) }
}

fn independent(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.nlink() == 1 && meta.blocks() > 0 && meta.mtime() > 0 && !is_dataless(meta)
}

/// The low byte records manifest families. Bits 8..11 record lock files.
/// A lock file alone is insufficient to establish a reproducible build.
#[derive(Clone, Copy, Debug, Default)]
pub struct Project {
    pub markers: u32,
    pub token: u64,
    pub source_token: u64,
    pub modified: i64,
    pub input_ns: u64,
    pub unverified: bool,
}

impl Project {
    pub(crate) fn observe_meta(&mut self, name: &str, meta: &fs::Metadata) {
        if name.eq_ignore_ascii_case("pyvenv.cfg") {
            self.markers |= ENVIRONMENT_ROOT;
        }
        if !meta.is_file() && !meta.is_dir() {
            return;
        }
        let marker = project_marker(name, meta.is_dir());
        let source_dir = meta.is_dir() && matches!(name, "src" | "Sources");
        let family = if independent(meta) { source_family(name) } else { 0 };
        self.markers |= family << SOURCE_SHIFT;
        if marker & 0xffff != 0 || source_dir || family != 0 {
            self.token = self.token.wrapping_add(file_change_token(meta));
            if marker & 0x0f0f != 0 && !independent(meta) {
                self.markers |= INVALID_INPUT;
            }
        }
        if self.observe_entry(name, meta.is_dir(), meta.mtime(), marker) {
            let ns = meta
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.mtime_nsec());
            self.input_ns = self.input_ns.max(ns.max(0) as u64);
        }
    }

    pub fn observe(&mut self, name: &str, is_dir: bool, modified: i64) {
        self.observe_entry(name, is_dir, modified, project_marker(name, is_dir));
        if !is_dir {
            self.markers |= source_family(name) << SOURCE_SHIFT;
        }
    }

    fn observe_entry(&mut self, name: &str, is_dir: bool, modified: i64, marker: u32) -> bool {
        let source = if is_dir {
            matches!(name, "src" | "Sources")
        } else {
            classify(name).0 == super::arena::EXT_BUCKET_SOURCE
        };
        if marker & 0xffff != 0 || source {
            self.markers |= marker;
            self.modified = self.modified.max(modified);
            return true;
        }
        false
    }

    pub fn has_pyproject(self) -> bool {
        self.markers & PYPROJECT != 0
    }

    pub fn is_environment(self) -> bool {
        self.markers & ENVIRONMENT_ROOT != 0
    }

    pub fn has_manifest(self) -> bool {
        self.markers & 0xff != 0
    }

    pub fn matches(self, name: &str) -> bool {
        self.markers & family(name) != 0
    }

    pub fn has_source(self, name: &str) -> bool {
        self.markers & INVALID_INPUT == 0 && (self.markers >> SOURCE_SHIFT) & family(name) != 0
    }

    pub(super) fn add_source_tree(&mut self, signals: u32, token: u64) {
        self.markers |= ((signals >> TREE_SOURCE_SHIFT) & 0x0f) << SOURCE_SHIFT;
        self.source_token = self.source_token.wrapping_add(token);
    }

    pub fn locked(self, name: &str) -> bool {
        self.matches(name) && (self.markers >> 8) & family(name) != 0
    }

    /// A file edit need not touch the parent directory. For a targeted scan
    /// without a full arena, check conventional source trees once per project.
    /// Bound the extra work and abstain on an unreadable or oversized tree.
    pub fn check_activity(&mut self, project: &Path, now: i64) {
        let cutoff = now - crate::model::policy::PROJECT_WINDOW;
        if self.modified > cutoff || !self.has_manifest() {
            return;
        }
        if self.inspect_sources(project, cutoff).is_err() {
            self.unverified = true;
        }
    }

    fn inspect_sources(&mut self, project: &Path, cutoff: i64) -> io::Result<()> {
        let device = fs::symlink_metadata(project)?.dev();
        let mut remaining = MAX_ACTIVITY_ENTRIES;
        for name in ["src", "Sources"] {
            let path = project.join(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() || meta.dev() != device => {
                    return Err(io::Error::other("unverified source directory"));
                }
                Ok(meta) if !meta.is_dir() => continue,
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            }
            let mut todo = vec![path];
            while let Some(dir) = todo.pop() {
                for entry in fs::read_dir(&dir)? {
                    remaining = remaining
                        .checked_sub(1)
                        .ok_or_else(|| io::Error::other("source activity budget exhausted"))?;
                    let entry = entry?;
                    let meta = entry.metadata()?;
                    if meta.dev() != device {
                        return Err(io::Error::other("source tree crosses device boundary"));
                    }
                    self.source_token = self.source_token.wrapping_add(file_change_token(&meta));
                    if meta.is_symlink() {
                        continue;
                    }
                    if independent(&meta) {
                        let file = entry.file_name();
                        if let Some(name) = file.to_str() {
                            self.markers |= source_family(name) << SOURCE_SHIFT;
                        }
                    }
                    self.modified = self.modified.max(meta.mtime());
                    if self.modified > cutoff {
                        return Ok(());
                    }
                    if meta.is_dir() {
                        todo.push(entry.path());
                    }
                }
            }
        }
        Ok(())
    }

    // Only needed when the scan starts inside a project, without a parent node.
    pub fn for_root(path: &Path) -> Self {
        let mut project = Self::default();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if family(name) == 0 {
            return project;
        }
        if let Some(parent) = path.parent() {
            let Ok(entries) = fs::read_dir(parent) else {
                return project;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    project.unverified = true;
                    continue;
                };
                let file = entry.file_name();
                let Some(name) = file.to_str() else {
                    project.unverified = true;
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    project.unverified = true;
                    continue;
                };
                project.observe_meta(name, &meta);
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            project.check_activity(parent, now);
        }
        project
    }
}

pub fn family(name: &str) -> u32 {
    // SAFETY: as for directory_signals, the name is a bounded byte slice.
    unsafe { bw_artifact_family(name.as_ptr(), name.len() as u32, false) }
}
