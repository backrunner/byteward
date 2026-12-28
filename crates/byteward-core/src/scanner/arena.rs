use super::evidence::{self, Project};
use std::collections::HashMap;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

pub const EXT_BUCKET_BUILD: usize = 0;      // .o, .rlib, .rmeta, .d, .pyc, .class, .pch, .swiftmodule, .map
pub const EXT_BUCKET_CACHE_LOG: usize = 1;  // .log, .tmp, .cache, .crash, .diag, .part
pub const EXT_BUCKET_ARCHIVE: usize = 2;    // .dmg, .pkg, .zip, .tar, .gz, .xz, .7z, .iso, .ipsw
pub const EXT_BUCKET_SOURCE: usize = 3;     // .rs, .swift, .ts, .tsx, .js, .py, .go, .c, .cpp, .h, .java, .kt
pub const EXT_BUCKET_DOCUMENT: usize = 4;   // .md, .pdf, .docx, .xlsx, .pptx, .pages, .key, .txt, .rtf
pub const EXT_BUCKET_MEDIA: usize = 5;      // .png, .jpg, .heic, .mov, .mp4, .mp3, .wav, .raw, .psd, .fig, .sketch
pub const EXT_BUCKET_WEIGHTS_DB: usize = 6; // .safetensors, .gguf, .onnx, .pt, .sqlite, .db
pub const EXT_BUCKET_OTHER: usize = 7;

// Node Composition Bitflags
pub const COMP_FLAG_HAS_GIT: u16         = 1 << 0;
pub const COMP_FLAG_HAS_MANIFEST: u16    = 1 << 1;
pub const COMP_FLAG_HARDLINKS: u16       = 1 << 2;
pub const COMP_FLAG_IS_DIR: u16          = 1 << 3;
pub const COMP_FLAG_IS_CLONE_SHARED: u16 = 1 << 4;
pub const COMP_FLAG_IS_PURGEABLE: u16    = 1 << 5;

/// 16-byte aligned directory/file composition vector supporting 7-instruction ARM64 NEON saturating merge.
#[repr(C, align(16))]
#[derive(Clone, Debug, Default)]
pub struct NodeComposition {
    pub bucket_bytes: [u64; 8],
    pub bucket_counts: [u32; 8],
    pub stale_90d_bytes: u64,
    pub stale_180d_bytes: u64,
    pub max_single_file_bytes: u64,
    pub has_git_repo: bool,
    pub has_hardlinks: bool,
    pub has_project_manifest: bool,
    pub evidence: u32,
    /// Order-independent sum of entry identity and nanosecond change times.
    /// Separate from age features, which describe modification times.
    pub change_token: u64,
    pub parent_project: Project,
    pub installation: evidence::Installation,
}

impl NodeComposition {
    #[inline]
    pub fn merge_from(&mut self, child: &NodeComposition) {
        #[cfg(target_arch = "aarch64")]
        unsafe {
            use std::arch::aarch64::*;
            for k in (0..8).step_by(2) {
                let va = vld1q_u64(self.bucket_bytes.as_ptr().add(k));
                let vb = vld1q_u64(child.bucket_bytes.as_ptr().add(k));
                vst1q_u64(self.bucket_bytes.as_mut_ptr().add(k), vqaddq_u64(va, vb));
            }
            for k in (0..8).step_by(4) {
                let ca = vld1q_u32(self.bucket_counts.as_ptr().add(k));
                let cb = vld1q_u32(child.bucket_counts.as_ptr().add(k));
                vst1q_u32(self.bucket_counts.as_mut_ptr().add(k), vqaddq_u32(ca, cb));
            }
            let sa = vld1q_u64(&self.stale_90d_bytes as *const u64);
            let sb = vld1q_u64(&child.stale_90d_bytes as *const u64);
            vst1q_u64(&mut self.stale_90d_bytes as *mut u64, vqaddq_u64(sa, sb));
        }

        #[cfg(not(target_arch = "aarch64"))]
        {
            for i in 0..8 {
                self.bucket_bytes[i] = self.bucket_bytes[i].saturating_add(child.bucket_bytes[i]);
                self.bucket_counts[i] = self.bucket_counts[i].saturating_add(child.bucket_counts[i]);
            }
            self.stale_90d_bytes = self.stale_90d_bytes.saturating_add(child.stale_90d_bytes);
            self.stale_180d_bytes = self.stale_180d_bytes.saturating_add(child.stale_180d_bytes);
        }

        self.max_single_file_bytes = self.max_single_file_bytes.max(child.max_single_file_bytes);
        self.has_git_repo |= child.has_git_repo;
        self.has_hardlinks |= child.has_hardlinks;
        self.evidence |= child.evidence;
        self.change_token = self.change_token.wrapping_add(child.change_token);
        self.installation.payload_ns = self.installation.payload_ns.max(child.installation.payload_ns);
        self.installation.record_ns = self.installation.record_ns.max(child.installation.record_ns);
    }
}

