pub mod catalog;
pub mod cleaner;

use crate::scanner::arena::{is_project_manifest, ProgressiveArena};
use crate::scanner::dedup::SimdDedupSet;
use crate::scanner::{bw_configure_scanner_thread, bw_dir_batch_summary_t, bw_scan_dir_fast_batch};
use catalog::{RuleMatchKind, BUILTIN_CACHE_RULES};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
pub struct MatchedCacheEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub latest_mtime: i64,
    pub is_recently_active: bool,
    pub default_selected: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CacheRuleMatchGroup {
    pub rule_id: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub safety_tier: String,
    pub total_bytes: u64,
    pub item_count: usize,
    pub items: Vec<MatchedCacheEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CacheRulesScanReport {
    pub scan_duration_ms: u64,
    pub total_reclaimable_bytes: u64,
    pub safe_reclaimable_bytes: u64,
    pub total_matched_items: usize,
    pub groups: Vec<CacheRuleMatchGroup>,
}

struct CandidateMeta {
    group_idx: usize,
    name: String,
    path: PathBuf,
    root_dev: u64,
    needs_disk_walk: bool,
    initial_bytes: u64,
    initial_mtime: i64,
    min_bytes: u64,
    safety_tier: &'static str,
    recent_window_secs: i64,
    force_recent: bool,
}

struct SubdirWorkPool {
    queue: Mutex<VecDeque<(usize, PathBuf)>>,
    cvar: Condvar,
    in_flight: AtomicUsize,
    sleeping: AtomicUsize,
    done: AtomicBool,
}

/// Attempts an `O(depth)` zero-disk-I/O lookup from an existing converged `ProgressiveArena`!
#[inline]
fn try_resolve_from_arena(arena_opt: Option<&ProgressiveArena>, target: &Path) -> Option<(u64, i64)> {
    let arena = arena_opt?;
    let p_str = target.to_str()?;
    let id = arena.find_by_path(p_str)?;
    let node = arena.get(id)?;
    if node.pending_work.load(Ordering::Acquire) == 0 {
        Some((
            node.size_bytes.load(Ordering::Relaxed),
            node.latest_mtime.load(Ordering::Relaxed),
        ))
    } else {
        None
    }
}

/// Scans all built-in macOS & developer cache rules, reusing `ProgressiveArena` in-memory subtrees
/// with zero duplicate disk I/O whenever already scanned, and politely scanning remaining paths
/// using `QOS_CLASS_UTILITY` + `IOPOL_UTILITY` + reusable per-thread buffers!
pub fn scan_all_cache_rules(
    extra_workspace_roots: &[String],
    existing_arena: Option<&ProgressiveArena>,
) -> CacheRulesScanReport {
    let start = Instant::now();
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/Users"));

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let ws_group_idx = BUILTIN_CACHE_RULES.len();
    let mut candidates: Vec<CandidateMeta> = Vec::with_capacity(256);

    // Phase 1A: Shallow-enumerate candidate paths across built-in rules
    for (rule_idx, rule) in BUILTIN_CACHE_RULES.iter().enumerate() {
        let target_path = if rule.relative_path.starts_with('/') {
            PathBuf::from(rule.relative_path)
        } else {
            home.join(rule.relative_path)
        };
        let Ok(meta) = fs::symlink_metadata(&target_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }

        match rule.match_kind {
            RuleMatchKind::ExactDir => {
                if meta.is_dir() {
                    let name = target_path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| rule.title.to_string());
                    let cached = try_resolve_from_arena(existing_arena, &target_path);
                    candidates.push(CandidateMeta {
                        group_idx: rule_idx,
                        name,
                        path: target_path,
                        root_dev: meta.dev(),
                        needs_disk_walk: cached.is_none(),
                        initial_bytes: cached.map(|c| c.0).unwrap_or(0),
                        initial_mtime: cached.map(|c| c.1).unwrap_or_else(|| meta.mtime()),
                        min_bytes: 64 * 1024,
                        safety_tier: rule.safety_tier,
                        recent_window_secs: 1800,
                        force_recent: false,
                    });
                }
            }
            RuleMatchKind::ChildrenOfDir => {
                if !meta.is_dir() {
                    continue;
                }
                let Ok(rd) = fs::read_dir(&target_path) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if fname == "." || fname == ".." || fname == ".DS_Store" {
                        continue;
                    }
                    if rule
                        .excluded_child_prefixes
                        .iter()
                        .any(|ex| fname.eq_ignore_ascii_case(ex) || fname.starts_with(ex))
                    {
                        continue;
                    }
                    let cp = entry.path();
                    if let Ok(cmeta) = fs::symlink_metadata(&cp) {
                        if cmeta.file_type().is_symlink() {
                            continue;
                        }
                        let is_dir = cmeta.is_dir();
                        if is_dir {
                            let cached = try_resolve_from_arena(existing_arena, &cp);
                            candidates.push(CandidateMeta {
                                group_idx: rule_idx,
                                name: fname,
                                path: cp,
                                root_dev: cmeta.dev(),
                                needs_disk_walk: cached.is_none(),
                                initial_bytes: cached.map(|c| c.0).unwrap_or(0),
                                initial_mtime: cached.map(|c| c.1).unwrap_or_else(|| cmeta.mtime()),
                                min_bytes: 64 * 1024,
                                safety_tier: rule.safety_tier,
                                recent_window_secs: 1800,
                                force_recent: false,
                            });
                        } else {
                            let file_bytes = if cmeta.blocks() > 0 {
                                (cmeta.blocks() as u64).saturating_mul(512)
                            } else {
                                0
                            };
                            candidates.push(CandidateMeta {
                                group_idx: rule_idx,
                                name: fname,
                                path: cp,
                                root_dev: cmeta.dev(),
                                needs_disk_walk: false,
                                initial_bytes: file_bytes,
                                initial_mtime: cmeta.mtime(),
                                min_bytes: 64 * 1024,
                                safety_tier: rule.safety_tier,
                                recent_window_secs: 1800,
                                force_recent: false,
                            });
                        }
                    }
                }
            }
            RuleMatchKind::ExtensionsInDir(exts) => {
                if !meta.is_dir() {
                    continue;
                }
                let Ok(rd) = fs::read_dir(&target_path) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let cp = entry.path();
                    let ext_match = cp
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| exts.iter().any(|cand| e.eq_ignore_ascii_case(cand)))
                        .unwrap_or(false);
                    if !ext_match {
                        continue;
                    }
                    if let Ok(cmeta) = fs::symlink_metadata(&cp) {
                        if cmeta.is_file() {
                            let file_bytes = if cmeta.blocks() > 0 {
                                (cmeta.blocks() as u64).saturating_mul(512)
                            } else {
                                0
                            };
                            candidates.push(CandidateMeta {
                                group_idx: rule_idx,
                                name: entry.file_name().to_string_lossy().into_owned(),
                                path: cp,
                                root_dev: cmeta.dev(),
                                needs_disk_walk: false,
                                initial_bytes: file_bytes,
                                initial_mtime: cmeta.mtime(),
                                min_bytes: 512 * 1024,
                                safety_tier: rule.safety_tier,
                                recent_window_secs: 0,
                                force_recent: false,
                            });
                        }
                    }
                }
            }
        }
    }

    // Phase 1B: Shallow-enumerate developer project build artifact directories
    let mut workspace_roots: Vec<PathBuf> = Vec::new();
    let mut seen_roots = HashSet::new();
    for candidate in ["Developer", "Projects", "Code", "workspace", "repos"] {
        let p = home.join(candidate);
        if p.is_dir() {
            if let Ok(canon) = fs::canonicalize(&p) {
                if seen_roots.insert(canon.clone()) {
                    workspace_roots.push(canon);
                }
            }
        }
    }
    for extra in extra_workspace_roots {
        let p = PathBuf::from(extra);
        if p.is_dir() {
            if let Ok(canon) = fs::canonicalize(&p) {
                if seen_roots.insert(canon.clone()) {
                    workspace_roots.push(canon);
                }
            }
        }
    }
    let current_exe_dir = std::env::current_dir().ok();
    for root in &workspace_roots {
        collect_workspace_artifact_candidates(
            root,
            0,
            2,
            ws_group_idx,
            &current_exe_dir,
            existing_arena,
            &mut candidates,
        );
    }

    // Phase 2: Polite, E-core-friendly Work-Stealing ONLY for candidates not already in ProgressiveArena!
    let cand_bytes: Vec<AtomicU64> = candidates
        .iter()
        .map(|c| AtomicU64::new(c.initial_bytes))
        .collect();
    let cand_mtime: Vec<AtomicI64> = candidates
        .iter()
        .map(|c| AtomicI64::new(c.initial_mtime))
        .collect();

    let mut init_queue = VecDeque::with_capacity(candidates.len() * 2);
    for (idx, c) in candidates.iter().enumerate() {
        if c.needs_disk_walk {
            init_queue.push_back((idx, c.path.clone()));
        }
    }

    if !init_queue.is_empty() {
        let initial_in_flight = init_queue.len();
        let pool = SubdirWorkPool {
            queue: Mutex::new(init_queue),
            cvar: Condvar::new(),
            in_flight: AtomicUsize::new(initial_in_flight),
            sleeping: AtomicUsize::new(0),
            done: AtomicBool::new(false),
        };

        let worker_count = thread::available_parallelism()
            .map(|n| (n.get() / 3).clamp(3, 6))
            .unwrap_or(4);
        let dedup = SimdDedupSet::new();

        thread::scope(|s| {
            for worker_idx in 0..worker_count {
                let pool_ref = &pool;
                let cand_ref = &candidates;
                let bytes_ref = &cand_bytes;
                let mtime_ref = &cand_mtime;
                let dedup_ref = &dedup;

                s.spawn(move || {
                    unsafe {
                        // Lead thread stays responsive under external CPU contention; peers run on E-core friendly UTILITY
                        bw_configure_scanner_thread(if worker_idx == 0 { 1 } else { 0 }, 0);
                    }

                    // One reusable 128KB (+64B NEON guard) buffer for this worker thread!
                    let mut thread_buf = vec![0u8; 131_072 + 64];
                    let mut local_stack: Vec<(usize, PathBuf)> = Vec::with_capacity(32);

                    loop {
                        let next_item = if let Some(local) = local_stack.pop() {
                            Some(local)
                        } else {
                            let mut q = pool_ref.queue.lock().unwrap();
                            loop {
                                if pool_ref.done.load(Ordering::Acquire) {
                                    break None;
                                }
                                if let Some(item) = q.pop_front() {
                                    break Some(item);
                                }
                                if pool_ref.in_flight.load(Ordering::Acquire) == 0 {
                                    pool_ref.done.store(true, Ordering::Release);
                                    pool_ref.cvar.notify_all();
                                    break None;
                                }
                                pool_ref.sleeping.fetch_add(1, Ordering::Relaxed);
                                q = pool_ref.cvar.wait(q).unwrap();
                                pool_ref.sleeping.fetch_sub(1, Ordering::Relaxed);
                            }
                        };

                        let Some((cidx, dir_path)) = next_item else {
                            break;
                        };

                        let root_dev = cand_ref[cidx].root_dev as i32;
                        let mut discovered_subdirs: Vec<(usize, PathBuf)> = Vec::new();

                        struct RuleBatchCtx<'a> {
                            dir_path: &'a Path,
                            cand_idx: usize,
                            dedup: &'a SimdDedupSet,
                            subdirs: &'a mut Vec<(usize, PathBuf)>,
                        }

                        extern "C" fn on_rule_subdir(
                            raw_ctx: *mut libc::c_void,
                            raw_name: *const libc::c_char,
                            name_len: u32,
                            _dev: i32,
                            _entry_hint: u32,
                            _flags: u32,
                        ) {
                            unsafe {
                                let ctx = &mut *(raw_ctx as *mut RuleBatchCtx<'_>);
                                let slice =
                                    std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                                let s = String::from_utf8_lossy(slice);
                                ctx.subdirs
                                    .push((ctx.cand_idx, ctx.dir_path.join(s.as_ref())));
                            }
                        }

                        extern "C" fn on_rule_dedup(
                            raw_ctx: *mut libc::c_void,
                            dev: i32,
                            dedup_id: u64,
                            is_clone: bool,
                        ) -> bool {
                            unsafe {
                                let ctx = &*(raw_ctx as *mut RuleBatchCtx<'_>);
                                ctx.dedup.insert(dev, dedup_id, is_clone)
                            }
                        }

                        if let Some(s_str) = dir_path.to_str() {
                            if let Ok(c_str) = CString::new(s_str) {
                                let mut summary = bw_dir_batch_summary_t::default();
                                let mut rctx = RuleBatchCtx {
                                    dir_path: &dir_path,
                                    cand_idx: cidx,
                                    dedup: dedup_ref,
                                    subdirs: &mut discovered_subdirs,
                                };
                                unsafe {
                                    let _ = bw_scan_dir_fast_batch(
                                        -1,
                                        c_str.as_ptr(),
                                        thread_buf.as_mut_ptr() as *mut libc::c_char,
                                        131_072,
                                        root_dev,
                                        -1,
                                        false,
                                        1,
                                        0,
                                        0,
                                        u64::MAX, // zero per-file FFI callbacks: aggregate all files in C SIMD loop!
                                        0,
                                        &mut summary,
                                        &mut rctx as *mut RuleBatchCtx<'_> as *mut libc::c_void,
                                        Some(on_rule_subdir),
                                        None,
                                        Some(on_rule_dedup),
                                    );
                                }
                                if summary.own_total_bytes > 0 {
                                    bytes_ref[cidx]
                                        .fetch_add(summary.own_total_bytes, Ordering::Relaxed);
                                }
                                if summary.latest_mtime > 0 {
                                    mtime_ref[cidx]
                                        .fetch_max(summary.latest_mtime, Ordering::Relaxed);
                                }
                            }
                        }

                        if !discovered_subdirs.is_empty() {
                            pool_ref
                                .in_flight
                                .fetch_add(discovered_subdirs.len(), Ordering::AcqRel);
                            let sleeping = pool_ref.sleeping.load(Ordering::Relaxed);
                            if sleeping == 0 && local_stack.len() < 24 {
                                local_stack.extend(discovered_subdirs);
                            } else {
                                let cnt = discovered_subdirs.len();
                                let mut q = pool_ref.queue.lock().unwrap();
                                q.extend(discovered_subdirs);
                                drop(q);
                                if sleeping > 1 && cnt > 1 {
                                    pool_ref.cvar.notify_all();
                                } else if sleeping > 0 {
                                    pool_ref.cvar.notify_one();
                                }
                            }
                        }

                        if pool_ref.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
                            let q = pool_ref.queue.lock().unwrap();
                            if q.is_empty() && local_stack.is_empty() {
                                pool_ref.done.store(true, Ordering::Release);
                                pool_ref.cvar.notify_all();
                            }
                        }
                    }
                });
            }
        });
    }

    // Phase 3: Assemble categorized rule match groups
    let mut bucketed: Vec<Vec<MatchedCacheEntry>> = vec![Vec::new(); BUILTIN_CACHE_RULES.len() + 1];

    for (idx, c) in candidates.into_iter().enumerate() {
        let sz = cand_bytes[idx].load(Ordering::Relaxed);
        if sz < c.min_bytes {
            continue;
        }
        let mtime = cand_mtime[idx].load(Ordering::Relaxed);
        let recent = c.force_recent
            || (c.recent_window_secs > 0 && now_unix.saturating_sub(mtime) < c.recent_window_secs);
        let default_sel = match c.safety_tier {
            "safe" => !recent,
            "recreate_cost" => c.group_idx == ws_group_idx && !recent,
            _ => false,
        };
        bucketed[c.group_idx].push(MatchedCacheEntry {
            name: c.name,
            path: c.path.to_string_lossy().into_owned(),
            size_bytes: sz,
            latest_mtime: mtime,
            is_recently_active: recent,
            default_selected: default_sel,
        });
    }

    let mut groups = Vec::new();
    for (rule_idx, rule) in BUILTIN_CACHE_RULES.iter().enumerate() {
        let mut items = std::mem::take(&mut bucketed[rule_idx]);
        if items.is_empty() {
            continue;
        }
        items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        let total_bytes: u64 = items.iter().map(|i| i.size_bytes).sum();
        let item_count = items.len();
        groups.push(CacheRuleMatchGroup {
            rule_id: rule.id.to_string(),
            category: rule.category.to_string(),
            title: rule.title.to_string(),
            description: rule.description.to_string(),
            safety_tier: rule.safety_tier.to_string(),
            total_bytes,
            item_count,
            items,
        });
    }

    let mut ws_items = std::mem::take(&mut bucketed[ws_group_idx]);
    if !ws_items.is_empty() {
        ws_items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        let total_bytes: u64 = ws_items.iter().map(|i| i.size_bytes).sum();
        let item_count = ws_items.len();
        groups.push(CacheRuleMatchGroup {
            rule_id: "workspace.project_build_artifacts".to_string(),
            category: "工程构建产物".to_string(),
            title: "本地代码工程构建与依赖目录 (target / node_modules / .venv / .next)".to_string(),
            description: "自动识别包含工程清单的项目派生目录；7 天内活跃编译中的项目默认不勾选".to_string(),
            safety_tier: "recreate_cost".to_string(),
            total_bytes,
            item_count,
            items: ws_items,
        });
    }

    groups.sort_by(|a, b| b.total_bytes.cmp(&a.total_bytes));

    let mut total_reclaimable = 0u64;
    let mut safe_reclaimable = 0u64;
    let mut total_items = 0usize;

    for g in &groups {
        total_reclaimable = total_reclaimable.saturating_add(g.total_bytes);
        if g.safety_tier == "safe" || g.safety_tier == "recreate_cost" {
            for it in &g.items {
                if it.default_selected {
                    safe_reclaimable = safe_reclaimable.saturating_add(it.size_bytes);
                }
            }
        }
        total_items += g.item_count;
    }

    CacheRulesScanReport {
        scan_duration_ms: start.elapsed().as_millis() as u64,
        total_reclaimable_bytes: total_reclaimable,
        safe_reclaimable_bytes: safe_reclaimable,
        total_matched_items: total_items,
        groups,
    }
}

