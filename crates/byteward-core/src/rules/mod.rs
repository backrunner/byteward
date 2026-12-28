pub mod catalog;
pub mod cleaner;
mod copy_check;

use crate::model::{features, policy, DecisionVerdict, TinyDecisionModel};
use crate::scanner::arena::{DiskNode, ProgressiveArena};
use crate::scanner::dedup::SimdDedupSet;
use crate::scanner::evidence::{self, Project};
use crate::scanner::{bw_configure_scanner_thread, bw_dir_batch_summary_t, bw_scan_dir_fast_batch};
use catalog::{RuleMatchKind, BUILTIN_CACHE_RULES};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
pub struct MatchedCacheEntry {
    pub is_directory: bool,
    pub shared_bytes: u64,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub latest_mtime: i64,
    pub is_recently_active: bool,
    pub default_selected: bool,
    pub bulk_eligible: bool,
    pub ai_verdict: DecisionVerdict,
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

/// A parent directory's mtime does not reflect changes in deeper descendants.
/// Consult the journal once, then reuse only completed, unaffected subtrees.
struct CachedScan<'a> {
    arena: &'a ProgressiveArena,
    changes: HashSet<String>,
}

impl<'a> CachedScan<'a> {
    fn new(arena: &'a ProgressiveArena) -> Option<Self> {
        let (_, changes) = crate::scanner::snapshot::pending_changes(
            &arena.root_path,
            arena.fsevents_id.load(Ordering::Acquire),
        )?;
        Some(Self { arena, changes })
    }

    fn lookup(&self, path: &Path, meta: &fs::Metadata) -> Option<DiskNode> {
        if !meta.is_dir()
            || self.changes.iter().any(|changed| {
                Path::new(changed).starts_with(path) || path.parent() == Some(Path::new(changed))
            })
        {
            return None;
        }
        let live = self.arena.get(self.arena.find_by_path(path.to_str()?)?)?;
        if live.pending_work.load(Ordering::Acquire) != 0
            || !live.is_dir()
            || live.latest_mtime.load(Ordering::Relaxed) < meta.mtime()
            || live.comp.evidence.load(Ordering::Relaxed) & evidence::INCOMPLETE != 0
        {
            return None;
        }
        Some(self.arena.decision_node(live))
    }
}

struct CandidateMeta {
    group_idx: usize,
    path: PathBuf,
    root_dev: u64,
    needs_disk_walk: bool,
    min_bytes: u64,
    node: Mutex<DiskNode>,
    hardlinks: Mutex<HashMap<u64, u32>>,
}

impl CandidateMeta {
    fn new(
        path: PathBuf,
        meta: fs::Metadata,
        group_idx: usize,
        min_bytes: u64,
        cache: Option<&CachedScan<'_>>,
        project: Project,
        now: i64,
    ) -> Option<Self> {
        if !meta.is_dir() && !meta.is_file() {
            return None;
        }
        let path_str = path.to_str()?;
        let name = path.file_name()?.to_str()?;
        // FSEvents is asynchronous. Even a clean journal can briefly miss an
        // in-place edit or new backup in a deep child. A snapshot can rule a
        // directory out, but only a new metadata walk can admit it to bulk
        // selection. Use the same current project for both assessments.
        let cached = cache
            .and_then(|scan| scan.lookup(&path, &meta))
            .and_then(|mut node| {
                // A volume-wide first-link charge does not say whether a
                // separate name outside this candidate would keep the blocks.
                if node.comp.has_hardlinks || node.shared_bytes != 0 {
                    return None;
                }
                node.comp.parent_project = project;
                let x = features::extract_at(&node, now);
                (policy::assess(&node, &x, now).multiplier() == 0.0).then_some(node)
            });
        let needs_disk_walk = meta.is_dir() && cached.is_none();
        let mut node = cached.unwrap_or_else(|| DiskNode {
            path: path_str.into(),
            name: name.into(),
            is_dir: meta.is_dir(),
            latest_mtime: meta.mtime(),
            ..Default::default()
        });
        node.comp.parent_project = project;
        if meta.is_file() {
            let bytes = if meta.nlink() == 1 {
                meta.blocks().saturating_mul(512)
            } else {
                0
            };
            let (bucket, flags) = evidence::classify(name);
            node.size_bytes = bytes;
            node.file_count = 1;
            node.comp.evidence = flags;
            node.comp.change_token = evidence::file_change_token(&meta);
            node.comp.bucket_bytes[bucket] = bytes;
            node.comp.bucket_counts[bucket] = 1;
            node.comp.max_single_file_bytes = bytes;
            node.comp.stale_90d_bytes = if meta.mtime() < now - 90 * 86400 { bytes } else { 0 };
            node.comp.stale_180d_bytes = if meta.mtime() < now - 180 * 86400 {
                bytes
            } else {
                0
            };
        }
        node.comp.evidence |= evidence::path_signals(&path, &meta);
        Some(Self {
            group_idx,
            path,
            root_dev: meta.dev(),
            needs_disk_walk,
            min_bytes,
            node: Mutex::new(node),
            hardlinks: Mutex::default(),
        })
    }
}