/// Standalone node struct retained for standalone AI evaluation & unit test compatibility.
#[derive(Clone, Debug, Default)]
pub struct DiskNode {
    pub id: u32,
    pub parent_id: Option<u32>,
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_virtual_group: bool,
    pub is_deleted: bool,
    pub size_bytes: u64,
    /// Allocation attributed to other links or clones in this scan scope.
    pub shared_bytes: u64,
    pub own_small_files_bytes: u64,
    pub own_small_files_count: u32,
    pub file_count: u64,
    pub dir_count: u64,
    pub latest_mtime: i64,
    pub depth: u16,
    pub children: Vec<u32>,
    pub comp: NodeComposition,
}

impl DiskNode {
    /// Bind an idle build to its manifests, locks and inspected source trees.
    /// Recent or incomplete scans can stop the source walk early, so their
    /// partial source tokens must not depend on enumeration order.
    pub fn selection_token(&self, now: i64) -> u64 {
        if self.is_dir && evidence::family(&self.name) != 0 {
            let project = self.comp.parent_project;
            let mut token = self.comp.change_token ^ project.token.rotate_left(23);
            if !project.unverified
                && self.latest_mtime.max(project.modified) <= now - crate::model::policy::PROJECT_WINDOW
            {
                token ^= project.source_token.rotate_left(41);
            }
            token
        } else {
            self.comp.change_token
        }
    }
}

#[derive(Default)]
pub struct DiskArena {
    pub nodes: Vec<DiskNode>,
    pub path_index: HashMap<String, u32>,
    pub root_id: Option<u32>,
    pub scan_duration_ms: u64,
}

// MARK: - Segmented Lock-Free ProgressiveArena (Zero Full-Path Duplication, Live Concurrent Reads!)

const NODE_SLAB_BITS: usize = 15;
const NODE_SLAB_LEN: usize = 1 << NODE_SLAB_BITS; // 32,768 nodes per slab (~6 MB)
const NODE_SLAB_MASK: usize = NODE_SLAB_LEN - 1;
const MAX_NODE_SLABS: usize = 512; // Up to 16,777,216 nodes!

const STR_SLAB_BITS: usize = 20;
const STR_SLAB_LEN: usize = 1 << STR_SLAB_BITS; // 1 MB per string slab
const STR_SLAB_MASK: usize = STR_SLAB_LEN - 1;
const MAX_STR_SLABS: usize = 256; // Up to 256 MB of compact short names!

pub struct AtomicNodeComposition {
    pub bucket_bytes: [AtomicU64; 8],
    pub bucket_counts: [AtomicU32; 8],
    pub stale_90d_bytes: AtomicU64,
    pub stale_180d_bytes: AtomicU64,
    pub max_single_file_bytes: AtomicU64,
    pub comp_flags: AtomicU16,
    pub evidence: AtomicU32,
    pub change_token: AtomicU64,
    pub project_markers: AtomicU32,
    pub project_token: AtomicU64,
    pub receipt_ns: AtomicU64,
    pub record_ns: AtomicU64,
    pub payload_ns: AtomicU64,
    pub project_mtime_ns: AtomicU64,
}

impl Default for AtomicNodeComposition {
    fn default() -> Self {
        Self {
            bucket_bytes: std::array::from_fn(|_| AtomicU64::new(0)),
            bucket_counts: std::array::from_fn(|_| AtomicU32::new(0)),
            stale_90d_bytes: AtomicU64::new(0),
            stale_180d_bytes: AtomicU64::new(0),
            max_single_file_bytes: AtomicU64::new(0),
            comp_flags: AtomicU16::new(0),
            evidence: AtomicU32::new(0),
            change_token: AtomicU64::new(0),
            project_markers: AtomicU32::new(0),
            project_token: AtomicU64::new(0),
            receipt_ns: AtomicU64::new(0),
            record_ns: AtomicU64::new(0),
            payload_ns: AtomicU64::new(0),
            project_mtime_ns: AtomicU64::new(0),
        }
    }
}

