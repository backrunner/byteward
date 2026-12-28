use crate::model::features::fnv1a_32;
use crate::scanner::arena::{COMP_FLAG_IS_DIR, ProgressiveArena};
use crate::scanner::evidence;
use std::os::unix::fs::MetadataExt;
use crate::scanner::{bw_dir_batch_summary_t, bw_fsevents_current_id, bw_fsevents_replay_since, bw_scan_dir_fast_batch, BWVolumeProfile};
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// Earlier summaries cannot distinguish nested dependencies from build subfolders.
const SNAPSHOT_MAGIC: [u8; 8] = *b"BWCACH10";
const SNAPSHOT_MAX_AGE_SECS: i64 = 7 * 86_400; // 7 days
const MIN_NODES_TO_CACHE: usize = 256;
const MAX_INCREMENTAL_DIRTY_DIRS: usize = 512;

#[repr(C)]
#[derive(Clone, Copy)]
struct SnapshotHeader {
    magic: [u8; 8],
    node_count: u32,
    str_blob_len: u32,
    fsevents_id: u64,
    saved_unix_sec: i64,
    volume_total_bytes: u64,
    volume_used_bytes: u64,
    volume_purgeable_bytes: u64,
    volume_vm_bytes: u64,
    is_volume_root_scan: u32,
    root_path_len: u32,
    volume_uuid: [u8; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PersistedNode {
    parent_id: u32,
    name_blob_off: u32,
    name_len: u16,
    depth: u16,
    comp_flags: u16,
    path_ctx_flags: u16,
    size_bytes: u64,
    shared_bytes: u64,
    purgeable_bytes: u64,
    own_total_bytes: u64,
    own_small_files_bytes: u64,
    own_small_files_count: u32,
    own_file_count: u32,
    file_count: u64,
    dir_count: u64,
    latest_mtime: i64,
    evidence: u32,
    project_markers: u32,
    project_token: u64,
    receipt_ns: u64,
    record_ns: u64,
    payload_ns: u64,
    project_mtime_ns: u64,
    change_token: u64,
    bucket_bytes: [u64; 8],
    bucket_counts: [u32; 8],
    stale_90d_bytes: u64,
    stale_180d_bytes: u64,
    max_single_file_bytes: u64,
}

fn snapshot_file_path(volume_uuid: &str, root_path: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let cache_dir = PathBuf::from(home).join("Library/Caches/com.byteward.macos/snapshots");
    let key_str = format!("{}::{}", volume_uuid, root_path);
    let h1 = fnv1a_32(key_str.as_bytes());
    let h2 = fnv1a_32(root_path.as_bytes());
    Some(cache_dir.join(format!("snap_{:08x}_{:08x}.bwcache", h1, h2)))
}

/// Saves a completed `ProgressiveArena` as a flat zero-pointer binary file asynchronously.
pub fn save_arena_snapshot(arena: &ProgressiveArena) {
    let count = arena.len();
    let fsevents_id = arena.fsevents_id.load(Ordering::Relaxed);
    if count < MIN_NODES_TO_CACHE || fsevents_id == 0 {
        return;
    }
    let Some(dst_path) = snapshot_file_path(&arena.volume_uuid, &arena.root_path) else {
        return;
    };
    write_snapshot(arena, &dst_path);
}

fn write_snapshot(arena: &ProgressiveArena, dst_path: &Path) {
    let count = arena.len();
    let fsevents_id = arena.fsevents_id.load(Ordering::Acquire);
    if let Some(parent) = dst_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let mut nodes_vec: Vec<PersistedNode> = Vec::with_capacity(count);
    let mut str_blob: Vec<u8> = Vec::with_capacity(count * 16);

    for idx in 0..count {
        let Some(live) = arena.get_raw(idx as u32) else {
            return;
        };
        if live.is_deleted.load(Ordering::Relaxed) || live.pending_work.load(Ordering::Acquire) != 0 {
            // Skip caching partially pruned arenas; next clean scan will refresh
            return;
        }
        let s = arena.node_name(live).as_bytes();
        let name_blob_off = str_blob.len() as u32;
        str_blob.extend_from_slice(s);

        let mut bucket_bytes = [0u64; 8];
        let mut bucket_counts = [0u32; 8];
        for b in 0..8 {
            bucket_bytes[b] = live.comp.bucket_bytes[b].load(Ordering::Relaxed);
            bucket_counts[b] = live.comp.bucket_counts[b].load(Ordering::Relaxed);
        }

        nodes_vec.push(PersistedNode {
            parent_id: live.parent_id,
            name_blob_off,
            name_len: s.len() as u16,
            depth: live.depth,
            comp_flags: live.comp.comp_flags.load(Ordering::Relaxed),
            path_ctx_flags: live.path_ctx_flags,
            size_bytes: live.size_bytes.load(Ordering::Relaxed),
            shared_bytes: live.shared_bytes.load(Ordering::Relaxed),
            purgeable_bytes: live.purgeable_bytes.load(Ordering::Relaxed),
            own_total_bytes: live.own_total_bytes.load(Ordering::Relaxed),
            own_small_files_bytes: live.own_small_files_bytes.load(Ordering::Relaxed),
            own_small_files_count: live.own_small_files_count.load(Ordering::Relaxed),
            own_file_count: live.own_file_count.load(Ordering::Relaxed),
            file_count: live.file_count.load(Ordering::Relaxed),
            dir_count: live.dir_count.load(Ordering::Relaxed),
            latest_mtime: live.latest_mtime.load(Ordering::Relaxed),
            evidence: live.comp.evidence.load(Ordering::Relaxed),
            project_markers: live.comp.project_markers.load(Ordering::Relaxed),
            project_token: live.comp.project_token.load(Ordering::Relaxed),
            receipt_ns: live.comp.receipt_ns.load(Ordering::Relaxed),
            record_ns: live.comp.record_ns.load(Ordering::Relaxed),
            payload_ns: live.comp.payload_ns.load(Ordering::Relaxed),
            project_mtime_ns: live.comp.project_mtime_ns.load(Ordering::Relaxed),
            change_token: live.comp.change_token.load(Ordering::Relaxed),
            bucket_bytes,
            bucket_counts,
            stale_90d_bytes: live.comp.stale_90d_bytes.load(Ordering::Relaxed),
            stale_180d_bytes: live.comp.stale_180d_bytes.load(Ordering::Relaxed),
            max_single_file_bytes: live.comp.max_single_file_bytes.load(Ordering::Relaxed),
        });
    }

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut uuid_bytes = [0u8; 64];
    let ub = arena.volume_uuid.as_bytes();
    let copy_u = ub.len().min(63);
    uuid_bytes[..copy_u].copy_from_slice(&ub[..copy_u]);

    let root_bytes = arena.root_path.as_bytes();
    let hdr = SnapshotHeader {
        magic: SNAPSHOT_MAGIC,
        node_count: nodes_vec.len() as u32,
        str_blob_len: str_blob.len() as u32,
        fsevents_id,
        saved_unix_sec: now_unix,
        volume_total_bytes: arena.volume_total_bytes,
        volume_used_bytes: arena.volume_used_bytes,
        volume_purgeable_bytes: arena.volume_purgeable_bytes,
        volume_vm_bytes: arena.volume_vm_bytes,
        is_volume_root_scan: if arena.is_volume_root_scan { 1 } else { 0 },
        root_path_len: root_bytes.len() as u32,
        volume_uuid: uuid_bytes,
    };

    let hdr_size = std::mem::size_of::<SnapshotHeader>();
    let nodes_byte_len = nodes_vec.len() * std::mem::size_of::<PersistedNode>();
    let total_size = hdr_size + root_bytes.len() + nodes_byte_len + str_blob.len();

    let mut file_bytes = Vec::with_capacity(total_size);
    unsafe {
        file_bytes.extend_from_slice(std::slice::from_raw_parts(
            &hdr as *const SnapshotHeader as *const u8,
            hdr_size,
        ));
        file_bytes.extend_from_slice(root_bytes);
        file_bytes.extend_from_slice(std::slice::from_raw_parts(
            nodes_vec.as_ptr() as *const u8,
            nodes_byte_len,
        ));
        file_bytes.extend_from_slice(&str_blob);
    }

    let tmp_path = dst_path.with_extension("bwcache.tmp");
    if fs::write(&tmp_path, &file_bytes).is_ok() {
        let _ = fs::rename(&tmp_path, dst_path);
    }
}

/// An unavailable or incomplete journal cannot certify a cached subtree.
pub(crate) fn pending_changes(root_str: &str, since_id: u64) -> Option<(u64, HashSet<String>)> {
    // 1. Query macOS FSEvents persistent kernel journal BEFORE materializing nodes!
    struct ReplayCollector {
        dirty_dirs: HashSet<String>,
        aborted: bool,
    }

    extern "C" fn on_fsevent_dirty(
        raw_ctx: *mut libc::c_void,
        raw_path: *const libc::c_char,
        must_rescan_subdirs: i32,
        wrapped_or_root_changed: i32,
    ) {
        unsafe {
            let col = &mut *(raw_ctx as *mut ReplayCollector);
            if col.aborted {
                return;
            }
            if wrapped_or_root_changed != 0 || must_rescan_subdirs != 0 {
                // Coalesced subtree event or journal wrap -> fall back to clean progressive scan
                col.aborted = true;
                return;
            }
            if !raw_path.is_null() {
                if let Ok(s) = CStr::from_ptr(raw_path).to_str() {
                    let trimmed = s.trim_end_matches('/');
                    let norm = if trimmed.is_empty() { "/" } else { trimmed };
                    col.dirty_dirs.insert(norm.to_string());
                    if col.dirty_dirs.len() > MAX_INCREMENTAL_DIRTY_DIRS {
                        col.aborted = true;
                    }
                } else { col.aborted = true; }
            } else { col.aborted = true; }
        }
    }

    let c_root = CString::new(root_str).ok()?;
    let mut collector = ReplayCollector {
        dirty_dirs: HashSet::with_capacity(64),
        aborted: false,
    };
    let current_event_id = unsafe { bw_fsevents_current_id() };
    if since_id == 0 || current_event_id < since_id { return None; }
    if current_event_id > since_id {
        let rc = unsafe {
            bw_fsevents_replay_since(
                c_root.as_ptr(),
                since_id,
                &mut collector as *mut ReplayCollector as *mut libc::c_void,
                on_fsevent_dirty,
            )
        };
        if rc != 0 || collector.aborted {
            return None;
        }
    }

    Some((current_event_id, collector.dirty_dirs))
}

/// Attempts `< 80ms` warm load from `.bwcache` + macOS `FSEvents` dirty-directory incremental replay!
/// Returns `Some(Arc<ProgressiveArena>)` ONLY when FSEvents confirms bounded, clean incremental sync.
pub fn try_load_incremental_arena(
    canonical_root: &Path,
    vol: &BWVolumeProfile,
) -> Option<Arc<ProgressiveArena>> {
    let started = Instant::now();
    let root_str = canonical_root.to_str()?;
    let snap_path = snapshot_file_path(&vol.volume_uuid, root_str)?;
    let raw = fs::read(&snap_path).ok()?;
    let (arena, changed) = restore_snapshot(&raw, root_str, vol, pending_changes)?;
    arena.scan_duration_ms.store(started.elapsed().as_millis() as u64, Ordering::Release);
    if changed {
        let copy = Arc::clone(&arena);
        std::thread::spawn(move || save_arena_snapshot(&copy));
    }
    Some(arena)
}

fn restore_snapshot(
    raw: &[u8],
    root_str: &str,
    vol: &BWVolumeProfile,
    changes: impl FnOnce(&str, u64) -> Option<(u64, HashSet<String>)>,
) -> Option<(Arc<ProgressiveArena>, bool)> {
    let hdr_size = std::mem::size_of::<SnapshotHeader>();
    if raw.len() < hdr_size {
        return None;
    }

    let hdr: SnapshotHeader = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const SnapshotHeader) };
    if hdr.magic != SNAPSHOT_MAGIC || hdr.node_count == 0 || hdr.fsevents_id == 0 {
        return None;
    }

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if now_unix.saturating_sub(hdr.saved_unix_sec) > SNAPSHOT_MAX_AGE_SECS {
        return None;
    }

