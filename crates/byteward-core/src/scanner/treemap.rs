use crate::model::features::{extract_features_from_parts, INPUT_DIM, PATH_CTX_HARD_PROTECTED};
use crate::model::{CompactVerdict, DecisionVerdict, TinyDecisionModel};
use crate::scanner::arena::{dominant_category_from_parts, LiveNode, ProgressiveArena};
use serde::Serialize;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct TreemapRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BreadcrumbItem {
    pub node_id: u32,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TreemapTile {
    pub node_id: u32,
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_aggregated_other: bool,
    pub is_unscanned_space: bool,
    pub is_scanning_subtree: bool,
    pub size_bytes: u64,
    pub shared_clone_bytes: u64,
    pub purgeable_bytes: u64,
    pub share_of_parent: f32,
    pub file_count: u64,
    pub latest_mtime: i64,
    pub category: String,
    pub rect: TreemapRect,
    pub ai_verdict: DecisionVerdict,
}

#[derive(Clone, Debug, Serialize)]
pub struct TreemapQueryResponse {
    pub focus_node_id: u32,
    pub focus_name: String,
    pub focus_path: String,
    pub focus_size_bytes: u64,
    pub focus_shared_clone_bytes: u64,
    pub focus_file_count: u64,
    pub focus_dir_count: u64,
    pub reclaimable_recommended_bytes: u64,
    pub scan_duration_ms: u64,
    pub is_scanning: bool,
    pub is_from_cache: bool,
    pub volume_used_bytes: u64,
    pub volume_purgeable_bytes: u64,
    pub volume_vm_bytes: u64,
    pub permission_denied_dirs: u32,
    pub focus_ai_verdict: DecisionVerdict,
    pub breadcrumbs: Vec<BreadcrumbItem>,
    pub tiles: Vec<TreemapTile>,
}

enum TileKind<'a> {
    RealNode(&'a LiveNode, u64),
    AggregatedOther { count: usize, bytes: u64, files: u64 },
    UnscannedVolumeSpace { bytes: u64 },
}

pub fn build_treemap_response<'a>(
    arena: &'a ProgressiveArena,
    model: &TinyDecisionModel,
    requested_node_id: u32,
    viewport_w: f64,
    viewport_h: f64,
    max_tiles: usize,
) -> Option<TreemapQueryResponse> {
    let root_id = arena.root_id?;
    let focus_id = if requested_node_id == 0 || arena.get(requested_node_id).is_none() {
        root_id
    } else {
        requested_node_id
    };
    let focus = arena.get(focus_id)?;
    let is_scanning = arena.is_scanning.load(Ordering::Acquire);

    // Build breadcrumbs from root -> focus
    let mut crumbs = Vec::new();
    let mut cur_id = focus_id;
    let mut guard = 0u32;
    while cur_id != u32::MAX && guard < 256 {
        if let Some(n) = arena.get(cur_id) {
            crumbs.push(BreadcrumbItem {
                node_id: n.id,
                name: arena.node_name(n).to_string(),
                path: arena.reconstruct_path(n.id),
                size_bytes: n.size_bytes.load(Ordering::Relaxed),
            });
            cur_id = n.parent_id;
            guard += 1;
        } else {
            break;
        }
    }
    crumbs.reverse();

    // Gather non-deleted children with non-zero bytes (or actively scanning subdirs at shallow depth!)
    let raw_children = arena.children_of(focus_id);
    let mut child_pairs: Vec<(&LiveNode, u64)> = raw_children
        .into_iter()
        .filter_map(|n| {
            let sz = n.size_bytes.load(Ordering::Relaxed);
            if sz > 0 {
                Some((n, sz))
            } else {
                None
            }
        })
        .collect();

    // Stable deterministic ordering during live progressive updates: sort by descending bytes, tie-break by node_id
    child_pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));

    let focus_scanned_bytes = focus.size_bytes.load(Ordering::Relaxed);

    // Volume-anchored progressive sizing: when scanning a mounted volume root, anchor total area
    // against `statfs` used space so discovered directories occupy their true disk proportion from t=80ms!
    let mut unscanned_remaining = 0u64;
    if is_scanning && focus_id == root_id && arena.is_volume_root_scan && arena.volume_used_bytes > 0 {
        let effective_vol_files = arena.volume_used_bytes.saturating_sub(arena.volume_vm_bytes);
        if effective_vol_files > focus_scanned_bytes {
            let diff = effective_vol_files - focus_scanned_bytes;
            if diff >= (effective_vol_files / 100).max(64 * 1024 * 1024) {
                unscanned_remaining = diff;
            }
        }
    }

    let parent_total = focus_scanned_bytes
        .saturating_add(unscanned_remaining)
        .max(1);
    let max_tiles = max_tiles.clamp(8, 220);
    let min_visible_bytes = (parent_total as f64 * 0.0012) as u64;

    let mut items: Vec<TileKind<'_>> = Vec::with_capacity(max_tiles + 2);
    let mut other_bytes = 0u64;
    let mut other_files = 0u64;
    let mut other_count = 0usize;

    for (idx, &(child, sz)) in child_pairs.iter().enumerate() {
        if idx < max_tiles && (idx < 12 || sz >= min_visible_bytes) {
            items.push(TileKind::RealNode(child, sz));
        } else {
            other_bytes = other_bytes.saturating_add(sz);
            other_files = other_files.saturating_add(child.file_count.load(Ordering::Relaxed));
            other_count += 1;
        }
    }

    let own_small_b = focus.own_small_files_bytes.load(Ordering::Relaxed);
    let own_small_c = focus.own_small_files_count.load(Ordering::Relaxed);
    if own_small_b > 0 {
        other_bytes = other_bytes.saturating_add(own_small_b);
        other_files = other_files.saturating_add(own_small_c as u64);
        other_count += own_small_c as usize;
    }

    if other_bytes > 0 && other_count > 0 {
        items.push(TileKind::AggregatedOther {
            count: other_count,
            bytes: other_bytes,
            files: other_files,
        });
    }

    if unscanned_remaining > 0 {
        items.push(TileKind::UnscannedVolumeSpace {
            bytes: unscanned_remaining,
        });
    }

    let weights: Vec<f64> = items
        .iter()
        .map(|it| match it {
            TileKind::RealNode(_, sz) => *sz as f64,
            TileKind::AggregatedOther { bytes, .. } => *bytes as f64,
            TileKind::UnscannedVolumeSpace { bytes } => *bytes as f64,
        })
        .collect();

    let w = viewport_w.max(100.0);
    let h = viewport_h.max(100.0);
    let rects = squarify_layout(
        &weights,
        TreemapRect {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        },
    );

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Batch-evaluate any uncached LiveNodes via Apple Silicon Accelerate AMX (`cblas_sgemm`)!
    let mut eval_nodes: Vec<&LiveNode> = Vec::new();
    let mut eval_features: Vec<[f32; INPUT_DIM]> = Vec::new();

    let collect_if_uncached = |node: &'a LiveNode,
                               nodes_out: &mut Vec<&'a LiveNode>,
                               feats_out: &mut Vec<[f32; INPUT_DIM]>| {
        let pending = node.pending_work.load(Ordering::Relaxed);
        let cached = node.cached_verdict.load(Ordering::Relaxed);
        if pending == 0 && CompactVerdict::unpack(cached).is_some() {
            return;
        }
        let path_str = arena.reconstruct_path(node.id);
        let name_str = arena.node_name(node);
        if (node.path_ctx_flags & PATH_CTX_HARD_PROTECTED) != 0
            || crate::model::is_hard_protected_path(&path_str, name_str)
        {
            if pending == 0 {
                node.cached_verdict
                    .store(CompactVerdict::pack(0.0, 1.0, 3, true), Ordering::Relaxed);
            }
            return;
        }
        let comp = node.comp.snapshot();
        let x = extract_features_from_parts(
            name_str,
            node.size_bytes.load(Ordering::Relaxed),
            node.file_count.load(Ordering::Relaxed),
            node.latest_mtime.load(Ordering::Relaxed),
            now_unix,
            &comp.bucket_bytes,
            comp.stale_90d_bytes,
            comp.stale_180d_bytes,
            comp.max_single_file_bytes,
            comp.parent_has_manifest,
            comp.has_project_manifest,
            comp.has_git_repo,
            node.path_ctx_flags,
        );
        nodes_out.push(node);
        feats_out.push(x);
    };

    collect_if_uncached(focus, &mut eval_nodes, &mut eval_features);
    for it in &items {
        if let TileKind::RealNode(n, _) = it {
            collect_if_uncached(n, &mut eval_nodes, &mut eval_features);
        }
    }

    let mut batch_probs = vec![[0.0f32; 4]; eval_features.len()];
    if !eval_features.is_empty() {
        model.infer_probabilities_batch(&eval_features, &mut batch_probs);
    }

    // Helper to resolve verdict (from fresh batch or 4-byte atomic memoized CompactVerdict)
    let resolve_node_verdict = |node: &LiveNode| -> DecisionVerdict {
        let name_str = arena.node_name(node);
        let pending = node.pending_work.load(Ordering::Relaxed);
        if let Some((sc, cf, pidx, is_prot)) =
            CompactVerdict::unpack(node.cached_verdict.load(Ordering::Relaxed))
        {
            if is_prot {
                return DecisionVerdict::hard_protected();
            }
            if pending == 0 {
                let comp = node.comp.snapshot();
                let x = extract_features_from_parts(
                    name_str,
                    node.size_bytes.load(Ordering::Relaxed),
                    node.file_count.load(Ordering::Relaxed),
                    node.latest_mtime.load(Ordering::Relaxed),
                    now_unix,
                    &comp.bucket_bytes,
                    comp.stale_90d_bytes,
                    comp.stale_180d_bytes,
                    comp.max_single_file_bytes,
                    comp.parent_has_manifest,
                    comp.has_project_manifest,
                    comp.has_git_repo,
                    node.path_ctx_flags,
                );
                return model.verdict_from_cached(sc, cf, pidx, false, &x, name_str);
            }
        }

        if let Some(pos) = eval_nodes.iter().position(|n| n.id == node.id) {
            let verdict = model.verdict_from_features_and_probs(
                &eval_features[pos],
                batch_probs[pos],
                name_str,
            );
            if pending == 0 {
                let pred_idx = match verdict.predicted_class.as_str() {
                    "ephemeral_cache" => 0,
                    "reproducible_artifact" => 1,
                    "stale_archive" => 2,
                    _ => 3,
                };
                node.cached_verdict.store(
                    CompactVerdict::pack(verdict.reclaim_score, verdict.confidence, pred_idx, false),
                    Ordering::Relaxed,
                );
            }
            return verdict;
        }

        DecisionVerdict::hard_protected()
    };

    let focus_path = arena.reconstruct_path(focus.id);
    let mut tiles = Vec::with_capacity(items.len());
    let mut reclaimable_bytes = 0u64;

    for (item, rect) in items.into_iter().zip(rects.into_iter()) {
        match item {
            TileKind::RealNode(node, sz) => {
                let share =
                    ((sz as f64 / parent_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                let verdict = resolve_node_verdict(node);
                if verdict.reclaim_score >= 0.65 && verdict.safety_tier != "protected" {
                    reclaimable_bytes = reclaimable_bytes.saturating_add(sz);
                }
                let name_s = arena.node_name(node);
                let comp = node.comp.snapshot();
                tiles.push(TreemapTile {
                    node_id: node.id,
                    name: name_s.to_string(),
                    path: arena.reconstruct_path(node.id),
                    is_dir: node.is_dir(),
                    is_aggregated_other: false,
                    is_unscanned_space: false,
                    is_scanning_subtree: node.pending_work.load(Ordering::Relaxed) > 0,
                    size_bytes: sz,
                    shared_clone_bytes: node.shared_bytes.load(Ordering::Relaxed),
                    purgeable_bytes: node.purgeable_bytes.load(Ordering::Relaxed),
                    share_of_parent: share,
                    file_count: node.file_count.load(Ordering::Relaxed),
                    latest_mtime: node.latest_mtime.load(Ordering::Relaxed),
                    category: dominant_category_from_parts(
                        name_s,
                        node.path_ctx_flags,
                        &comp.bucket_bytes,
                    )
                    .to_string(),
                    rect,
                    ai_verdict: verdict,
                });
            }
            TileKind::AggregatedOther {
                count,
                bytes,
                files,
            } => {
                let share =
                    ((bytes as f64 / parent_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                tiles.push(TreemapTile {
                    node_id: u32::MAX,
                    name: format!("其他小文件与目录 ({} 项)", count),
                    path: focus_path.clone(),
                    is_dir: false,
                    is_aggregated_other: true,
                    is_unscanned_space: false,
                    is_scanning_subtree: false,
                    size_bytes: bytes,
                    shared_clone_bytes: 0,
                    purgeable_bytes: 0,
                    share_of_parent: share,
                    file_count: files,
                    latest_mtime: focus.latest_mtime.load(Ordering::Relaxed),
                    category: "other".to_string(),
                    rect,
                    ai_verdict: DecisionVerdict::neutral_grouped(),
                });
            }
            TileKind::UnscannedVolumeSpace { bytes } => {
                let share =
                    ((bytes as f64 / parent_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                tiles.push(TreemapTile {
                    node_id: u32::MAX - 1,
                    name: "正在扫描剩余空间…".to_string(),
                    path: focus_path.clone(),
                    is_dir: false,
                    is_aggregated_other: true,
                    is_unscanned_space: true,
                    is_scanning_subtree: true,
                    size_bytes: bytes,
                    shared_clone_bytes: 0,
                    purgeable_bytes: 0,
                    share_of_parent: share,
                    file_count: 0,
                    latest_mtime: 0,
                    category: "unscanned".to_string(),
                    rect,
                    ai_verdict: DecisionVerdict::unscanned_placeholder(),
                });
            }
        }
    }

    let focus_verdict = resolve_node_verdict(focus);

    Some(TreemapQueryResponse {
        focus_node_id: focus.id,
        focus_name: arena.node_name(focus).to_string(),
        focus_path,
        focus_size_bytes: focus_scanned_bytes,
        focus_shared_clone_bytes: focus.shared_bytes.load(Ordering::Relaxed),
        focus_file_count: focus.file_count.load(Ordering::Relaxed),
        focus_dir_count: focus.dir_count.load(Ordering::Relaxed),
        reclaimable_recommended_bytes: reclaimable_bytes,
        scan_duration_ms: arena.scan_duration_ms.load(Ordering::Relaxed),
        is_scanning,
        is_from_cache: arena.from_incremental_cache.load(Ordering::Relaxed),
        volume_used_bytes: arena.volume_used_bytes,
        volume_purgeable_bytes: arena.volume_purgeable_bytes,
        volume_vm_bytes: arena.volume_vm_bytes,
        permission_denied_dirs: arena.permission_denied_dirs.load(Ordering::Relaxed),
        focus_ai_verdict: focus_verdict,
        breadcrumbs: crumbs,
        tiles,
    })
}

/// Classic Bruls, Huizing & van Wijk Squarified Treemap layout algorithm.
pub fn squarify_layout(weights: &[f64], bounds: TreemapRect) -> Vec<TreemapRect> {
    if weights.is_empty() {
        return Vec::new();
    }
    let total_weight: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
    if total_weight <= 0.0 || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return vec![
            TreemapRect {
                x: bounds.x,
                y: bounds.y,
                width: 0.0,
                height: 0.0
            };
            weights.len()
        ];
    }

    let total_area = bounds.width * bounds.height;
    let areas: Vec<f64> = weights
        .iter()
        .map(|&w| (w.max(0.0) / total_weight) * total_area)
        .collect();

    let mut out = Vec::with_capacity(areas.len());
    let mut canvas = bounds;
    let mut row: Vec<f64> = Vec::new();
    let mut idx = 0usize;

    while idx < areas.len() {
        let next_area = areas[idx];
        if next_area <= 0.0 {
            out.push(TreemapRect {
                x: canvas.x,
                y: canvas.y,
                width: 0.0,
                height: 0.0,
            });
            idx += 1;
            continue;
        }

        let short_side = canvas.width.min(canvas.height).max(1e-6);
        if row.is_empty() {
            row.push(next_area);
            idx += 1;
        } else {
            let current_worst = worst_aspect_ratio(&row, short_side);
            row.push(next_area);
            let candidate_worst = worst_aspect_ratio(&row, short_side);
            if candidate_worst <= current_worst {
                idx += 1;
            } else {
                row.pop();
                canvas = layout_row(&row, canvas, &mut out);
                row.clear();
            }
        }
    }

    if !row.is_empty() {
        let _ = layout_row(&row, canvas, &mut out);
    }

    out
}

fn worst_aspect_ratio(row: &[f64], side_len: f64) -> f64 {
    let sum: f64 = row.iter().sum();
    if sum <= 0.0 || side_len <= 0.0 {
        return f64::INFINITY;
    }
    let s2 = sum * sum;
    let w2 = side_len * side_len;
    let mut worst = 0.0f64;
    for &area in row {
        if area <= 0.0 {
            continue;
        }
        let r1 = (w2 * area) / s2;
        let r2 = s2 / (w2 * area);
        worst = worst.max(r1.max(r2));
    }
    worst
}

fn layout_row(row: &[f64], canvas: TreemapRect, out: &mut Vec<TreemapRect>) -> TreemapRect {
    let row_area: f64 = row.iter().sum();
    if row_area <= 0.0 {
        for _ in row {
            out.push(TreemapRect {
                x: canvas.x,
                y: canvas.y,
                width: 0.0,
                height: 0.0,
            });
        }
        return canvas;
    }

    let horizontal_split = canvas.width >= canvas.height;
    if horizontal_split {
        let strip_w = if canvas.height > 0.0 {
            (row_area / canvas.height).min(canvas.width)
        } else {
            0.0
        };
        let mut cur_y = canvas.y;
        for (i, &area) in row.iter().enumerate() {
            let item_h = if i + 1 == row.len() {
                (canvas.y + canvas.height - cur_y).max(0.0)
            } else if strip_w > 0.0 {
                area / strip_w
            } else {
                0.0
            };
            out.push(TreemapRect {
                x: canvas.x,
                y: cur_y,
                width: strip_w,
                height: item_h,
            });
            cur_y += item_h;
        }
        TreemapRect {
            x: canvas.x + strip_w,
            y: canvas.y,
            width: (canvas.width - strip_w).max(0.0),
            height: canvas.height,
        }
    } else {
        let strip_h = if canvas.width > 0.0 {
            (row_area / canvas.width).min(canvas.height)
        } else {
            0.0
        };
        let mut cur_x = canvas.x;
        for (i, &area) in row.iter().enumerate() {
            let item_w = if i + 1 == row.len() {
                (canvas.x + canvas.width - cur_x).max(0.0)
            } else if strip_h > 0.0 {
                area / strip_h
            } else {
                0.0
            };
            out.push(TreemapRect {
                x: cur_x,
                y: canvas.y,
                width: item_w,
                height: strip_h,
            });
            cur_x += item_w;
        }
        TreemapRect {
            x: canvas.x,
            y: canvas.y + strip_h,
            width: canvas.width,
            height: (canvas.height - strip_h).max(0.0),
        }
    }
}