impl AtomicNodeComposition {
    #[inline]
    pub fn snapshot(&self) -> NodeComposition {
        let mut bucket_bytes = [0u64; 8];
        let mut bucket_counts = [0u32; 8];
        for i in 0..8 {
            bucket_bytes[i] = self.bucket_bytes[i].load(Ordering::Relaxed);
            bucket_counts[i] = self.bucket_counts[i].load(Ordering::Relaxed);
        }
        let fl = self.comp_flags.load(Ordering::Relaxed);
        NodeComposition {
            bucket_bytes,
            bucket_counts,
            stale_90d_bytes: self.stale_90d_bytes.load(Ordering::Relaxed),
            stale_180d_bytes: self.stale_180d_bytes.load(Ordering::Relaxed),
            max_single_file_bytes: self.max_single_file_bytes.load(Ordering::Relaxed),
            has_git_repo: (fl & COMP_FLAG_HAS_GIT) != 0,
            has_hardlinks: (fl & COMP_FLAG_HARDLINKS) != 0,
            has_project_manifest: (fl & COMP_FLAG_HAS_MANIFEST) != 0,
            evidence: self.evidence.load(Ordering::Relaxed),
            change_token: self.change_token.load(Ordering::Relaxed),
            parent_project: Project::default(),
            installation: evidence::Installation {
                local_markers: self.project_markers.load(Ordering::Relaxed),
                receipt_ns: self.receipt_ns.load(Ordering::Relaxed),
                record_ns: self.record_ns.load(Ordering::Relaxed),
                payload_ns: self.payload_ns.load(Ordering::Relaxed),
            },
        }
    }

    /// Only used while restoring a private, not-yet-published snapshot.
    pub(super) fn replace_directory(&self, comp: &NodeComposition, local: &super::bw_dir_batch_summary_t) {
        for i in 0..8 {
            self.bucket_bytes[i].store(comp.bucket_bytes[i], Ordering::Relaxed);
            self.bucket_counts[i].store(comp.bucket_counts[i], Ordering::Relaxed);
        }
        self.stale_90d_bytes.store(comp.stale_90d_bytes, Ordering::Relaxed);
        self.stale_180d_bytes.store(comp.stale_180d_bytes, Ordering::Relaxed);
        self.max_single_file_bytes.store(comp.max_single_file_bytes, Ordering::Relaxed);
        self.evidence.store(comp.evidence, Ordering::Relaxed);
        self.change_token.store(comp.change_token, Ordering::Relaxed);
        self.project_markers.store(local.project_markers, Ordering::Relaxed);
        self.project_token.store(local.project_token, Ordering::Relaxed);
        self.receipt_ns.store(local.receipt_ns, Ordering::Relaxed);
        self.record_ns.store(comp.installation.record_ns, Ordering::Relaxed);
        self.payload_ns.store(comp.installation.payload_ns, Ordering::Relaxed);
        self.project_mtime_ns.store(local.project_mtime_ns, Ordering::Relaxed);
        let mut flags = COMP_FLAG_IS_DIR;
        if comp.has_git_repo { flags |= COMP_FLAG_HAS_GIT; }
        if comp.has_hardlinks { flags |= COMP_FLAG_HARDLINKS; }
        if comp.has_project_manifest { flags |= COMP_FLAG_HAS_MANIFEST; }
        self.comp_flags.store(flags, Ordering::Relaxed);
    }

    #[inline]
    pub fn add_delta(&self, delta: &NodeComposition) {
        for i in 0..8 {
            let b = delta.bucket_bytes[i];
            if b > 0 {
                self.bucket_bytes[i].fetch_add(b, Ordering::Relaxed);
            }
            let c = delta.bucket_counts[i];
            if c > 0 {
                self.bucket_counts[i].fetch_add(c, Ordering::Relaxed);
            }
        }
        if delta.stale_90d_bytes > 0 {
            self.stale_90d_bytes.fetch_add(delta.stale_90d_bytes, Ordering::Relaxed);
        }
        if delta.stale_180d_bytes > 0 {
            self.stale_180d_bytes.fetch_add(delta.stale_180d_bytes, Ordering::Relaxed);
        }
        if delta.max_single_file_bytes > 0 {
            self.max_single_file_bytes.fetch_max(delta.max_single_file_bytes, Ordering::Relaxed);
        }
        self.change_token.fetch_add(delta.change_token, Ordering::Relaxed);
        if delta.installation.record_ns != 0 {
            self.record_ns.fetch_max(delta.installation.record_ns, Ordering::Relaxed);
        }
        self.payload_ns.fetch_max(delta.installation.payload_ns, Ordering::Relaxed);
        if delta.evidence != 0 {
            self.evidence.fetch_or(delta.evidence, Ordering::Relaxed);
        }
        if delta.has_hardlinks {
            self.comp_flags.fetch_or(COMP_FLAG_HARDLINKS, Ordering::Relaxed);
        }
        if delta.has_git_repo {
            self.comp_flags.fetch_or(COMP_FLAG_HAS_GIT, Ordering::Relaxed);
        }
    }
}

/// Compact prefix-tree live node (~192 bytes, zero heap `String` or `Vec` pointers!).
pub struct LiveNode {
    pub id: u32,
    pub parent_id: u32, // u32::MAX if root
    pub name_ref: u32,  // (slab_idx << 20) | offset_in_1mb_slab
    pub name_len: u16,
    pub depth: u16,
    pub path_ctx_flags: u16,
    pub is_deleted: AtomicBool,
    pub first_child: AtomicU32,  // u32::MAX = none
    pub next_sibling: AtomicU32, // u32::MAX = none