    let saved_uuid = CStr::from_bytes_until_nul(&hdr.volume_uuid)
        .ok()?
        .to_str()
        .ok()?;
    if saved_uuid != vol.volume_uuid {
        return None;
    }

    let root_end = hdr_size + (hdr.root_path_len as usize);
    let nodes_byte_len = (hdr.node_count as usize) * std::mem::size_of::<PersistedNode>();
    let nodes_end = root_end + nodes_byte_len;
    let str_end = nodes_end + (hdr.str_blob_len as usize);
    if raw.len() != str_end {
        return None;
    }

    let saved_root = std::str::from_utf8(&raw[hdr_size..root_end]).ok()?;
    if saved_root != root_str {
        return None;
    }

    let (current_event_id, dirty_dirs) = changes(root_str, hdr.fsevents_id)?;

    // 2. Restore flat binary nodes into ProgressiveArena in ~5-15ms!
    let arena = Arc::new(ProgressiveArena::new(
        root_str.to_string(),
        vol.volume_uuid.clone(),
        hdr.is_volume_root_scan != 0,
        vol.total_bytes,
        vol.used_bytes,
        vol.purgeable_bytes,
        vol.vm_swap_bytes,
    ));

    let str_blob = &raw[nodes_end..str_end];
    let nodes_ptr = raw[root_end..nodes_end].as_ptr() as *const PersistedNode;