struct SubdirWorkPool {
    queue: Mutex<VecDeque<(usize, PathBuf)>>,
    cvar: Condvar,
    in_flight: AtomicUsize,
    sleeping: AtomicUsize,
    done: AtomicBool,
}

pub fn scan_all_cache_rules(
    extra_workspace_roots: &[String],
    existing_arena: Option<&ProgressiveArena>,
) -> CacheRulesScanReport {
    scan_with_model(
        extra_workspace_roots,
        existing_arena,
        &TinyDecisionModel::load_embedded(),
    )
}

pub fn scan_with_model(
    extra_workspace_roots: &[String],
    existing_arena: Option<&ProgressiveArena>,
    model: &TinyDecisionModel,
) -> CacheRulesScanReport {
    let start = Instant::now();
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/Users"));

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let cache = existing_arena.and_then(CachedScan::new);
    let existing_arena = cache.as_ref();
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

        if matches!(rule.match_kind, RuleMatchKind::ExactDir) {
            if meta.is_dir() {
                candidates.extend(CandidateMeta::new(
                    target_path,
                    meta,
                    rule_idx,
                    64 * 1024,
                    existing_arena,
                    Project::default(),
                    now_unix,
                ));
            }
            continue;
        }
        let Ok(entries) = fs::read_dir(&target_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name == ".DS_Store" || rule.excludes(name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let min_bytes = if let RuleMatchKind::ExtensionsInDir(exts) = rule.match_kind {
                if !meta.is_file()
                    || !path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| exts.iter().any(|e| e.eq_ignore_ascii_case(ext)))
                {
                    continue;
                }
                512 * 1024
            } else {
                64 * 1024
            };
            candidates.extend(CandidateMeta::new(
                path,
                meta,
                rule_idx,
                min_bytes,
                existing_arena,
                Project::default(),
                now_unix,
            ));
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
    for root in &workspace_roots {
        collect_workspace_artifact_candidates(root, 0, 2, now_unix, existing_arena, &mut candidates);
    }

    // Phase 2: share the disk work across candidates, after deduplicating paths.
    let mut seen_paths = HashSet::new();
    candidates.retain(|c| seen_paths.insert(c.path.clone()));

    collect_metadata(&candidates, now_unix);

    // A single rule can yield eligible and review-only items. Keep them in
    // separate UI groups, and carry each decision through search and presets.
    let mut bucketed: BTreeMap<(usize, &str), Vec<MatchedCacheEntry>> = BTreeMap::new();
    for c in candidates {
        let node = c.node.into_inner().unwrap();
        if node.size_bytes < c.min_bytes {
            continue;
        }
        let workspace = c.group_idx == ws_group_idx;
        let x = features::extract_at(&node, now_unix);
        let assessment = policy::assess(&node, &x, now_unix);
        let verdict = assessment.verdict(model.infer_probabilities(&x), node.selection_token(now_unix));
        let eligible = verdict.bulk_selectable(policy::DEFAULT_THRESHOLD);
        let tier = match verdict.safety_tier.as_str() {
            "safe" if eligible => "safe",
            "recreate_cost" if eligible => "recreate_cost",
            _ => "review",
        };
        let name = if workspace {
            let parent = c.path.parent().and_then(Path::file_name).unwrap_or_default();
            format!("{} / {}", parent.to_string_lossy(), node.name)
        } else {
            node.name
        };
        bucketed
            .entry((c.group_idx, tier))
            .or_default()
            .push(MatchedCacheEntry {
                is_directory: node.is_dir,
                shared_bytes: node.shared_bytes,
                name,
                path: node.path,
                size_bytes: node.size_bytes,
                latest_mtime: node.latest_mtime,
                is_recently_active: assessment.recent,
                default_selected: eligible && (tier == "safe" || workspace),
                bulk_eligible: eligible,
                ai_verdict: verdict,
            });
    }

    let mut groups = Vec::new();
    for ((idx, tier), mut items) in bucketed {
        let (id, category, title, description, original_tier) = match BUILTIN_CACHE_RULES.get(idx) {
            Some(r) => (r.id, r.category, r.title, r.description, r.safety_tier),
            None => (
                "workspace.project_build_artifacts",
                "工程构建产物",
                "本地工程构建产物",
                "已找到匹配源码，至少 7 天未发现改动。可按需核对副本",
                "recreate_cost",
            ),
        };
        let split = tier != original_tier;
        items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.path.cmp(&b.path)));
        groups.push(CacheRuleMatchGroup {
            rule_id: if split { format!("{id}.{tier}") } else { id.into() },
            category: category.into(),
            title: if idx == ws_group_idx && tier == "review" {
                "待确认的工程产物与依赖".into()
            } else {
                title.into()
            },
            description: if idx == ws_group_idx && tier == "review" {
                "这些项目需要逐项确认，展开查看各项原因".into()
            } else if split && tier == "review" {
                "有活跃或需保护的内容，展开查看各项原因".into()
            } else {
                description.into()
            },
            safety_tier: tier.into(),
            total_bytes: items.iter().map(|it| it.size_bytes).sum(),
            item_count: items.len(),
            items,
        });
    }

    groups.sort_by_key(|g| std::cmp::Reverse(g.total_bytes));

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