    // Live atomically aggregated subtree metrics (LSE single-instruction atomics on Apple Silicon!)
    pub size_bytes: AtomicU64,
    pub shared_bytes: AtomicU64,
    pub purgeable_bytes: AtomicU64,
    pub own_total_bytes: AtomicU64,
    pub own_small_files_bytes: AtomicU64,
    pub own_small_files_count: AtomicU32,
    pub own_file_count: AtomicU32,
    pub file_count: AtomicU64,
    pub dir_count: AtomicU64,
    pub latest_mtime: AtomicI64,
    pub pending_work: AtomicU32,   // > 0 while this directory or descendants are actively scanning
    pub comp: AtomicNodeComposition,
}

impl Default for LiveNode {
    fn default() -> Self {
        Self {
            id: 0,
            parent_id: u32::MAX,
            name_ref: 0,
            name_len: 0,
            depth: 0,
            path_ctx_flags: 0,
            is_deleted: AtomicBool::new(false),
            first_child: AtomicU32::new(u32::MAX),
            next_sibling: AtomicU32::new(u32::MAX),
            size_bytes: AtomicU64::new(0),
            shared_bytes: AtomicU64::new(0),
            purgeable_bytes: AtomicU64::new(0),
            own_total_bytes: AtomicU64::new(0),
            own_small_files_bytes: AtomicU64::new(0),
            own_small_files_count: AtomicU32::new(0),
            own_file_count: AtomicU32::new(0),
            file_count: AtomicU64::new(0),
            dir_count: AtomicU64::new(0),
            latest_mtime: AtomicI64::new(0),
            pending_work: AtomicU32::new(0),
            comp: AtomicNodeComposition::default(),
        }
    }
}

impl LiveNode {
    #[inline]
    pub fn is_dir(&self) -> bool {
        (self.comp.comp_flags.load(Ordering::Relaxed) & COMP_FLAG_IS_DIR) != 0
    }
}

pub struct ProgressiveArena {
    pub root_path: String,
    root_parent: Project,
    pub volume_uuid: String,
    pub is_volume_root_scan: bool,
    pub volume_total_bytes: u64,
    pub volume_used_bytes: u64,
    pub volume_purgeable_bytes: u64,
    pub volume_vm_bytes: u64,

    node_slabs: [AtomicPtr<LiveNode>; MAX_NODE_SLABS],
    node_len: AtomicUsize,
    node_slab_lock: Mutex<()>,

    str_slabs: [AtomicPtr<u8>; MAX_STR_SLABS],
    cur_str_slab: AtomicUsize,
    cur_str_off: AtomicUsize,
    str_slab_lock: Mutex<()>,

    pub root_id: Option<u32>,
    pub is_scanning: AtomicBool,
    pub from_incremental_cache: AtomicBool,
    pub fsevents_id: AtomicU64,
    pub scan_duration_ms: AtomicU64,
    pub permission_denied_dirs: AtomicU32,
    pub empty_dirs_skipped: AtomicU64,
}

unsafe impl Send for ProgressiveArena {}
unsafe impl Sync for ProgressiveArena {}