    for i in 0..(hdr.node_count as usize) {
        let pn: PersistedNode = unsafe { std::ptr::read_unaligned(nodes_ptr.add(i)) };
        let s_start = pn.name_blob_off as usize;
        let s_end = s_start + (pn.name_len as usize);
        if s_end > str_blob.len() {
            return None;
        }
        let name_str = std::str::from_utf8(&str_blob[s_start..s_end]).ok()?;
        if i == 0 {
            if pn.parent_id != u32::MAX || pn.depth != 0 { return None; }
        } else if (pn.parent_id as usize) >= i || name_str.contains('/')
            || name_str.is_empty() || matches!(name_str, "." | "..") {
            return None;
        }
        let parent_opt = if pn.parent_id == u32::MAX {
            None
        } else {
            Some(pn.parent_id)
        };
        let is_dir = (pn.comp_flags & COMP_FLAG_IS_DIR) != 0;
        let id = arena.alloc_node(parent_opt, name_str, pn.depth, is_dir, pn.latest_mtime, pn.path_ctx_flags)?;
        let live = arena.get_raw(id)?;
        live.pending_work.store(0, Ordering::Relaxed);
        live.comp.comp_flags.store(pn.comp_flags, Ordering::Relaxed);
        live.size_bytes.store(pn.size_bytes, Ordering::Relaxed);
        live.shared_bytes.store(pn.shared_bytes, Ordering::Relaxed);
        live.purgeable_bytes.store(pn.purgeable_bytes, Ordering::Relaxed);
        live.own_total_bytes.store(pn.own_total_bytes, Ordering::Relaxed);
        live.own_small_files_bytes.store(pn.own_small_files_bytes, Ordering::Relaxed);
        live.own_small_files_count.store(pn.own_small_files_count, Ordering::Relaxed);
        live.own_file_count.store(pn.own_file_count, Ordering::Relaxed);
        live.file_count.store(pn.file_count, Ordering::Relaxed);
        live.dir_count.store(pn.dir_count, Ordering::Relaxed);
        live.comp.evidence.store(pn.evidence, Ordering::Relaxed);
        live.comp.change_token.store(pn.change_token, Ordering::Relaxed);
        live.comp.project_markers.store(pn.project_markers, Ordering::Relaxed);
        live.comp.project_token.store(pn.project_token, Ordering::Relaxed);
        live.comp.receipt_ns.store(pn.receipt_ns, Ordering::Relaxed);
        live.comp.record_ns.store(pn.record_ns, Ordering::Relaxed);
        live.comp.payload_ns.store(pn.payload_ns, Ordering::Relaxed);
        live.comp.project_mtime_ns.store(pn.project_mtime_ns, Ordering::Relaxed);
        for b in 0..8 {
            live.comp.bucket_bytes[b].store(pn.bucket_bytes[b], Ordering::Relaxed);
            live.comp.bucket_counts[b].store(pn.bucket_counts[b], Ordering::Relaxed);
        }
        live.comp.stale_90d_bytes.store(pn.stale_90d_bytes, Ordering::Relaxed);
        live.comp.stale_180d_bytes.store(pn.stale_180d_bytes, Ordering::Relaxed);
        live.comp.max_single_file_bytes.store(pn.max_single_file_bytes, Ordering::Relaxed);
    }