fn collect_metadata(candidates: &[CandidateMeta], now_unix: i64) {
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
                let cand_ref = candidates;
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
                            hardlinks: &'a Mutex<HashMap<u64, u32>>,
                            subdirs: &'a mut Vec<(usize, PathBuf)>,
                            newest_subdir: i64,
                            invalid_name: bool,
                        }

                        extern "C" fn on_rule_subdir(
                            raw_ctx: *mut libc::c_void,
                            raw_name: *const libc::c_char,
                            name_len: u32,
                            _dev: i32,
                            _entry_hint: u32,
                            modified: i64,
                            _flags: u32,
                        ) {
                            unsafe {
                                let ctx = &mut *(raw_ctx as *mut RuleBatchCtx<'_>);
                                let slice =
                                    std::slice::from_raw_parts(raw_name as *const u8, name_len as usize);
                                ctx.newest_subdir = ctx.newest_subdir.max(modified);
                                let Ok(name) = std::str::from_utf8(slice) else {
                                    ctx.invalid_name = true;
                                    return;
                                };
                                ctx.subdirs.push((ctx.cand_idx, ctx.dir_path.join(name)));
                            }
                        }

                        extern "C" fn on_rule_dedup(
                            raw_ctx: *mut libc::c_void,
                            dev: i32,
                            dedup_id: u64,
                            is_clone: bool,
                            file_id: u64,
                            nlink: u32,
                        ) -> bool {
                            unsafe {
                                let ctx = &*(raw_ctx as *mut RuleBatchCtx<'_>);
                                // Count once only when all directory entries of
                                // this inode are in this one cleanup candidate.
                                if nlink > 1 {
                                    let Ok(mut links) = ctx.hardlinks.lock() else {
                                        return false;
                                    };
                                    let seen = links.entry(file_id).or_default();
                                    *seen = seen.saturating_add(1);
                                    if *seen != nlink {
                                        return false;
                                    }
                                }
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
                                    hardlinks: &cand_ref[cidx].hardlinks,
                                    subdirs: &mut discovered_subdirs,
                                    newest_subdir: 0,
                                    invalid_name: false,
                                };
                                let rc = unsafe {
                                    bw_scan_dir_fast_batch(
                                        -1,
                                        c_str.as_ptr(),
                                        thread_buf.as_mut_ptr() as *mut libc::c_char,
                                        131_072,
                                        root_dev,
                                        -1,
                                        false,
                                        1,
                                        true,
                                        now_unix - 90 * 86400,
                                        now_unix - 180 * 86400,
                                        u64::MAX, // zero per-file FFI callbacks: aggregate all files in C SIMD loop!
                                        0,
                                        &mut summary,
                                        &mut rctx as *mut RuleBatchCtx<'_> as *mut libc::c_void,
                                        Some(on_rule_subdir),
                                        None,
                                        Some(on_rule_dedup),
                                    )
                                };
                                // Merge only after I/O, once per directory. Tiny files and
                                // child repositories carry the same weight as in the arena.
                                let candidate = &cand_ref[cidx];
                                let mut node = candidate.node.lock().unwrap();
                                let comp = summary.composition(rc < 0 || rctx.invalid_name);
                                node.size_bytes = node.size_bytes.saturating_add(summary.own_total_bytes);
                                node.shared_bytes =
                                    node.shared_bytes.saturating_add(summary.shared_dedup_bytes);
                                node.file_count += summary.own_file_count as u64;
                                node.latest_mtime = node
                                    .latest_mtime
                                    .max(summary.latest_mtime)
                                    .max(rctx.newest_subdir);
                                if dir_path == candidate.path {
                                    node.comp.installation.local_markers = summary.project_markers;
                                    node.comp.installation.receipt_ns = summary.receipt_ns;
                                }
                                node.comp.merge_from(&comp);
                                if comp.has_project_manifest {
                                    if dir_path == candidate.path {
                                        node.comp.has_project_manifest = true;
                                    } else {
                                        node.comp.evidence |= evidence::NESTED_MANIFEST;
                                    }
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
}

fn collect_workspace_artifact_candidates(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    now: i64,
    existing_arena: Option<&CachedScan<'_>>,
    out: &mut Vec<CandidateMeta>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };

    let mut project = Project::default();
    let mut subdirs = Vec::new();

    for entry in rd {
        let Ok(entry) = entry else {
            project.unverified = true;
            continue;
        };
        let Ok(fname) = entry.file_name().into_string() else {
            project.unverified = true;
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            project.unverified = true;
            continue;
        };
        project.observe_meta(&fname, &meta);
        if meta.is_dir() {
            subdirs.push((fname, entry.path(), meta));
        }
    }
    if subdirs
        .iter()
        .any(|(name, _, meta)| project.matches(name) && meta.mtime() <= now - policy::PROJECT_WINDOW)
    {
        project.check_activity(dir, now);
    }

    for (dname, dpath, meta) in subdirs {
        if (evidence::family(&dname) != 0 || dname == "DerivedData") && project.has_manifest() {
            if let Some(candidate) = CandidateMeta::new(
                dpath,
                meta,
                BUILTIN_CACHE_RULES.len(),
                2 * 1024 * 1024,
                existing_arena,
                project,
                now,
            ) {
                out.push(candidate);
            }
        } else if !dname.starts_with('.') && dname != "node_modules" && dname != "target" {
            collect_workspace_artifact_candidates(&dpath, depth + 1, max_depth, now, existing_arena, out);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_directory_parallel, LiveScanState};
    use std::sync::Arc;

    #[test]
    fn stale_bytes_use_strict_cutoffs_in_batches_and_single_files() {
        use std::time::Duration;

        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "byteward-age-{}-{}",
            std::process::id(),
            epoch.as_nanos()
        ));
        fs::create_dir(&root).unwrap();

        let now = 1_800_000_000_i64;
        let candidate = |path: &Path| {
            CandidateMeta::new(
                path.to_owned(),
                fs::symlink_metadata(path).unwrap(),
                0,
                0,
                None,
                Project::default(),
                now,
            )
            .unwrap()
        };
        let mut expected = [0_u64; 3];
        // Two full 64-entry batches plus a tail, including both exact boundaries.
        for i in 0..135 {
            let age = (if i % 6 < 3 { 90 } else { 180 }) * 86_400_i64 + (i % 3) - 1;
            let path = root.join(format!("item-{i}.o"));
            fs::write(&path, vec![i as u8; (1 + (i % 6) as usize) * 8192]).unwrap();
            let modified = UNIX_EPOCH + Duration::from_secs((now - age) as u64);
            fs::File::open(&path).unwrap().set_modified(modified).unwrap();
            let bytes = fs::metadata(&path).unwrap().blocks() * 512;
            assert!(bytes > 0);
            let stale90 = if matches!(i % 6, 2..=5) { bytes } else { 0 };
            let stale180 = if i % 6 == 5 { bytes } else { 0 };
            let leaf = candidate(&path).node.into_inner().unwrap();
            assert_eq!(leaf.comp.stale_90d_bytes, stale90);
            assert_eq!(leaf.comp.stale_180d_bytes, stale180);
            expected[0] += bytes;
            expected[1] += stale90;
            expected[2] += stale180;
        }
        let folder = candidate(&root);
        collect_metadata(std::slice::from_ref(&folder), now);
        let node = folder.node.into_inner().unwrap();
        fs::remove_dir_all(root).unwrap();

        assert_eq!(node.file_count, 135);
        assert_eq!(
            [
                node.size_bytes,
                node.comp.stale_90d_bytes,
                node.comp.stale_180d_bytes
            ],
            expected
        );
        let x = features::extract_at(&node, now);
        assert_eq!(x[4], (expected[1] as f64 / expected[0] as f64) as f32);
        assert_eq!(x[5], (expected[2] as f64 / expected[0] as f64) as f32);
    }

    #[test]
    fn charge_only_inodes_with_all_links_inside_the_selected_root() {
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("byteward-links-{}", epoch.as_nanos()));
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(a.join("deep")).unwrap();
        fs::create_dir_all(&b).unwrap();
        let first = a.join("app.tmp");
        fs::write(&first, vec![42; 131_072]).unwrap();
        let bytes = fs::metadata(&first).unwrap().blocks() * 512;
        assert!(bytes > 0);
        fs::hard_link(&first, a.join("deep/other.bak")).unwrap();
        let measure = || {
            let candidates = [&a, &b].map(|path| {
                CandidateMeta::new(
                    path.to_owned(),
                    fs::symlink_metadata(path).unwrap(),
                    0,
                    0,
                    None,
                    Project::default(),
                    epoch.as_secs() as i64,
                )
                .unwrap()
            });
            collect_metadata(&candidates, epoch.as_secs() as i64);
            let [left, right] = candidates.map(|c| c.node.into_inner().unwrap());
            assert_ne!(left.comp.evidence & evidence::BACKUP, 0);
            assert!(left.comp.has_hardlinks);
            [left.size_bytes, right.size_bytes]
        };
        assert_eq!(measure(), [bytes, 0]);
        fs::hard_link(&first, b.join("third.tmp")).unwrap();
        assert_eq!(measure(), [0, 0]);
        fs::remove_file(b.join("third.tmp")).unwrap();
        assert_eq!(measure(), [bytes, 0]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_clean_journal_cannot_authorize_a_cached_recommendation() {
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "byteward-cache-{}-{}",
            std::process::id(),
            epoch.as_nanos()
        ));
        let output = root.join("target");
        let inner = output.join("release");
        let retained = root.join("retained");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir(&retained).unwrap();
        fs::write(retained.join("draft.pdf"), b"draft").unwrap();
        fs::write(root.join("Cargo.toml"), b"[package]").unwrap();
        fs::write(root.join("lib.rs"), b"fn demo() {}").unwrap();
        fs::write(inner.join("lib.o"), vec![7; 131072]).unwrap();
        let arena = scan_directory_parallel(&root, 2, &Arc::new(LiveScanState::default())).unwrap();
        let now = epoch.as_secs() as i64 + 8 * 86_400;
        let cache = CachedScan {
            arena: &arena,
            changes: HashSet::new(),
        };
        let make = |p: &Path| {
            CandidateMeta::new(
                p.to_owned(),
                fs::symlink_metadata(p).unwrap(),
                0,
                0,
                Some(&cache),
                Project::for_root(p),
                now,
            )
            .unwrap()
        };
        let metadata = fs::symlink_metadata(&output).unwrap();
        let cached = cache.lookup(&output, &metadata).unwrap();
        let x = features::extract_at(&cached, now);
        assert!(policy::assess(&cached, &x, now).multiplier() > 0.0);
        fs::write(inner.join("only-copy.bak"), []).unwrap();
        assert_eq!(metadata.mtime(), fs::symlink_metadata(&output).unwrap().mtime());
        let fresh = make(&output);
        assert!(fresh.needs_disk_walk);
        assert!(!make(&retained).needs_disk_walk);
        collect_metadata(std::slice::from_ref(&fresh), now);
        let node = fresh.node.into_inner().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_ne!(node.comp.evidence & evidence::BACKUP, 0);
        let x = features::extract_at(&node, now);
        assert_eq!(policy::assess(&node, &x, now).multiplier(), 0.0);
    }
}
