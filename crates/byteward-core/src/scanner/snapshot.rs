use crate::model::features::fnv1a_32;
use crate::scanner::arena::{
    COMP_FLAG_IS_DIR, ProgressiveArena,
};
use crate::scanner::{bw_dir_batch_summary_t, bw_fsevents_current_id, bw_fsevents_replay_since, bw_scan_dir_fast_batch, BWVolumeProfile};
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const SNAPSHOT_MAGIC: [u8; 8] = *b"BWCACHE2";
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
    cached_verdict: u32,
    pad0: u32,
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
    if let Some(parent) = dst_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let mut nodes_vec: Vec<PersistedNode> = Vec::with_capacity(count);
    let mut str_blob: Vec<u8> = Vec::with_capacity(count * 16);

    for idx in 0..count {
        let Some(live) = arena.get_raw(idx as u32) else {
            return;
        };
        if live.is_deleted.load(Ordering::Relaxed) {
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
            cached_verdict: live.cached_verdict.load(Ordering::Relaxed),
            pad0: 0,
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
        let _ = fs::rename(&tmp_path, &dst_path);
    }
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
                }
            }
        }
    }

    let c_root = CString::new(root_str).ok()?;
    let mut collector = ReplayCollector {
        dirty_dirs: HashSet::with_capacity(64),
        aborted: false,
    };
    let current_event_id = unsafe { bw_fsevents_current_id() };
    if current_event_id > hdr.fsevents_id {
        let rc = unsafe {
            bw_fsevents_replay_since(
                c_root.as_ptr(),
                hdr.fsevents_id,
                &mut collector as *mut ReplayCollector as *mut libc::c_void,
                on_fsevent_dirty,
            )
        };
        if rc != 0 || collector.aborted {
            return None;
        }
    }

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
        let parent_opt = if pn.parent_id == u32::MAX {
            None
        } else {
            Some(pn.parent_id)
        };
        let is_dir = (pn.comp_flags & COMP_FLAG_IS_DIR) != 0;
        let id = arena.alloc_node(parent_opt, name_str, pn.depth, is_dir, false, pn.path_ctx_flags, 0)?;
        let live = arena.get_raw(id)?;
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
        live.latest_mtime.store(pn.latest_mtime, Ordering::Relaxed);
        live.cached_verdict.store(pn.cached_verdict, Ordering::Relaxed);
        for b in 0..8 {
            live.comp.bucket_bytes[b].store(pn.bucket_bytes[b], Ordering::Relaxed);
            live.comp.bucket_counts[b].store(pn.bucket_counts[b], Ordering::Relaxed);
        }
        live.comp.stale_90d_bytes.store(pn.stale_90d_bytes, Ordering::Relaxed);
        live.comp.stale_180d_bytes.store(pn.stale_180d_bytes, Ordering::Relaxed);
        live.comp.max_single_file_bytes.store(pn.max_single_file_bytes, Ordering::Relaxed);
    }

    // 3. Apply FSEvents incremental dirty-directory patches!
    if !collector.dirty_dirs.is_empty() {
        let mut buf = vec![0u8; 131_072 + 64];
        let cutoff_90d = now_unix - 90 * 86_400;
        let cutoff_180d = now_unix - 180 * 86_400;

        for dirty_path in &collector.dirty_dirs {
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
            let mut new_subdirs_found = false;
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
                _flags: u32,
            ) {
                unsafe {
                    let c = &mut *(raw_ctx as *mut CheckCtx<'_>);
                    let slice = std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                    let Ok(sname) = std::str::from_utf8(slice) else { return };
                    let mut matched = None;
                    for ch in c.arena.children_of(c.dir_id) {
                        if ch.is_dir() && c.arena.node_name(ch) == sname {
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
            if rc < 0 || cctx.unknown_subdir {
                return None;
            }
            new_subdirs_found |= cctx.unknown_subdir;
            if new_subdirs_found {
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

            // Hide stale materialized file children of this dirty directory since own_small folded all current files
            for ch in arena.children_of(dir_id) {
                if !ch.is_dir() {
                    ch.is_deleted.store(true, Ordering::Release);
                }
            }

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
                if summary.latest_mtime > 0 {
                    anc.latest_mtime.fetch_max(summary.latest_mtime, Ordering::Relaxed);
                }
                anc.cached_verdict.store(0, Ordering::Relaxed);
                cur = anc.parent_id;
            }
        }
    }

    arena.fsevents_id.store(current_event_id, Ordering::Release);
    arena.from_incremental_cache.store(true, Ordering::Release);
    arena.is_scanning.store(false, Ordering::Release);
    arena
        .scan_duration_ms
        .store(started.elapsed().as_millis() as u64, Ordering::Release);

    // Refresh persisted cache timestamp & eventId if we applied dirty deltas
    if !collector.dirty_dirs.is_empty() {
        let arena_clone = Arc::clone(&arena);
        std::thread::spawn(move || {
            save_arena_snapshot(&arena_clone);
        });
    }

    Some(arena)
}
