pub mod arena;
pub mod dedup;
pub mod evidence;
pub mod snapshot;
pub mod treemap;

use crate::ffi::BWScanProgress;
use crate::model::features::{compute_root_path_ctx_flags, inherit_child_path_ctx_flags};
use crate::telemetry::copy_c_str;
use arena::{
    COMP_FLAG_HAS_GIT, COMP_FLAG_HAS_MANIFEST, COMP_FLAG_IS_CLONE_SHARED, COMP_FLAG_IS_PURGEABLE,
    NodeComposition, ProgressiveArena,
};
use dedup::SimdDedupSet;
use snapshot::{save_arena_snapshot, try_load_incremental_arena};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const INDIVIDUAL_FILE_MIN_BYTES: u64 = 512 * 1024; // Materialize individual files >= 512 KB
const MAX_INDIVIDUAL_FILES_PER_DIR: usize = 48;
const THREAD_ATTR_BUF_SIZE: usize = 131_072; // 128 KB per-worker reusable kernel buffer

#[repr(C)]
#[derive(Clone, Copy)]
pub struct bw_volume_profile_t {
    pub root_dev: i32,
    pub apfs_data_dev: i32,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub raw_avail_bytes: u64,
    pub important_avail_bytes: u64,
    pub purgeable_bytes: u64,
    pub vm_swap_bytes: u64,
    pub recommended_threads: u32,
    pub is_apfs: bool,
    pub is_local: bool,
    pub is_internal: bool,
    pub is_rotational: bool,
    pub volume_uuid: [libc::c_char; 64],
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct bw_dir_batch_summary_t {
    pub bucket_bytes: [u64; 8],
    pub bucket_counts: [u32; 8],
    pub stale_90d_bytes: u64,
    pub stale_180d_bytes: u64,
    pub max_single_file_bytes: u64,
    pub own_total_bytes: u64,
    pub own_small_bytes: u64,
    pub shared_dedup_bytes: u64,
    pub purgeable_bytes: u64,
    pub latest_mtime: i64,
    pub own_file_count: u32,
    pub own_small_count: u32,
    pub empty_subdirs_count: u32,
    pub dataless_stub_count: u32,
    pub has_git_repo: u8,
    pub has_project_manifest: u8,
    pub permission_denied: u8,
    pub has_hardlinks: u8,
    pub evidence: u32,
    pub project_markers: u32,
    pub project_mtime_ns: u64,
    pub change_token: u64,
    pub project_token: u64,
    pub receipt_ns: u64,
    pub record_ns: u64,
    pub payload_ns: u64,
}

impl bw_dir_batch_summary_t {
    pub fn composition(&self, failed: bool) -> NodeComposition {
        let mut signals = self.evidence;
        if failed || self.permission_denied != 0 || self.dataless_stub_count != 0 {
            signals |= evidence::INCOMPLETE;
        }
        NodeComposition {
            bucket_bytes: self.bucket_bytes,
            bucket_counts: self.bucket_counts,
            stale_90d_bytes: self.stale_90d_bytes,
            stale_180d_bytes: self.stale_180d_bytes,
            max_single_file_bytes: self.max_single_file_bytes,
            has_git_repo: self.has_git_repo != 0,
            has_hardlinks: self.has_hardlinks != 0,
            has_project_manifest: self.has_project_manifest != 0,
            evidence: signals,
            change_token: self.change_token,
            installation: evidence::Installation {
                local_markers: self.project_markers,
                receipt_ns: self.receipt_ns,
                record_ns: self.record_ns,
                payload_ns: self.payload_ns,
            },
            ..Default::default()
        }
    }
}

extern "C" {
    pub fn bw_init_rlimit_nofile();
    pub fn bw_configure_scanner_thread(is_focus_worker: i32, throttle_disk_io: i32);
    pub fn bw_close_fd(fd: i32);
    pub fn bw_probe_volume_profile(
        target_path: *const libc::c_char,
        out: *mut bw_volume_profile_t,
    ) -> i32;
    pub fn bw_fsevents_current_id() -> u64;
    pub fn bw_fsevents_replay_since(
        root_path: *const libc::c_char,
        since_event_id: u64,
        user_ctx: *mut libc::c_void,
        cb: extern "C" fn(
            ctx: *mut libc::c_void,
            dir_path: *const libc::c_char,
            must_rescan_subdirs: i32,
            wrapped_or_root_changed: i32,
        ),
    ) -> i32;
    pub fn bw_scan_dir_fast_batch(
        parent_fd: i32,
        path_or_relname: *const libc::c_char,
        thread_buf: *mut libc::c_char,
        thread_buf_size: usize,
        root_dev: i32,
        apfs_data_dev: i32,
        is_slash_root: bool,
        depth: u16,
        inspect_origin: bool,
        cutoff_90d: i64,
        cutoff_180d: i64,
        min_large_file_bytes: u64,
        keep_fd_open: i32,
        out_summary: *mut bw_dir_batch_summary_t,
        cb_ctx: *mut libc::c_void,
        subdir_cb: Option<
            extern "C" fn(
                ctx: *mut libc::c_void,
                name: *const libc::c_char,
                name_len: u32,
                dev: i32,
                entry_count_hint: u32,
                mtime: i64,
                child_signals: u32,
            ),
        >,
        large_file_cb: Option<
            extern "C" fn(
                ctx: *mut libc::c_void,
                name: *const libc::c_char,
                name_len: u32,
                alloc_bytes: u64,
                mtime_sec: i64,
                bucket: u32,
                flags_info: u32,
                change_token: u64,
            ),
        >,
        dedup_cb: Option<
            extern "C" fn(
                ctx: *mut libc::c_void,
                dev: i32,
                dedup_id: u64,
                is_clone: bool,
                file_id: u64,
                nlink: u32,
            ) -> bool,
        >,
    ) -> i32;
}

#[derive(Clone, Debug)]
pub struct BWVolumeProfile {
    pub root_dev: i32,
    pub apfs_data_dev: i32,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub purgeable_bytes: u64,
    pub vm_swap_bytes: u64,
    pub recommended_threads: usize,
    pub is_apfs: bool,
    pub is_local: bool,
    pub is_internal: bool,
    pub is_rotational: bool,
    pub volume_uuid: String,
}

pub fn probe_volume(path: &Path) -> Option<BWVolumeProfile> {
    let c_path = CString::new(path.to_str()?).ok()?;
    unsafe {
        let mut raw: bw_volume_profile_t = std::mem::zeroed();
        if bw_probe_volume_profile(c_path.as_ptr(), &mut raw) != 0 {
            return None;
        }
        let uuid = CStr::from_ptr(raw.volume_uuid.as_ptr())
            .to_string_lossy()
            .into_owned();
        Some(BWVolumeProfile {
            root_dev: raw.root_dev,
            apfs_data_dev: raw.apfs_data_dev,
            total_bytes: raw.total_bytes,
            used_bytes: raw.used_bytes,
            purgeable_bytes: raw.purgeable_bytes,
            vm_swap_bytes: raw.vm_swap_bytes,
            recommended_threads: (raw.recommended_threads as usize).clamp(1, 8),
            is_apfs: raw.is_apfs,
            is_local: raw.is_local,
            is_internal: raw.is_internal,
            is_rotational: raw.is_rotational,
            volume_uuid: uuid,
        })
    }
}

pub struct LiveScanState {
    pub is_scanning: AtomicBool,
    pub is_completed: AtomicBool,
    pub was_cancelled: AtomicBool,
    pub cancel_flag: AtomicBool,
    pub focus_node_id: AtomicU32,
    pub scanned_files: AtomicU64,
    pub scanned_dirs: AtomicU64,
    pub scanned_bytes: AtomicU64,
    pub started_at: Mutex<Option<Instant>>,
    pub finished_elapsed_ms: AtomicU64,
    pub current_path: RwLock<String>,
}

impl Default for LiveScanState {
    fn default() -> Self {
        Self {
            is_scanning: AtomicBool::new(false),
            is_completed: AtomicBool::new(false),
            was_cancelled: AtomicBool::new(false),
            cancel_flag: AtomicBool::new(false),
            focus_node_id: AtomicU32::new(0),
            scanned_files: AtomicU64::new(0),
            scanned_dirs: AtomicU64::new(0),
            scanned_bytes: AtomicU64::new(0),
            started_at: Mutex::new(None),
            finished_elapsed_ms: AtomicU64::new(0),
            current_path: RwLock::new(String::new()),
        }
    }
}

impl LiveScanState {
    pub fn snapshot(&self, root_id: u32) -> BWScanProgress {
        let is_scanning = self.is_scanning.load(Ordering::Acquire);
        let elapsed_ms = if is_scanning {
            self.started_at
                .lock()
                .ok()
                .and_then(|g| g.map(|t| t.elapsed().as_millis() as u64))
                .unwrap_or(0)
        } else {
            self.finished_elapsed_ms.load(Ordering::Relaxed)
        };

        let mut progress = BWScanProgress {
            is_scanning,
            is_completed: self.is_completed.load(Ordering::Acquire),
            was_cancelled: self.was_cancelled.load(Ordering::Relaxed),
            scanned_files: self.scanned_files.load(Ordering::Relaxed),
            scanned_dirs: self.scanned_dirs.load(Ordering::Relaxed),
            scanned_bytes: self.scanned_bytes.load(Ordering::Relaxed),
            elapsed_ms,
            root_node_id: root_id,
            current_path: [0; 256],
        };
        if let Ok(cur) = self.current_path.read() {
            copy_c_str(&cur, &mut progress.current_path);
        }
        progress
    }
}

/// 3-Tier Focus-Aware Priority Work Pool + Per-Worker Local LIFO Work-Stealing
struct PriorityQueueInner {
    p0_focus: VecDeque<u32>,  // Shallow frontier (depth <= 2) + user's active focus_node_id subtree!
    p1_high: VecDeque<u32>,   // High-yield user/app data (/Users, /Applications, /Library, caches, projects)
    p2_cold: VecDeque<u32>,   // Low-yield millions-of-small-files system trees (/System, /usr, .git/objects)
}

struct PriorityWorkPool {
    queues: Mutex<PriorityQueueInner>,
    cvar: Condvar,
    in_flight: AtomicUsize,
    sleeping_workers: AtomicUsize,
    done: AtomicBool,
}

impl PriorityWorkPool {
    fn new(root_node_id: u32) -> Self {
        let mut p0 = VecDeque::with_capacity(256);
        p0.push_back(root_node_id);
        Self {
            queues: Mutex::new(PriorityQueueInner {
                p0_focus: p0,
                p1_high: VecDeque::with_capacity(4096),
                p2_cold: VecDeque::with_capacity(4096),
            }),
            cvar: Condvar::new(),
            in_flight: AtomicUsize::new(1),
            sleeping_workers: AtomicUsize::new(0),
            done: AtomicBool::new(false),
        }
    }