    // 3. Apply FSEvents incremental dirty-directory patches!
    if !dirty_dirs.is_empty() {
        let mut buf = vec![0u8; 131_072 + 64];
        let cutoff_90d = now_unix - 90 * 86_400;
        let cutoff_180d = now_unix - 180 * 86_400;

        // Process children before their parents. A dirty directory can contain
        // a new backup or a changed manifest even if byte counts did not change.
        let mut dirty: Vec<_> = dirty_dirs.iter().collect();
        dirty.sort_unstable_by_key(|p| std::cmp::Reverse(p.len()));
        for dirty_path in dirty {
            let path_obj = Path::new(dirty_path);
            if !path_obj.exists() {
                let _ = arena.prune_paths(std::slice::from_ref(dirty_path));
                continue;
            }

            let Some(dir_id) = arena.find_by_path(dirty_path) else {
                // If a brand-new deep directory hierarchy appeared that wasn't in snapshot,
                // let full progressive scan handle structural additions cleanly
                return None;
            };
            let Some(dir_node) = arena.get_raw(dir_id) else {
                continue;
            };
            if !dir_node.is_dir() {
                continue;
            }

            // Check if any previously recorded child directories were deleted or new subdirs appeared
            struct CheckCtx<'a> {
                arena: &'a ProgressiveArena,
                dir_id: u32,
                seen_children: HashSet<u32>,
                unknown_subdir: bool,
            }

            extern "C" fn on_check_subdir(
                raw_ctx: *mut libc::c_void,
                raw_name: *const libc::c_char,
                name_len: u32,
                _dev: i32,
                _entry_hint: u32,
                _modified: i64,
                child_signals: u32,
            ) {
                unsafe {
                    let c = &mut *(raw_ctx as *mut CheckCtx<'_>);
                    let slice = std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                    let Ok(sname) = std::str::from_utf8(slice) else {
                        c.unknown_subdir = true;
                        return;
                    };
                    let mut matched = None;
                    for ch in c.arena.children_of(c.dir_id) {
                        if ch.is_dir() && c.arena.node_name(ch) == sname {
                            ch.comp.evidence.fetch_or(child_signals, Ordering::Relaxed);
                            matched = Some(ch.id);
                            break;
                        }
                    }
                    if let Some(cid) = matched {
                        c.seen_children.insert(cid);
                    } else {
                        c.unknown_subdir = true;
                    }
                }
            }

            let Ok(c_dirty) = CString::new(dirty_path.as_str()) else {
                continue;
            };
            let mut summary = bw_dir_batch_summary_t::default();
            let mut cctx = CheckCtx {
                arena: &arena,
                dir_id,
                seen_children: HashSet::new(),
                unknown_subdir: false,
            };

            let rc = unsafe {
                bw_scan_dir_fast_batch(
                    -1,
                    c_dirty.as_ptr(),
                    buf.as_mut_ptr() as *mut libc::c_char,
                    131_072,
                    vol.root_dev,
                    vol.apfs_data_dev,
                    root_str == "/",
                    dir_node.depth,
                    crate::model::features::inspect_origin(dir_node.path_ctx_flags),
                    cutoff_90d,
                    cutoff_180d,
                    u64::MAX, // fold own files for fast delta check
                    0,
                    &mut summary,
                    &mut cctx as *mut CheckCtx<'_> as *mut libc::c_void,
                    Some(on_check_subdir),
                    None,
                    None,
                )
            };
            // Replaying one directory cannot reconstruct the volume-wide
            // ownership of shared inodes. Fall back to a complete dedup pass.
            if rc < 0 || cctx.unknown_subdir || summary.has_hardlinks != 0 {
                return None;
            }
            // Prune any child directories that disappeared inside this dirty directory
            for ch in arena.children_of(dir_id) {
                if ch.is_dir() && !cctx.seen_children.contains(&ch.id) {
                    let ch_path = arena.reconstruct_path(ch.id);
                    let _ = arena.prune_paths(&[ch_path]);
                }
            }

            // Propagate own-file byte & count delta up to root!
            let old_own_bytes = dir_node.own_total_bytes.swap(summary.own_total_bytes, Ordering::AcqRel);
            let old_own_files = dir_node.own_file_count.swap(summary.own_file_count, Ordering::AcqRel) as u64;
            dir_node
                .own_small_files_bytes
                .store(summary.own_total_bytes, Ordering::Relaxed);
            dir_node
                .own_small_files_count
                .store(summary.own_file_count, Ordering::Relaxed);

            // This arena is still private. Rebuild the entire composition of the
            // changed directory from its new local summary and surviving subtrees.
            let mut comp = summary.composition(false);
            let meta = fs::symlink_metadata(path_obj).ok()?;
            comp.evidence |= evidence::path_signals(path_obj, &meta);
            let mut modified = summary.latest_mtime.max(meta.mtime());
            for child in arena.children_of(dir_id) {
                if !child.is_dir() {
                    // File bytes were folded into own_small above.
                    child.is_deleted.store(true, Ordering::Release);
                    continue;
                }
                let child_comp = child.comp.snapshot();
                comp.merge_from(&child_comp);
                if child_comp.has_project_manifest {
                    comp.evidence |= evidence::NESTED_MANIFEST;
                }
                modified = modified.max(child.latest_mtime.load(Ordering::Relaxed));
            }
            dir_node.comp.replace_directory(&comp, &summary);
            dir_node.latest_mtime.store(modified, Ordering::Relaxed);

            let new_own_bytes = summary.own_total_bytes;
            let new_own_files = summary.own_file_count as u64;

            let mut cur = dir_id;
            while cur != u32::MAX {
                let Some(anc) = arena.get_raw(cur) else { break };
                if new_own_bytes >= old_own_bytes {
                    anc.size_bytes.fetch_add(new_own_bytes - old_own_bytes, Ordering::Relaxed);
                } else {
                    let diff = old_own_bytes - new_own_bytes;
                    crate::scanner::arena::atomic_saturating_sub(&anc.size_bytes, diff);
                }
                if new_own_files >= old_own_files {
                    anc.file_count.fetch_add(new_own_files - old_own_files, Ordering::Relaxed);
                } else {
                    let diff = old_own_files - new_own_files;
                    crate::scanner::arena::atomic_saturating_sub(&anc.file_count, diff);
                }
                if cur != dir_id {
                    // A size delta cannot prove the composition of an unvisited
                    // ancestor. Do not use it for whole-folder recommendations.
                    anc.latest_mtime.fetch_max(modified, Ordering::Relaxed);
                    anc.comp.evidence.fetch_or(evidence::INCOMPLETE, Ordering::Relaxed);
                }
                cur = anc.parent_id;
            }
        }
    }