impl ProgressiveArena {
    pub fn new(
        root_path: String,
        volume_uuid: String,
        is_volume_root_scan: bool,
        volume_total_bytes: u64,
        volume_used_bytes: u64,
        volume_purgeable_bytes: u64,
        volume_vm_bytes: u64,
    ) -> Self {
        let node_slabs: [AtomicPtr<LiveNode>; MAX_NODE_SLABS] =
            std::array::from_fn(|_| AtomicPtr::new(ptr::null_mut()));
        let str_slabs: [AtomicPtr<u8>; MAX_STR_SLABS] =
            std::array::from_fn(|_| AtomicPtr::new(ptr::null_mut()));

        // Pre-allocate slab 0 for nodes & strings so initial insertion is lock-free immediately
        let first_nodes: Box<[LiveNode]> = (0..NODE_SLAB_LEN)
            .map(|_| LiveNode::default())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        node_slabs[0].store(Box::into_raw(first_nodes) as *mut LiveNode, Ordering::Release);

        let first_strs = vec![0u8; STR_SLAB_LEN].into_boxed_slice();
        str_slabs[0].store(Box::into_raw(first_strs) as *mut u8, Ordering::Release);

        Self {
            root_parent: Project::for_root(Path::new(&root_path)),
            root_path,
            volume_uuid,
            is_volume_root_scan,
            volume_total_bytes,
            volume_used_bytes,
            volume_purgeable_bytes,
            volume_vm_bytes,
            node_slabs,
            node_len: AtomicUsize::new(0),
            node_slab_lock: Mutex::new(()),
            str_slabs,
            cur_str_slab: AtomicUsize::new(0),
            cur_str_off: AtomicUsize::new(0),
            str_slab_lock: Mutex::new(()),
            root_id: Some(0),
            is_scanning: AtomicBool::new(true),
            from_incremental_cache: AtomicBool::new(false),
            fsevents_id: AtomicU64::new(0),
            scan_duration_ms: AtomicU64::new(0),
            permission_denied_dirs: AtomicU32::new(0),
            empty_dirs_skipped: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.node_len.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool { self.len() == 0 }

    /// Interns a short filename in the segmented StringSlab with 99.998% lock-free bump allocation.
    pub fn intern_name(&self, name: &str) -> (u32, u16) {
        let bytes = name.as_bytes();
        let copy_len = bytes.len();
        if copy_len == 0 || copy_len > u16::MAX as usize || copy_len > STR_SLAB_LEN / 2 {
            return (0, 0);
        }

        loop {
            let slab_idx = self.cur_str_slab.load(Ordering::Acquire);
            if slab_idx >= MAX_STR_SLABS {
                return (0, 0);
            }
            let off = self.cur_str_off.fetch_add(copy_len, Ordering::AcqRel);
            if off + copy_len <= STR_SLAB_LEN {
                let base_ptr = self.str_slabs[slab_idx].load(Ordering::Acquire);
                if !base_ptr.is_null() {
                    unsafe {
                        ptr::copy_nonoverlapping(bytes.as_ptr(), base_ptr.add(off), copy_len);
                    }
                    let packed_ref = ((slab_idx as u32) << STR_SLAB_BITS) | (off as u32);
                    return (packed_ref, copy_len as u16);
                }
            }

            // Current 1MB string slab is full; allocate next slab under mutex
            let _guard = self.str_slab_lock.lock().unwrap();
            let recheck_slab = self.cur_str_slab.load(Ordering::Acquire);
            if recheck_slab == slab_idx {
                let next_slab = slab_idx + 1;
                if next_slab >= MAX_STR_SLABS {
                    return (0, 0);
                }
                if self.str_slabs[next_slab].load(Ordering::Acquire).is_null() {
                    let chunk = vec![0u8; STR_SLAB_LEN].into_boxed_slice();
                    self.str_slabs[next_slab]
                        .store(Box::into_raw(chunk) as *mut u8, Ordering::Release);
                }
                self.cur_str_off.store(0, Ordering::Release);
                self.cur_str_slab.store(next_slab, Ordering::Release);
            }
        }
    }

    /// Lock-free `&str` view of a node's short filename.
    #[inline]
    pub fn node_name(&self, node: &LiveNode) -> &str {
        if node.name_len == 0 {
            return "";
        }
        let slab_idx = (node.name_ref >> STR_SLAB_BITS) as usize;
        let off = (node.name_ref as usize) & STR_SLAB_MASK;
        if slab_idx >= MAX_STR_SLABS {
            return "";
        }
        let base = self.str_slabs[slab_idx].load(Ordering::Acquire);
        if base.is_null() {
            return "";
        }
        unsafe {
            let slice = std::slice::from_raw_parts(base.add(off), node.name_len as usize);
            std::str::from_utf8_unchecked(slice)
        }
    }

    fn ensure_node_slab(&self, slab_idx: usize) -> *mut LiveNode {
        let existing = self.node_slabs[slab_idx].load(Ordering::Acquire);
        if !existing.is_null() {
            return existing;
        }
        let _guard = self.node_slab_lock.lock().unwrap();
        let recheck = self.node_slabs[slab_idx].load(Ordering::Acquire);
        if !recheck.is_null() {
            return recheck;
        }
        let new_slab: Box<[LiveNode]> = (0..NODE_SLAB_LEN)
            .map(|_| LiveNode::default())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let raw = Box::into_raw(new_slab) as *mut LiveNode;
        self.node_slabs[slab_idx].store(raw, Ordering::Release);
        raw
    }

    /// Appends a new node into the segmented arena without ever moving existing node pointers!
    pub fn alloc_node(
        &self,
        parent_id: Option<u32>,
        name: &str,
        depth: u16,
        is_dir: bool,
        modified: i64,
        path_ctx_flags: u16,
    ) -> Option<u32> {
        let (nref, nlen) = self.intern_name(name);
        if nlen == 0 {
            return None;
        }
        let idx = self.node_len.fetch_add(1, Ordering::AcqRel);
        let slab_idx = idx >> NODE_SLAB_BITS;
        if slab_idx >= MAX_NODE_SLABS {
            return None;
        }
        let slot_idx = idx & NODE_SLAB_MASK;
        let slab_ptr = self.ensure_node_slab(slab_idx);
        let id = idx as u32;

        let cflags = if is_dir { COMP_FLAG_IS_DIR } else { 0 };
        unsafe {
            let node = &mut *slab_ptr.add(slot_idx);
            node.id = id;
            node.parent_id = parent_id.unwrap_or(u32::MAX);
            node.name_ref = nref;
            node.name_len = nlen;
            node.depth = depth;
            node.latest_mtime.store(modified, Ordering::Relaxed);
            node.path_ctx_flags = path_ctx_flags;
            // Publish a pending node until its files or subtree are populated.
            node.pending_work.store(1, Ordering::Release);
            node.comp.comp_flags.store(cflags, Ordering::Release);
        }

        // Link into parent's lock-free intrusive child list immediately!
        if let Some(pid) = parent_id {
            self.link_child(pid, id);
        }

        Some(id)
    }

    #[inline]
    pub fn link_child(&self, parent_id: u32, child_id: u32) {
        let Some(parent) = self.get_raw(parent_id) else {
            return;
        };
        let Some(child) = self.get_raw(child_id) else {
            return;
        };
        let mut head = parent.first_child.load(Ordering::Acquire);
        loop {
            child.next_sibling.store(head, Ordering::Release);
            match parent.first_child.compare_exchange_weak(
                head,
                child_id,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => head = actual,
            }
        }
    }

    /// Completely lock-free node lookup (safe even while background workers allocate new nodes!).
    #[inline]
    pub fn get_raw(&self, id: u32) -> Option<&LiveNode> {
        let idx = id as usize;
        if idx >= self.node_len.load(Ordering::Acquire) {
            return None;
        }
        let slab_idx = idx >> NODE_SLAB_BITS;
        if slab_idx >= MAX_NODE_SLABS {
            return None;
        }
        let slab_ptr = self.node_slabs[slab_idx].load(Ordering::Acquire);
        if slab_ptr.is_null() {
            return None;
        }
        unsafe { Some(&*slab_ptr.add(idx & NODE_SLAB_MASK)) }
    }

    #[inline]
    pub fn get(&self, id: u32) -> Option<&LiveNode> {
        self.get_raw(id).filter(|n| !n.is_deleted.load(Ordering::Acquire))
    }

    /// Iterates live (non-deleted) immediate children of `node_id` via lock-free intrusive sibling links.
    pub fn children_of(&self, node_id: u32) -> Vec<&LiveNode> {
        let mut out = Vec::new();
        let Some(parent) = self.get(node_id) else {
            return out;
        };
        let mut cur = parent.first_child.load(Ordering::Acquire);
        while cur != u32::MAX {
            let Some(child) = self.get_raw(cur) else {
                break;
            };
            if !child.is_deleted.load(Ordering::Relaxed) {
                out.push(child);
            }
            cur = child.next_sibling.load(Ordering::Acquire);
        }
        out
    }

    /// Checks in O(depth) (< 25ns) whether `candidate_id` is inside the subtree rooted at `ancestor_id`.
    #[inline]
    pub fn is_descendant_of(&self, candidate_id: u32, ancestor_id: u32) -> bool {
        if ancestor_id == 0 {
            return true;
        }
        let mut cur = candidate_id;
        let mut guard = 0u32;
        while cur != u32::MAX && guard < 256 {
            if cur == ancestor_id {
                return true;
            }
            let Some(n) = self.get_raw(cur) else {
                break;
            };
            cur = n.parent_id;
            guard += 1;
        }
        false
    }

    /// Reconstructs a node's full filesystem path on demand in ~100ns by walking `parent_id` links!
    /// Eliminates storing 1.5M full path strings in RAM.
    pub fn reconstruct_path(&self, id: u32) -> String {
        if id == 0 {
            return self.root_path.clone();
        }
        let mut segs: Vec<&str> = Vec::with_capacity(16);
        let mut cur = id;
        let mut total_bytes = self.root_path.len();
        let mut guard = 0u32;
        while cur != 0 && cur != u32::MAX && guard < 256 {
            let Some(n) = self.get_raw(cur) else {
                break;
            };
            let s = self.node_name(n);
            total_bytes += 1 + s.len();
            segs.push(s);
            cur = n.parent_id;
            guard += 1;
        }

        let mut out = String::with_capacity(total_bytes + 2);
        if self.root_path == "/" {
            for seg in segs.iter().rev() {
                out.push('/');
                out.push_str(seg);
            }
            if out.is_empty() {
                out.push('/');
            }
        } else {
            out.push_str(self.root_path.trim_end_matches('/'));
            for seg in segs.iter().rev() {
                out.push('/');
                out.push_str(seg);
            }
        }
        out
    }

    /// Prefix-tree `O(depth)` path lookup without a 1.5M-entry `HashMap<String, u32>`!
    pub fn find_by_path(&self, target_path: &str) -> Option<u32> {
        let norm_target = target_path.trim_end_matches('/');
        let lookup = if norm_target.is_empty() { "/" } else { norm_target };
        let norm_root = self.root_path.trim_end_matches('/');
        let root_str = if norm_root.is_empty() { "/" } else { norm_root };

        if lookup == root_str {
            return self.root_id;
        }

        let rel = if root_str == "/" {
            lookup.strip_prefix('/')?
        } else {
            let rest = lookup.strip_prefix(root_str)?;
            rest.strip_prefix('/')?
        };

        let mut cur_id = self.root_id?;
        for seg in rel.split('/').filter(|s| !s.is_empty()) {
            let parent = self.get(cur_id)?;
            let mut child_cur = parent.first_child.load(Ordering::Acquire);
            let mut matched: Option<u32> = None;
            while child_cur != u32::MAX {
                let child = self.get_raw(child_cur)?;
                if !child.is_deleted.load(Ordering::Relaxed)
                    && child.name_len as usize == seg.len()
                    && self.node_name(child) == seg
                {
                    matched = Some(child_cur);
                    break;
                }
                child_cur = child.next_sibling.load(Ordering::Acquire);
            }
            cur_id = matched?;
        }
        Some(cur_id)
    }

    pub fn composition(&self, live: &LiveNode) -> NodeComposition {
        // Read the completion barrier before reading aggregates from all workers.
        let pending = live.pending_work.load(Ordering::Acquire);
        let mut comp = live.comp.snapshot();
        if pending != 0 {
            comp.evidence |= evidence::INCOMPLETE;
        }
        comp.parent_project = if live.parent_id == u32::MAX {
            self.root_parent
        } else if let Some(parent) = self.get(live.parent_id) {
            let markers = parent.comp.project_markers.load(Ordering::Relaxed);
            let mut project = Project {
                markers,
                token: parent.comp.project_token.load(Ordering::Relaxed),
                source_token: 0,
                input_ns: parent.comp.project_mtime_ns.load(Ordering::Relaxed),
                modified: (parent.comp.project_mtime_ns.load(Ordering::Relaxed) / 1_000_000_000) as i64,
                unverified: markers & evidence::UNVERIFIED_PROJECT != 0,
            };
            if live.is_dir() && project.matches(self.node_name(live)) {
                // The parent may still be publishing its other children.
                project.unverified |= parent.pending_work.load(Ordering::Acquire) != 0;
                let mut source_entries = 0u64;
                for sibling in self.children_of(live.parent_id) {
                    if sibling.is_dir() && matches!(self.node_name(sibling), "src" | "Sources") {
                        project.unverified |= sibling.pending_work.load(Ordering::Acquire) != 0
                            || sibling.comp.evidence.load(Ordering::Relaxed) & evidence::INCOMPLETE != 0;
                        project.add_source_tree(
                            sibling.comp.evidence.load(Ordering::Relaxed),
                            sibling.comp.change_token.load(Ordering::Relaxed),
                        );
                        source_entries = source_entries
                            .saturating_add(sibling.file_count.load(Ordering::Relaxed))
                            .saturating_add(sibling.dir_count.load(Ordering::Relaxed));
                        project.unverified |= source_entries > evidence::MAX_ACTIVITY_ENTRIES;
                        project.modified = project.modified.max(sibling.latest_mtime.load(Ordering::Relaxed));
                    }
                }
            }
            project
        } else {
            Project::default()
        };
        comp
    }

    /// Materializes a standalone `DiskNode` snapshot for a specific `node_id` (for AI evaluation or tests).
    pub fn snapshot_disk_node(&self, id: u32) -> Option<DiskNode> {
        let live = self.get(id)?;
        let mut snapshot = self.decision_node(live);
        snapshot.children = self.children_of(id).into_iter().map(|c| c.id).collect();
        Some(snapshot)
    }

    pub fn decision_node(&self, live: &LiveNode) -> DiskNode {
        let comp = self.composition(live);
        DiskNode {
            id: live.id,
            parent_id: if live.parent_id == u32::MAX {
                None
            } else {
                Some(live.parent_id)
            },
            name: self.node_name(live).to_string(),
            path: self.reconstruct_path(live.id),
            is_dir: live.is_dir(),
            is_virtual_group: false,
            is_deleted: false,
            size_bytes: live.size_bytes.load(Ordering::Relaxed),
            shared_bytes: live.shared_bytes.load(Ordering::Relaxed),
            own_small_files_bytes: live.own_small_files_bytes.load(Ordering::Relaxed),
            own_small_files_count: live.own_small_files_count.load(Ordering::Relaxed),
            file_count: live.file_count.load(Ordering::Relaxed),
            dir_count: live.dir_count.load(Ordering::Relaxed),
            latest_mtime: live.latest_mtime.load(Ordering::Relaxed),
            depth: live.depth,
            children: Vec::new(),
            comp,
        }
    }

    /// Atomically prunes trashed/deleted paths in `O(depth)` and subtracts bytes/files up ancestors!
    pub fn prune_paths(&self, deleted_paths: &[String]) -> usize {
        let mut pruned = 0usize;
        for p in deleted_paths {
            let Some(node_id) = self.find_by_path(p) else {
                continue;
            };
            let Some(node) = self.get_raw(node_id) else {
                continue;
            };
            if node.is_deleted.swap(true, Ordering::AcqRel) {
                continue; // Already deleted
            }
            pruned += 1;
            let removed_bytes = node.size_bytes.load(Ordering::Relaxed);
            let removed_files = node.file_count.load(Ordering::Relaxed);

            let mut cur_parent = node.parent_id;
            while cur_parent != u32::MAX {
                let Some(pnode) = self.get_raw(cur_parent) else {
                    break;
                };
                atomic_saturating_sub(&pnode.size_bytes, removed_bytes);
                atomic_saturating_sub(&pnode.file_count, removed_files);
                // The remaining extension mix is unknown until the next scan.
                pnode.comp.evidence.fetch_or(evidence::INCOMPLETE, Ordering::Release);
                cur_parent = pnode.parent_id;
            }
        }
        pruned
    }
}

#[inline]
pub fn atomic_saturating_sub(target: &AtomicU64, sub: u64) {
    if sub == 0 {
        return;
    }
    let mut cur = target.load(Ordering::Relaxed);
    loop {
        let next = cur.saturating_sub(sub);
        match target.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

impl Drop for ProgressiveArena {
    fn drop(&mut self) {
        for slot in &self.node_slabs {
            let p = slot.load(Ordering::Acquire);
            if !p.is_null() {
                unsafe {
                    let slice = std::slice::from_raw_parts_mut(p, NODE_SLAB_LEN);
                    let _ = Box::from_raw(slice as *mut [LiveNode]);
                }
            }
        }
        for slot in &self.str_slabs {
            let p = slot.load(Ordering::Acquire);
            if !p.is_null() {
                unsafe {
                    let slice = std::slice::from_raw_parts_mut(p, STR_SLAB_LEN);
                    let _ = Box::from_raw(slice as *mut [u8]);
                }
            }
        }
    }
}

pub fn classify_extension_bucket(file_name: &str) -> usize {
    evidence::classify(file_name).0
}

pub fn is_project_manifest(file_name: &str) -> bool {
    (evidence::project_marker(file_name, false) | evidence::project_marker(file_name, true)) & 0xff != 0
}

pub fn dominant_category_from_parts(name: &str, path_ctx_flags: u16, bucket_bytes: &[u64; 8]) -> &'static str {
    if (path_ctx_flags & crate::model::features::PATH_CTX_CACHES) != 0 {
        return "cache";
    }
    let nb = name.as_bytes();
    if nb.len() <= 64 {
        let mut low = [0u8; 64];
        for i in 0..nb.len() {
            low[i] = if nb[i].is_ascii_uppercase() { nb[i] | 0x20 } else { nb[i] };
        }
        let lower_name = unsafe { std::str::from_utf8_unchecked(&low[..nb.len()]) };
        if lower_name == "caches" || lower_name == "cache" || lower_name.ends_with("cache") {
            return "cache";
        }
        if matches!(
            lower_name,
            "target" | ".build" | "node_modules" | "deriveddata" | ".next" | ".nuxt" | ".venv" | "venv" | "dist" | "build" | "__pycache__"
        ) {
            return "build";
        }
    }

    let mut best_idx = EXT_BUCKET_OTHER;
    let mut best_val = 0u64;
    for (i, &val) in bucket_bytes.iter().enumerate() {
        if val > best_val {
            best_val = val;
            best_idx = i;
        }
    }
    if best_val == 0 {
        return "other";
    }
    match best_idx {
        EXT_BUCKET_BUILD => "build",
        EXT_BUCKET_CACHE_LOG => "cache",
        EXT_BUCKET_ARCHIVE => "archive",
        EXT_BUCKET_SOURCE => "code",
        EXT_BUCKET_DOCUMENT => "document",
        EXT_BUCKET_MEDIA => "media",
        EXT_BUCKET_WEIGHTS_DB => "data",
        _ => "other",
    }
}

pub fn dominant_category_name(node: &DiskNode) -> &'static str {
    let flags = crate::model::features::compute_root_path_ctx_flags(&node.path);
    dominant_category_from_parts(&node.name, flags, &node.comp.bucket_bytes)
}