    #[inline]
    fn approximate_global_len(&self) -> usize {
        if let Ok(q) = self.queues.try_lock() {
            q.p0_focus.len() + q.p1_high.len() + q.p2_cold.len()
        } else {
            64
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct LargeFileCandidate {
    bytes: u64,
    mtime: i64,
    bucket: u32,
    flags_info: u32,
    change_token: u64,
    name: String,
}

impl Ord for LargeFileCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.bytes
            .cmp(&other.bytes)
            .then_with(|| self.name.cmp(&other.name))
    }
}

impl PartialOrd for LargeFileCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct AggNodeDelta {
    bytes: u64,
    shared_bytes: u64,
    purgeable_bytes: u64,
    files: u64,
    dirs: u64,
    latest_mtime: i64,
    comp: NodeComposition,
}

struct WorkerRollupBatch {
    completed_dirs: Vec<u32>,
    node_deltas: HashMap<u32, AggNodeDelta>,
    last_flush: Instant,
}

impl WorkerRollupBatch {
    fn new() -> Self {
        Self {
            completed_dirs: Vec::with_capacity(64),
            node_deltas: HashMap::with_capacity(128),
            last_flush: Instant::now(),
        }
    }

    fn record_dir(
        &mut self,
        arena: &ProgressiveArena,
        dir_id: u32,
        bytes: u64,
        shared_bytes: u64,
        purgeable_bytes: u64,
        files: u64,
        direct_subdirs: u64,
        latest_mtime: i64,
        comp: NodeComposition,
    ) {
        // Walk up `parent_id` coalescing deltas in thread-local HashMap BEFORE touching shared atomics!
        let mut cur = dir_id;
        let mut guard = 0u32;
        while cur != u32::MAX && guard < 256 {
            let entry = self.node_deltas.entry(cur).or_default();
            entry.bytes = entry.bytes.saturating_add(bytes);
            entry.shared_bytes = entry.shared_bytes.saturating_add(shared_bytes);
            entry.purgeable_bytes = entry.purgeable_bytes.saturating_add(purgeable_bytes);
            entry.files = entry.files.saturating_add(files);
            entry.dirs = entry.dirs.saturating_add(direct_subdirs);
            if latest_mtime > entry.latest_mtime {
                entry.latest_mtime = latest_mtime;
            }
            entry.comp.merge_from(&comp);
            if cur != dir_id && comp.has_project_manifest {
                entry.comp.evidence |= evidence::NESTED_MANIFEST;
            }

            let Some(n) = arena.get_raw(cur) else { break };
            cur = n.parent_id;
            guard += 1;
        }
        self.completed_dirs.push(dir_id);
    }