fn collect_workspace_artifact_candidates(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    group_idx: usize,
    active_cwd: &Option<PathBuf>,
    existing_arena: Option<&ProgressiveArena>,
    out: &mut Vec<CandidateMeta>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };

    let mut has_manifest = false;
    let mut subdirs = Vec::new();

    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if is_project_manifest(&fname) {
            has_manifest = true;
        }
        let cp = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&cp) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                subdirs.push((fname, cp, meta.dev(), meta.mtime()));
            }
        }
    }

    let project_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    for (dname, dpath, dev, mtime) in subdirs {
        let is_artifact = matches!(
            dname.as_str(),
            "target" | "node_modules" | ".next" | ".nuxt" | ".turbo" | ".venv" | "venv" | "__pycache__" | "DerivedData"
        );

        if is_artifact && has_manifest {
            let in_active_cwd = active_cwd
                .as_ref()
                .map(|cwd| dpath.starts_with(cwd))
                .unwrap_or(false);
            let cached = try_resolve_from_arena(existing_arena, &dpath);

            out.push(CandidateMeta {
                group_idx,
                name: format!("{} / {}", project_name, dname),
                path: dpath,
                root_dev: dev,
                needs_disk_walk: cached.is_none(),
                initial_bytes: cached.map(|c| c.0).unwrap_or(0),
                initial_mtime: cached.map(|c| c.1).unwrap_or(mtime),
                min_bytes: 2 * 1024 * 1024,
                safety_tier: "recreate_cost",
                recent_window_secs: 7 * 86_400,
                force_recent: in_active_cwd,
            });
        } else if !dname.starts_with('.') && dname != "node_modules" && dname != "target" {
            collect_workspace_artifact_candidates(
                &dpath,
                depth + 1,
                max_depth,
                group_idx,
                active_cwd,
                existing_arena,
                out,
            );
        }
    }
}