    arena.fsevents_id.store(current_event_id, Ordering::Release);
    arena.from_incremental_cache.store(true, Ordering::Release);
    arena.is_scanning.store(false, Ordering::Release);
    Some((arena, !dirty_dirs.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TinyDecisionModel;
    use crate::scanner::{probe_volume, scan_directory_parallel, LiveScanState};

    #[test]
    fn warm_snapshot_replays_evidence_even_when_byte_counts_match() {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let temp = std::env::temp_dir().canonicalize().unwrap().join(format!("byteward-warm-{nonce}"));
        let root = temp.join("workspace");
        let target = root.join("target");
        let child = target.join("deps");
        fs::create_dir_all(&child).unwrap();
        let modules = root.join("node_modules");
        let package = modules.join("table");
        fs::create_dir_all(&package).unwrap();
        let js_manifest = root.join("package.json");
        let lock = root.join("package-lock.json");
        let receipt = modules.join(".package-lock.json");
        let nested = package.join("package.json");
        let js = package.join("index.js");
        for file in [&js_manifest, &lock, &receipt, &nested] {
            fs::write(file, b"{}").unwrap();
        }
        fs::write(&js, vec![7; 131_072]).unwrap();
        let sources = root.join("src");
        let module = sources.join("nested");
        fs::create_dir_all(&module).unwrap();
        let source = module.join("lib.rs");
        fs::write(&source, b"fn demo() {}").unwrap();
        let manifest = root.join("Cargo.toml");
        let object = child.join("example.o");
        fs::write(&manifest, b"[package]").unwrap();
        fs::write(&object, vec![3; 1024 * 128]).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        for path in [&source, &module, &sources, &manifest, &object, &child, &target,
            &js_manifest, &lock, &receipt, &nested, &js, &package, &modules] {
            fs::File::open(path).unwrap().set_modified(old).unwrap();
        }
        let volume = probe_volume(&root).unwrap();
        let state = Arc::new(LiveScanState::default());
        let full = scan_directory_parallel(&root, 2, &state).unwrap();
        full.fsevents_id.store(123, Ordering::Release);
        let path = temp.join("sample.bwcache");
        write_snapshot(&full, &path);
        let raw = fs::read(&path).unwrap();
        let load = |dirty: &[&Path]| {
            restore_snapshot(&raw, root.to_str().unwrap(), &volume, |_, since| {
                assert_eq!(since, 123);
                Some((124, dirty.iter().map(|p| p.to_string_lossy().into_owned()).collect()))
            }).unwrap().0
        };
        let model = TinyDecisionModel::load_embedded();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let target_of = |arena: &ProgressiveArena| {
            arena.snapshot_disk_node(arena.find_by_path(target.to_str().unwrap()).unwrap()).unwrap()
        };
        let cold = target_of(&full);
        let restored_arena = load(&[]);
        let warm = target_of(&restored_arena);
        for arena in [&full, &restored_arena] {
            let root_node = arena.snapshot_disk_node(0).unwrap();
            assert_ne!(root_node.comp.evidence & evidence::OUTPUT_TREE, 0);
            assert_ne!(root_node.comp.evidence & evidence::DEPENDENCY_TREE, 0);
        }
        assert!(model.evaluate_node(&warm).recommended(0.65));
        assert_ne!(cold.comp.change_token, 0);
        assert_eq!(cold.comp.change_token, warm.comp.change_token);
        assert_eq!(cold.comp.parent_project.markers, warm.comp.parent_project.markers);
        assert_eq!(cold.comp.parent_project.modified, warm.comp.parent_project.modified);

        use crate::model::policy::Recovery;
        assert_eq!(model.evaluate_node(&warm).recovery, Recovery::ProjectBuild);
        assert!(model.evaluate_node(&warm).bulk_selectable(0.65));
        assert_eq!(cold.selection_token(now), warm.selection_token(now));

        // Replacing just a sibling source while restoring its mtime must
        // invalidate consent, even when the build itself is unchanged.
        fs::write(&source, b"fn test() {}").unwrap();
        fs::File::open(&source).unwrap().set_modified(old).unwrap();
        let updated = target_of(&load(&[&root, &sources, &module]));
        let fresh = target_of(&scan_directory_parallel(&root, 2, &state).unwrap());
        assert_eq!(cold.comp.change_token, updated.comp.change_token);
        assert_ne!(cold.selection_token(now), updated.selection_token(now));
        assert_eq!(fresh.selection_token(now), updated.selection_token(now));
        assert_eq!(model.evaluate_node(&updated).recovery, Recovery::ProjectBuild);
        fs::write(&source, []).unwrap();
        fs::File::open(&source).unwrap().set_modified(old).unwrap();
        let empty_source = target_of(&load(&[&root, &sources, &module]));
        assert_eq!(model.evaluate_node(&empty_source).recovery, Recovery::MissingSource);
        assert!(!model.evaluate_node(&empty_source).bulk_selectable(0.));
        fs::write(&source, b"fn demo() {}").unwrap();
        fs::File::open(&source).unwrap().set_modified(old).unwrap();

        let installation = |arena: &ProgressiveArena| {
            arena.snapshot_disk_node(arena.find_by_path(modules.to_str().unwrap()).unwrap()).unwrap()
        };
        let first = installation(&full);
        let restored = installation(&load(&[]));
        assert_eq!(first.selection_token(now), restored.selection_token(now));
        assert_eq!(first.comp.parent_project.input_ns, restored.comp.parent_project.input_ns);
        assert_eq!(first.comp.installation.receipt_ns, restored.comp.installation.receipt_ns);
        assert_eq!(first.comp.installation.payload_ns, restored.comp.installation.payload_ns);
        let hint = model.evaluate_node(&restored);
        assert_eq!(hint.recovery, Recovery::InstalledDependency);
        assert!(!hint.bulk_selectable(0.0));

        // Modify the lock alone. The directory size, payload timestamps and
        // classifier features are unchanged, but the installation is now stale.
        fs::write(&lock, b"[]").unwrap();
        fs::File::open(&lock).unwrap().set_modified(old + std::time::Duration::from_millis(10)).unwrap();
        let stale = installation(&load(&[&root]));
        assert_eq!(first.size_bytes, stale.size_bytes);
        assert_eq!(first.comp.change_token, stale.comp.change_token);
        assert_ne!(first.selection_token(now), stale.selection_token(now));
        assert_eq!(model.evaluate_node(&stale).recovery, Recovery::Dependency);
        fs::File::open(&lock).unwrap().set_modified(old).unwrap();
        fs::write(&receipt, []).unwrap();
        fs::File::open(&receipt).unwrap().set_modified(old).unwrap();
        let missing = installation(&load(&[&modules, &root]));
        assert_eq!(missing.comp.installation.receipt_ns, 0);
        assert_eq!(model.evaluate_node(&missing).recovery, Recovery::Dependency);

        // No regular data was added. These entries must still change the
        // safety decision on a partial replay and keep the target size stable.
        use std::os::unix::fs::symlink;
        let entry = child.join("ref");
        symlink(&root, &entry).unwrap();
        let linked = target_of(&load(&[&target, &child]));
        assert_eq!(linked.size_bytes, cold.size_bytes);
        assert_ne!(linked.comp.evidence & evidence::LINKED, 0);
        assert!(!model.evaluate_node(&linked).bulk_selectable(0.0));
        fs::remove_file(&entry).unwrap();
        let backup = child.join("work.bak");
        fs::create_dir(&backup).unwrap();
        let with_backup = target_of(&load(&[&target, &child]));
        assert_eq!(with_backup.size_bytes, cold.size_bytes);
        assert_ne!(with_backup.comp.evidence & evidence::BACKUP, 0);
        fs::remove_dir(&backup).unwrap();

        fs::write(child.join(".env.local"), []).unwrap();
        let incomplete = target_of(&load(&[&child]));
        assert_eq!(incomplete.size_bytes, cold.size_bytes);
        assert_ne!(incomplete.comp.evidence & evidence::INCOMPLETE, 0);
        assert!(!model.evaluate_node(&incomplete).recommended(0.0));
        let replay = target_of(&load(&[&target, &child]));
        assert_ne!(replay.comp.evidence & evidence::PRIVATE, 0);
        assert!(model.evaluate_node(&replay).hard_protected);
        assert_ne!(replay.comp.change_token, cold.comp.change_token);
        let rescanned = scan_directory_parallel(&root, 3, &state).unwrap();
        assert_eq!(replay.comp.change_token, target_of(&rescanned).comp.change_token);
        fs::write(&manifest, b"[package]").unwrap();
        let active = target_of(&load(&[&root]));
        assert!(!model.evaluate_node(&active).recommended(0.0));

        let reject = |bytes: &[u8]| {
            assert!(restore_snapshot(bytes, root.to_str().unwrap(), &volume, |_, _| {
                panic!("invalid snapshot must be rejected before replay")
            }).is_none());
        };
        for n in [0, 7, std::mem::size_of::<SnapshotHeader>() - 1, raw.len() / 2, raw.len() - 1] {
            reject(&raw[..n]);
        }
        let mut legacy = raw.clone();
        for magic in [*b"BWCACHE2", *b"BWCACHE3", *b"BWCACHE4", *b"BWCACHE5", *b"BWCACHE6", *b"BWCACHE7", *b"BWCACHE8", *b"BWCACHE9", *b"BWCACHEX"] {
            legacy[..8].copy_from_slice(&magic);
            reject(&legacy);
        }
        assert!(restore_snapshot(&raw, root.to_str().unwrap(), &volume, |_, _| None).is_none());
        fs::remove_dir_all(temp).unwrap();
    }
}