    fn should_flush(&self) -> bool {
        self.completed_dirs.len() >= 48 || self.last_flush.elapsed() >= Duration::from_millis(24)
    }

    fn flush(&mut self, arena: &ProgressiveArena) {
        if self.completed_dirs.is_empty() && self.node_deltas.is_empty() {
            return;
        }
        for (nid, delta) in self.node_deltas.drain() {
            let Some(node) = arena.get_raw(nid) else { continue };
            if delta.bytes > 0 {
                node.size_bytes.fetch_add(delta.bytes, Ordering::Relaxed);
            }
            if delta.shared_bytes > 0 {
                node.shared_bytes.fetch_add(delta.shared_bytes, Ordering::Relaxed);
            }
            if delta.purgeable_bytes > 0 {
                node.purgeable_bytes.fetch_add(delta.purgeable_bytes, Ordering::Relaxed);
            }
            if delta.files > 0 {
                node.file_count.fetch_add(delta.files, Ordering::Relaxed);
            }
            if delta.dirs > 0 {
                node.dir_count.fetch_add(delta.dirs, Ordering::Relaxed);
            }
            if delta.latest_mtime > 0 {
                node.latest_mtime.fetch_max(delta.latest_mtime, Ordering::Relaxed);
            }
            node.comp.add_delta(&delta.comp);
        }

        // Now that all metrics are visible on ancestors, decrement `pending_work` in O(1) amortized!
        for dir_id in self.completed_dirs.drain(..) {
            complete_dir_pending_work(arena, dir_id);
        }
        self.last_flush = Instant::now();
    }
}

#[inline]
fn complete_dir_pending_work(arena: &ProgressiveArena, start_dir_id: u32) {
    let mut cur = start_dir_id;
    let mut guard = 0u32;
    while cur != u32::MAX && guard < 256 {
        let Some(node) = arena.get_raw(cur) else { break };
        let prev = node.pending_work.fetch_sub(1, Ordering::AcqRel);
        if prev != 1 {
            // Still waiting on remaining child subtrees; stop cascading in O(1)!
            break;
        }
        cur = node.parent_id;
        guard += 1;
    }
}

#[inline]
fn classify_subdir_tier(
    arena: &ProgressiveArena,
    node_id: u32,
    depth: u16,
    name: &str,
    parent_is_cold: bool,
    focus_id: u32,
) -> u8 {
    if depth <= 2 || (focus_id != 0 && arena.is_descendant_of(node_id, focus_id)) {
        return 0; // P0: Instant shallow frontier & active user drill-down focus!
    }
    if parent_is_cold {
        return 2;
    }
    if (depth <= 2 && matches!(name, "System" | "usr" | "bin" | "sbin"))
        || name == ".git"
        || name == "objects"
    {
        return 2; // P2: Cold millions-of-tiny-files trees scanned politely last
    }
    1 // P1: High-yield user/application/developer directories
}

/// Local task holding an optional open `parent_fd` for `O(1)` `openat()` traversal without full path formatting!
struct LocalSpineTask {
    node_id: u32,
    parent_fd: i32, // >= 0 if openat-ready!
    rel_c_name: Option<CString>,
}

/// Prepares a brand-new `ProgressiveArena` (or loads `< 80ms` incremental `.bwcache` + `FSEvents` arena!)
/// and spawns polite, SIMD-accelerated progressive worker threads if a scan is needed.
pub fn launch_progressive_scan(
    root_path: &Path,
    max_threads: usize,
    force_full_rescan: bool,
    state: Arc<LiveScanState>,
    arena_slot: Arc<RwLock<Option<Arc<ProgressiveArena>>>>,
) -> bool {
    unsafe {
        bw_init_rlimit_nofile();
    }

    let canonical_root = if root_path == Path::new("/") {
        PathBuf::from("/")
    } else {
        fs::canonicalize(root_path).unwrap_or_else(|_| root_path.to_path_buf())
    };
    let Some(vol) = probe_volume(&canonical_root) else {
        return false;
    };

    let root_str = canonical_root.to_string_lossy().into_owned();
    let is_slash_root = canonical_root == Path::new("/");
    let is_volume_root_scan = is_slash_root
        || (canonical_root.parent() == Some(Path::new("/Volumes")) && canonical_root != Path::new("/Volumes"));

    // Fast Path: Try `< 80ms` `.bwcache` + macOS `FSEvents` incremental replay unless forced full rescan!
    if !force_full_rescan {
        if let Some(cached_arena) = try_load_incremental_arena(&canonical_root, &vol) {
            if let Some(root_node) = cached_arena.get_raw(0) {
                state
                    .scanned_files
                    .store(root_node.file_count.load(Ordering::Relaxed), Ordering::Relaxed);
                state
                    .scanned_dirs
                    .store(root_node.dir_count.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
                state
                    .scanned_bytes
                    .store(root_node.size_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            let elapsed = cached_arena.scan_duration_ms.load(Ordering::Relaxed);
            state.finished_elapsed_ms.store(elapsed, Ordering::Release);
            if let Ok(mut guard) = arena_slot.write() {
                *guard = Some(cached_arena);
            }
            state.is_completed.store(true, Ordering::Release);
            state.is_scanning.store(false, Ordering::Release);
            return true;
        }
    }

    let start_fsevents_id = unsafe { bw_fsevents_current_id() };

    let arena = Arc::new(ProgressiveArena::new(
        root_str.clone(),
        vol.volume_uuid.clone(),
        is_volume_root_scan,
        vol.total_bytes,
        vol.used_bytes,
        vol.purgeable_bytes,
        vol.vm_swap_bytes,
    ));
    arena.fsevents_id.store(start_fsevents_id, Ordering::Release);

    let root_name = if is_slash_root {
        "Macintosh HD".to_string()
    } else {
        canonical_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_str.clone())
    };
    let root_ctx_flags = compute_root_path_ctx_flags(&root_str);
    let meta = fs::symlink_metadata(&canonical_root).ok();
    let modified = meta.as_ref().map_or(0, |m| m.mtime());
    let _ = arena.alloc_node(None, &root_name, 0, true, modified, root_ctx_flags);
    if let Some(root) = arena.get(0) {
        let signals = meta.as_ref().map_or(evidence::INCOMPLETE, |m| evidence::path_signals(&canonical_root, m));
        root.comp.evidence.fetch_or(signals, Ordering::Relaxed);
    }

    // Publish the live ProgressiveArena IMMEDIATELY (at t < 2ms!) so SwiftUI can query & drill down progressively!
    if let Ok(mut guard) = arena_slot.write() {
        *guard = Some(Arc::clone(&arena));
    }

    let num_threads = if max_threads == 0 {
        vol.recommended_threads
    } else {
        max_threads.clamp(1, 8)
    };

    thread::spawn(move || {
        let started = Instant::now();
        run_progressive_workers(&arena, &vol, is_slash_root, num_threads, &state);
        let elapsed = started.elapsed().as_millis() as u64;
        arena.scan_duration_ms.store(elapsed, Ordering::Release);
        arena.is_scanning.store(false, Ordering::Release);
        state.finished_elapsed_ms.store(elapsed, Ordering::Release);

        if state.cancel_flag.load(Ordering::Acquire) {
            state.was_cancelled.store(true, Ordering::Release);
        } else {
            state.is_completed.store(true, Ordering::Release);
            let snap_arena = Arc::clone(&arena);
            thread::spawn(move || {
                unsafe {
                    bw_configure_scanner_thread(0, 1);
                }
                save_arena_snapshot(&snap_arena);
            });
        }
        state.is_scanning.store(false, Ordering::Release);
    });

    true
}

/// Synchronous wrapper retained for standalone folder AI fallback & Rust unit tests.
pub fn scan_directory_parallel(
    root_path: &Path,
    max_threads: usize,
    state: &Arc<LiveScanState>,
) -> Option<Arc<ProgressiveArena>> {
    unsafe {
        bw_init_rlimit_nofile();
    }
    let canonical_root = if root_path == Path::new("/") {
        PathBuf::from("/")
    } else {
        fs::canonicalize(root_path).unwrap_or_else(|_| root_path.to_path_buf())
    };
    let vol = probe_volume(&canonical_root)?;
    let root_str = canonical_root.to_string_lossy().into_owned();
    let is_slash_root = canonical_root == Path::new("/");
    let is_volume_root_scan = is_slash_root
        || (canonical_root.parent() == Some(Path::new("/Volumes")) && canonical_root != Path::new("/Volumes"));

    let arena = Arc::new(ProgressiveArena::new(
        root_str.clone(),
        vol.volume_uuid.clone(),
        is_volume_root_scan,
        vol.total_bytes,
        vol.used_bytes,
        vol.purgeable_bytes,
        vol.vm_swap_bytes,
    ));

    let root_name = if is_slash_root {
        "Macintosh HD".to_string()
    } else {
        canonical_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_str.clone())
    };
    arena.fsevents_id.store(unsafe { bw_fsevents_current_id() }, Ordering::Release);
    let root_ctx_flags = compute_root_path_ctx_flags(&root_str);
    let meta = fs::symlink_metadata(&canonical_root).ok();
    let modified = meta.as_ref().map_or(0, |m| m.mtime());
    let _ = arena.alloc_node(None, &root_name, 0, true, modified, root_ctx_flags);
    if let Some(root) = arena.get(0) {
        let signals = meta.as_ref().map_or(evidence::INCOMPLETE, |m| evidence::path_signals(&canonical_root, m));
        root.comp.evidence.fetch_or(signals, Ordering::Relaxed);
    }

    let num_threads = if max_threads == 0 {
        vol.recommended_threads
    } else {
        max_threads.clamp(1, 8)
    };

    let started = Instant::now();
    run_progressive_workers(&arena, &vol, is_slash_root, num_threads, state);
    arena
        .scan_duration_ms
        .store(started.elapsed().as_millis() as u64, Ordering::Release);
    arena.is_scanning.store(false, Ordering::Release);

    if state.cancel_flag.load(Ordering::Acquire) {
        state.was_cancelled.store(true, Ordering::Release);
        return None;
    }
    Some(arena)
}

fn run_progressive_workers(
    arena: &Arc<ProgressiveArena>,
    vol: &BWVolumeProfile,
    is_slash_root: bool,
    num_threads: usize,
    state: &Arc<LiveScanState>,
) {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cutoff_90d = now_unix - 90 * 86_400;
    let cutoff_180d = now_unix - 180 * 86_400;

    let pool = PriorityWorkPool::new(0);
    let dedup = SimdDedupSet::new();

    thread::scope(|s| {
        for worker_idx in 0..num_threads {
            let pool_ref = &pool;
            let dedup_ref = &dedup;
            let arena_ref = arena;
            let state_ref = state;
            let vol_ref = vol;

            s.spawn(move || {
                // Worker 0 acts as the responsive Focus Lane (`USER_INITIATED` + `IOPOL_STANDARD`);
                // Workers 1..N run politely on Apple Silicon E-cores / idle capacity (`QOS_CLASS_UTILITY` + `IOPOL_UTILITY`)!
                unsafe {
                    let is_focus = if worker_idx == 0 { 1 } else { 0 };
                    bw_configure_scanner_thread(is_focus, 0);
                }

                // Allocate ONE reusable 128 KB (+64B NEON tail guard) buffer for the entire lifetime of this worker!
                let mut thread_attr_buf = vec![0u8; THREAD_ATTR_BUF_SIZE + 64];
                let mut local_spine: Vec<LocalSpineTask> = Vec::with_capacity(32);
                let mut open_fd_stack: Vec<(i32, usize)> = Vec::with_capacity(16); // (dir_fd, remaining_local_children)
                let mut rollup = WorkerRollupBatch::new();
                let mut local_tick = 0u32;

                let close_all_local_fds = |fds: &mut Vec<(i32, usize)>, spine: &mut Vec<LocalSpineTask>| {
                    for task in spine.drain(..) {
                        let _ = task;
                    }
                    for (fd, _) in fds.drain(..) {
                        unsafe { bw_close_fd(fd) };
                    }
                };

                loop {
                    if state_ref.cancel_flag.load(Ordering::Relaxed) {
                        close_all_local_fds(&mut open_fd_stack, &mut local_spine);
                        pool_ref.done.store(true, Ordering::Release);
                        pool_ref.cvar.notify_all();
                        break;
                    }

                    if rollup.should_flush() {
                        rollup.flush(arena_ref);
                    }

                    // If user changed drill-down focus and global P0 has tasks, worker 0 preempts its local spine!
                    let current_focus = state_ref.focus_node_id.load(Ordering::Relaxed);
                    let mut next_task: Option<LocalSpineTask> = None;

                    if worker_idx == 0 && current_focus != 0 {
                        if let Ok(mut q) = pool_ref.queues.try_lock() {
                            if let Some(fid_task) = q.p0_focus.pop_front() {
                                next_task = Some(LocalSpineTask {
                                    node_id: fid_task,
                                    parent_fd: -1,
                                    rel_c_name: None,
                                });
                            }
                        }
                    }

                    if next_task.is_none() {
                        next_task = local_spine.pop();
                    }

                    if let Some(ref lt) = next_task {
                        if lt.parent_fd >= 0 {
                            // Decrement reference count on top open_fd_stack entry
                            if let Some(last) = open_fd_stack.last_mut() {
                                if last.0 == lt.parent_fd && last.1 > 0 {
                                    last.1 -= 1;
                                }
                            }
                        }
                    } else {
                        // Drain any finished parent FDs before sleeping/stealing from global pool
                        while let Some(&(fd, rem)) = open_fd_stack.last() {
                            if rem == 0 {
                                unsafe { bw_close_fd(fd) };
                                open_fd_stack.pop();
                            } else {
                                break;
                            }
                        }

                        let stolen_id = {
                            let mut q = pool_ref.queues.lock().unwrap();
                            loop {
                                if pool_ref.done.load(Ordering::Acquire)
                                    || state_ref.cancel_flag.load(Ordering::Relaxed)
                                {
                                    break None;
                                }

                                // Dynamic Focus Promotion: if focus_node_id != 0, check front/back of p1 for focus match
                                let picked = q
                                    .p0_focus
                                    .pop_front()
                                    .or_else(|| q.p1_high.pop_front())
                                    .or_else(|| q.p2_cold.pop_front());

                                if let Some(id) = picked {
                                    break Some(id);
                                }

                                if pool_ref.in_flight.load(Ordering::Acquire) == 0 {
                                    pool_ref.done.store(true, Ordering::Release);
                                    pool_ref.cvar.notify_all();
                                    break None;
                                }

                                // Flush pending metrics BEFORE going to sleep so UI sees 100% up-to-date numbers!
                                drop(q);
                                rollup.flush(arena_ref);
                                q = pool_ref.queues.lock().unwrap();
                                if q.p0_focus.is_empty() && q.p1_high.is_empty() && q.p2_cold.is_empty() {
                                    if pool_ref.in_flight.load(Ordering::Acquire) == 0 {
                                        pool_ref.done.store(true, Ordering::Release);
                                        pool_ref.cvar.notify_all();
                                        break None;
                                    }
                                    pool_ref.sleeping_workers.fetch_add(1, Ordering::Relaxed);
                                    q = pool_ref.cvar.wait(q).unwrap();
                                    pool_ref.sleeping_workers.fetch_sub(1, Ordering::Relaxed);
                                }
                            }
                        };

                        let Some(nid) = stolen_id else {
                            break;
                        };
                        next_task = Some(LocalSpineTask {
                            node_id: nid,
                            parent_fd: -1,
                            rel_c_name: None,
                        });
                    }

                    let task = next_task.unwrap();
                    let dir_id = task.node_id;
                    let Some(dir_node) = arena_ref.get_raw(dir_id) else {
                        if pool_ref.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
                            pool_ref.done.store(true, Ordering::Release);
                            pool_ref.cvar.notify_all();
                        }
                        continue;
                    };

                    let depth = dir_node.depth;
                    let dir_ctx_flags = dir_node.path_ctx_flags;

                    local_tick = local_tick.wrapping_add(1);
                    if worker_idx == 0 && (local_tick & 63) == 0 {
                        if let Ok(mut cp) = state_ref.current_path.write() {
                            *cp = arena_ref.reconstruct_path(dir_id);
                        }
                    }

                    // Decide whether we can keep this directory's FD open for O(1) `openat()` on immediate local children
                    let can_hold_fd = depth >= 2
                        && open_fd_stack.len() < 10
                        && pool_ref.sleeping_workers.load(Ordering::Relaxed) == 0
                        && pool_ref.approximate_global_len() >= num_threads * 3;

                    struct DirCallbackState<'a> {
                        dedup: &'a SimdDedupSet,
                        subdirs: Vec<(String, i64, u32)>,
                        top_large_files: BinaryHeap<Reverse<LargeFileCandidate>>,
                        overflow_small_bytes: u64,
                        overflow_small_count: u32,
                        invalid_name: bool,
                    }

                    extern "C" fn on_subdir(
                        raw_ctx: *mut libc::c_void,
                        raw_name: *const libc::c_char,
                        name_len: u32,
                        _dev: i32,
                        _entry_hint: u32,
                        mtime: i64,
                        child_signals: u32,
                    ) {
                        unsafe {
                            let st = &mut *(raw_ctx as *mut DirCallbackState<'_>);
                            let bytes =
                                std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                            let Ok(name) = std::str::from_utf8(bytes) else {
                                st.invalid_name = true;
                                return;
                            };
                            st.subdirs.push((name.to_owned(), mtime, child_signals));
                        }
                    }

                    extern "C" fn on_large_file(
                        raw_ctx: *mut libc::c_void,
                        raw_name: *const libc::c_char,
                        name_len: u32,
                        alloc_bytes: u64,
                        mtime_sec: i64,
                        bucket: u32,
                        flags_info: u32,
                        change_token: u64,
                    ) {
                        unsafe {
                            let st = &mut *(raw_ctx as *mut DirCallbackState<'_>);
                            // Bounded top-48 min-heap: avoid allocating `String` for files smaller than current 48th largest!
                            if st.top_large_files.len() >= MAX_INDIVIDUAL_FILES_PER_DIR {
                                if let Some(smallest) = st.top_large_files.peek() {
                                    if alloc_bytes <= smallest.0.bytes {
                                        st.overflow_small_bytes =
                                            st.overflow_small_bytes.saturating_add(alloc_bytes);
                                        st.overflow_small_count =
                                            st.overflow_small_count.saturating_add(1);
                                        return;
                                    }
                                }
                                if let Some(evicted) = st.top_large_files.pop() {
                                    st.overflow_small_bytes =
                                        st.overflow_small_bytes.saturating_add(evicted.0.bytes);
                                    st.overflow_small_count =
                                        st.overflow_small_count.saturating_add(1);
                                }
                            }
                            let bytes =
                                std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                            let Ok(name) = std::str::from_utf8(bytes) else {
                                st.invalid_name = true;
                                st.overflow_small_count = st.overflow_small_count.saturating_add(1);
                                st.overflow_small_bytes = st.overflow_small_bytes.saturating_add(alloc_bytes);
                                return;
                            };
                            st.top_large_files.push(Reverse(LargeFileCandidate {
                                bytes: alloc_bytes,
                                mtime: mtime_sec,
                                bucket,
                                flags_info,
                                change_token,
                                name: name.to_owned(),
                            }));
                        }
                    }

                    extern "C" fn on_dedup(
                        raw_ctx: *mut libc::c_void,
                        dev: i32,
                        dedup_id: u64,
                        is_clone: bool,
                        _file_id: u64,
                        _nlink: u32,
                    ) -> bool {
                        unsafe {
                            let st = &*(raw_ctx as *mut DirCallbackState<'_>);
                            st.dedup.insert(dev, dedup_id, is_clone)
                        }
                    }

                    let mut summary = bw_dir_batch_summary_t::default();
                    let mut cb_state = DirCallbackState {
                        dedup: dedup_ref,
                        subdirs: Vec::new(),
                        top_large_files: BinaryHeap::with_capacity(MAX_INDIVIDUAL_FILES_PER_DIR + 1),
                        overflow_small_bytes: 0,
                        overflow_small_count: 0,
                        invalid_name: false,
                    };

                    let opened_fd_or_rc = if task.parent_fd >= 0 && task.rel_c_name.is_some() {
                        let c_rel = task.rel_c_name.as_ref().unwrap();
                        unsafe {
                            bw_scan_dir_fast_batch(
                                task.parent_fd,
                                c_rel.as_ptr(),
                                thread_attr_buf.as_mut_ptr() as *mut libc::c_char,
                                THREAD_ATTR_BUF_SIZE,
                                vol_ref.root_dev,
                                vol_ref.apfs_data_dev,
                                is_slash_root,
                                depth,
                                crate::model::features::inspect_origin(dir_ctx_flags),
                                cutoff_90d,
                                cutoff_180d,
                                INDIVIDUAL_FILE_MIN_BYTES,
                                if can_hold_fd { 1 } else { 0 },
                                &mut summary,
                                &mut cb_state as *mut DirCallbackState<'_> as *mut libc::c_void,
                                Some(on_subdir),
                                Some(on_large_file),
                                Some(on_dedup),
                            )
                        }
                    } else {
                        let full_p = arena_ref.reconstruct_path(dir_id);
                        if let Ok(c_full) = CString::new(full_p) {
                            unsafe {
                                bw_scan_dir_fast_batch(
                                    -1,
                                    c_full.as_ptr(),
                                    thread_attr_buf.as_mut_ptr() as *mut libc::c_char,
                                    THREAD_ATTR_BUF_SIZE,
                                    vol_ref.root_dev,
                                    vol_ref.apfs_data_dev,
                                    is_slash_root,
                                    depth,
                                    crate::model::features::inspect_origin(dir_ctx_flags),
                                    cutoff_90d,
                                    cutoff_180d,
                                    INDIVIDUAL_FILE_MIN_BYTES,
                                    if can_hold_fd { 1 } else { 0 },
                                    &mut summary,
                                    &mut cb_state as *mut DirCallbackState<'_> as *mut libc::c_void,
                                    Some(on_subdir),
                                    Some(on_large_file),
                                    Some(on_dedup),
                                )
                            }
                        } else {
                            -1
                        }
                    };

                    // Clean up any open parent FDs whose local children have all been popped
                    while let Some(&(fd, rem)) = open_fd_stack.last() {
                        if rem == 0 {
                            unsafe { bw_close_fd(fd) };
                            open_fd_stack.pop();
                        } else {
                            break;
                        }
                    }

                    if summary.permission_denied != 0 {
                        arena_ref
                            .permission_denied_dirs
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if summary.empty_subdirs_count > 0 {
                        arena_ref
                            .empty_dirs_skipped
                            .fetch_add(summary.empty_subdirs_count as u64, Ordering::Relaxed);
                        state_ref
                            .scanned_dirs
                            .fetch_add(summary.empty_subdirs_count as u64, Ordering::Relaxed);
                    }

                    let this_dir_fd = if can_hold_fd && opened_fd_or_rc >= 0 {
                        opened_fd_or_rc
                    } else {
                        -1
                    };

                    let own_small_b = summary
                        .own_small_bytes
                        .saturating_add(cb_state.overflow_small_bytes);
                    let own_small_c = summary
                        .own_small_count
                        .saturating_add(cb_state.overflow_small_count);

                    dir_node
                        .own_total_bytes
                        .store(summary.own_total_bytes, Ordering::Relaxed);
                    dir_node
                        .own_small_files_bytes
                        .store(own_small_b, Ordering::Relaxed);
                    dir_node
                        .own_small_files_count
                        .store(own_small_c, Ordering::Relaxed);
                    dir_node
                        .own_file_count
                        .store(summary.own_file_count, Ordering::Relaxed);

                    if cb_state.invalid_name {
                        summary.evidence |= evidence::INCOMPLETE;
                        summary.project_markers |= evidence::UNVERIFIED_PROJECT;
                    }
                    dir_node.comp.project_markers.store(summary.project_markers, Ordering::Relaxed);
                    dir_node.comp.project_token.store(summary.project_token, Ordering::Relaxed);
                    dir_node.comp.receipt_ns.store(summary.receipt_ns, Ordering::Relaxed);
                    dir_node.comp.project_mtime_ns.store(summary.project_mtime_ns, Ordering::Relaxed);
                    let mut extra_cflags = 0u16;
                    if summary.has_git_repo != 0 {
                        extra_cflags |= COMP_FLAG_HAS_GIT;
                    }
                    if summary.has_project_manifest != 0 {
                        extra_cflags |= COMP_FLAG_HAS_MANIFEST;
                    }
                    if extra_cflags != 0 {
                        dir_node
                            .comp
                            .comp_flags
                            .fetch_or(extra_cflags, Ordering::Relaxed);
                    }

                    // Materialize top-48 largest files in this directory
                    for Reverse(lf) in cb_state.top_large_files.into_iter() {
                        if let Some(fid) = arena_ref.alloc_node(
                            Some(dir_id),
                            &lf.name,
                            depth.saturating_add(1),
                            false,
                            lf.mtime,
                            dir_ctx_flags,
                        ) {
                            if let Some(fnode) = arena_ref.get_raw(fid) {
                                fnode.size_bytes.store(lf.bytes, Ordering::Relaxed);
                                fnode.own_total_bytes.store(lf.bytes, Ordering::Relaxed);
                                fnode.file_count.store(1, Ordering::Relaxed);
                                fnode.comp.change_token.store(lf.change_token, Ordering::Relaxed);
                                fnode.comp.evidence.store(lf.flags_info >> 8, Ordering::Relaxed);
                                let b_idx = (lf.bucket as usize) & 7;
                                fnode.comp.bucket_bytes[b_idx].store(lf.bytes, Ordering::Relaxed);
                                fnode.comp.bucket_counts[b_idx].store(1, Ordering::Relaxed);
                                fnode.comp.max_single_file_bytes.store(lf.bytes, Ordering::Relaxed);
                                if lf.mtime > 0 && lf.mtime < cutoff_90d {
                                    fnode.comp.stale_90d_bytes.store(lf.bytes, Ordering::Relaxed);
                                    if lf.mtime < cutoff_180d {
                                        fnode.comp.stale_180d_bytes.store(lf.bytes, Ordering::Relaxed);
                                    }
                                }
                                let mut fflags = 0u16;
                                if (lf.flags_info & 1) != 0 {
                                    fflags |= COMP_FLAG_IS_CLONE_SHARED;
                                }
                                if (lf.flags_info & 2) != 0 {
                                    fflags |= COMP_FLAG_IS_PURGEABLE;
                                    fnode.purgeable_bytes.store(lf.bytes, Ordering::Relaxed);
                                }
                                if fflags != 0 {
                                    fnode.comp.comp_flags.fetch_or(fflags, Ordering::Relaxed);
                                }
                                fnode.pending_work.store(0, Ordering::Release);
                            }
                        } else {
                            summary.evidence |= evidence::INCOMPLETE;
                        }
                    }

                    if summary.own_file_count > 0 {
                        state_ref
                            .scanned_files
                            .fetch_add(summary.own_file_count as u64, Ordering::Relaxed);
                    }
                    if summary.own_total_bytes > 0 {
                        state_ref
                            .scanned_bytes
                            .fetch_add(summary.own_total_bytes, Ordering::Relaxed);
                    }
                    state_ref.scanned_dirs.fetch_add(1, Ordering::Relaxed);

                    // Allocate & enqueue non-empty child directories BEFORE marking `dir_id` complete!
                    let valid_subdir_cnt = cb_state.subdirs.len();
                    let cancelled = state_ref.cancel_flag.load(Ordering::Relaxed);
                    if valid_subdir_cnt > 0 && cancelled {
                        summary.evidence |= evidence::INCOMPLETE;
                        dir_node.comp.project_markers.fetch_or(evidence::UNVERIFIED_PROJECT, Ordering::Relaxed);
                    }
                    if valid_subdir_cnt > 0 && !cancelled {
                        let dname = arena_ref.node_name(dir_node);
                        let parent_is_library = dname.eq_ignore_ascii_case("library");
                        let parent_is_cold = depth >= 1
                            && matches!(dname, "System" | "usr" | "bin" | "sbin" | ".git");
                        let focus_now = state_ref.focus_node_id.load(Ordering::Relaxed);

                        let mut created_children: Vec<(u32, String, u8)> =
                            Vec::with_capacity(valid_subdir_cnt);
                        for (sub_name, modified, child_signals) in cb_state.subdirs {
                            let child_ctx = inherit_child_path_ctx_flags(
                                dir_ctx_flags,
                                parent_is_library,
                                &sub_name,
                            );
                            if let Some(cid) = arena_ref.alloc_node(
                                Some(dir_id),
                                &sub_name,
                                depth.saturating_add(1),
                                true,
                                modified,
                                child_ctx,
                            ) {
                                if child_signals != 0 {
                                    if let Some(child) = arena_ref.get(cid) {
                                        child.comp.evidence.fetch_or(child_signals, Ordering::Relaxed);
                                    }
                                }
                                let tier = classify_subdir_tier(
                                    arena_ref,
                                    cid,
                                    depth.saturating_add(1),
                                    &sub_name,
                                    parent_is_cold,
                                    focus_now,
                                );
                                created_children.push((cid, sub_name, tier));
                            } else {
                                summary.evidence |= evidence::INCOMPLETE;
                                dir_node.comp.project_markers.fetch_or(evidence::UNVERIFIED_PROJECT, Ordering::Relaxed);
                            }
                        }

                        if !created_children.is_empty() {
                            // Add child count ONLY to `dir_node.pending_work` (O(1) subtree tracking!)
                            dir_node
                                .pending_work
                                .fetch_add(created_children.len() as u32, Ordering::AcqRel);
                            pool_ref
                                .in_flight
                                .fetch_add(created_children.len(), Ordering::AcqRel);

                            // Keep up to 16 children on local `openat` DFS spine if we hold `this_dir_fd`
                            // and no peers are sleeping; push remaining to global 3-tier priority pool!
                            let can_keep_local = this_dir_fd >= 0
                                && created_children.len() <= 24
                                && created_children.iter().all(|c| c.2 != 0);

                            if can_keep_local {
                                let mut kept = 0usize;
                                let mut fallback_global: Vec<(u32, u8)> = Vec::new();
                                for (cid, sname, tier) in created_children {
                                    if let Ok(crel) = CString::new(sname) {
                                        local_spine.push(LocalSpineTask {
                                            node_id: cid,
                                            parent_fd: this_dir_fd,
                                            rel_c_name: Some(crel),
                                        });
                                        kept += 1;
                                    } else {
                                        fallback_global.push((cid, tier));
                                    }
                                }
                                if kept > 0 {
                                    open_fd_stack.push((this_dir_fd, kept));
                                } else {
                                    unsafe { bw_close_fd(this_dir_fd) };
                                }
                                if !fallback_global.is_empty() {
                                    let mut q = pool_ref.queues.lock().unwrap();
                                    for (cid, tier) in fallback_global {
                                        match tier {
                                            0 => q.p0_focus.push_back(cid),
                                            2 => q.p2_cold.push_back(cid),
                                            _ => q.p1_high.push_back(cid),
                                        }
                                    }
                                    let wake_cnt = pool_ref.sleeping_workers.load(Ordering::Relaxed);
                                    drop(q);
                                    if wake_cnt > 0 {
                                        pool_ref.cvar.notify_one();
                                    }
                                }
                            } else {
                                if this_dir_fd >= 0 {
                                    unsafe { bw_close_fd(this_dir_fd) };
                                }
                                let added_cnt = created_children.len();
                                let mut q = pool_ref.queues.lock().unwrap();
                                for (cid, _, tier) in created_children {
                                    match tier {
                                        0 => q.p0_focus.push_back(cid),
                                        2 => q.p2_cold.push_back(cid),
                                        _ => q.p1_high.push_back(cid),
                                    }
                                }
                                let sleeping = pool_ref.sleeping_workers.load(Ordering::Relaxed);
                                drop(q);
                                if sleeping > 0 {
                                    if added_cnt > 1 && sleeping > 1 {
                                        pool_ref.cvar.notify_all();
                                    } else {
                                        pool_ref.cvar.notify_one();
                                    }
                                }
                            }
                        } else if this_dir_fd >= 0 {
                            unsafe { bw_close_fd(this_dir_fd) };
                        }
                    } else if this_dir_fd >= 0 {
                        unsafe { bw_close_fd(this_dir_fd) };
                    }

                    let dir_comp = summary.composition(opened_fd_or_rc < 0);

                    let direct_subdirs_total =
                        (valid_subdir_cnt as u64) + (summary.empty_subdirs_count as u64);
                    rollup.record_dir(
                        arena_ref,
                        dir_id,
                        summary.own_total_bytes,
                        summary.shared_dedup_bytes,
                        summary.purgeable_bytes,
                        summary.own_file_count as u64,
                        direct_subdirs_total,
                        summary.latest_mtime.max(dir_node.latest_mtime.load(Ordering::Relaxed)),
                        dir_comp,
                    );

                    // Flush immediately for shallow frontier (depth <= 2) or active focus subtree so UI updates in < 50ms!
                    let focus_now = state_ref.focus_node_id.load(Ordering::Relaxed);
                    if depth <= 2 || (focus_now != 0 && arena_ref.is_descendant_of(dir_id, focus_now)) {
                        rollup.flush(arena_ref);
                    }

                    if pool_ref.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
                        rollup.flush(arena_ref);
                        let q = pool_ref.queues.lock().unwrap();
                        if q.p0_focus.is_empty() && q.p1_high.is_empty() && q.p2_cold.is_empty() {
                            pool_ref.done.store(true, Ordering::Release);
                            pool_ref.cvar.notify_all();
                        }
                    }
                }

                close_all_local_fds(&mut open_fd_stack, &mut local_spine);
                rollup.flush(arena_ref);
            });
        }
    });
}
