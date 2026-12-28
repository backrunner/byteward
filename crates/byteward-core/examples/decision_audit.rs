//! Local, read-only replay. Stdin contains a JSON array of paths relative to
//! the supplied root. Results follow input order and omit file and path names.
//! --rules is for the disposable HOME created by the regression harness.
//! --verify-copies additionally reads file contents in paired test directories.
use byteward_core::{
    model::{features, policy, TinyDecisionModel},
    rules::{
        cleaner::{recheck_cleanup, CleanupCandidate, CopyStatus},
        scan_with_model, CacheRulesScanReport,
    },
    scanner::{scan_directory_parallel, treemap::build_treemap_response, LiveScanState},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

fn selections(report: CacheRulesScanReport) -> HashMap<String, (Value, u64)> {
    let mut output = HashMap::new();
    for group in report.groups {
        for entry in group.items {
            let row = json!({
                "tier": group.safety_tier,
                "bytes": entry.size_bytes, "shared_bytes": entry.shared_bytes,
                "recent": entry.is_recently_active,
                "recovery": entry.ai_verdict.recovery,
                "default": entry.default_selected,
                "bulk": entry.bulk_eligible,
                "action": entry.ai_verdict.recommended_action,
            });
            assert!(
                output
                    .insert(entry.path, (row, entry.ai_verdict.change_token))
                    .is_none(),
                "duplicate rule match"
            );
        }
    }
    output
}

#[derive(Deserialize)]
struct FrozenRow {
    x: Vec<f32>,
    factor: f32,
    alternatives: Vec<[f32; 4]>,
}

/// Score frozen rows through the production native implementation. Competitors
/// supply only probabilities and all use the exact same abstention rule.
fn score() -> Result<(), Box<dyn std::error::Error>> {
    let model = TinyDecisionModel::load_embedded();
    let rows: Vec<FrozenRow> = serde_json::from_reader(io::stdin().lock())?;
    let inputs = rows
        .iter()
        .map(|row| row.x.as_slice().try_into())
        .collect::<Result<Vec<[f32; features::INPUT_DIM]>, _>>()?;
    let mut probs = vec![[0.0; 4]; inputs.len()];
    model.infer_probabilities_batch(&inputs, &mut probs);
    let output = rows
        .into_iter()
        .zip(probs)
        .map(|(row, p)| {
            let scores: Vec<_> = std::iter::once(p)
                .chain(row.alternatives)
                .map(|pred| {
                    [
                        policy::recommendation_score(pred, row.factor),
                        policy::recommendation_score(pred, 1.0),
                    ]
                })
                .collect();
            json!({"native": p, "scores": scores})
        })
        .collect::<Vec<_>>();
    let report =
        json!({"rows": output, "threshold": policy::DEFAULT_THRESHOLD, "bench": model.benchmark(51200)});
    serde_json::to_writer(io::stdout().lock(), &report)?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let first = args.next().ok_or("missing scan root")?;
    if first == "--score" {
        return score();
    }
    let root = PathBuf::from(first).canonicalize()?;
    let rules = match args.next() {
        None => false,
        Some(arg) if arg == "--rules" && env::var_os("HOME").as_deref() == Some(root.as_os_str()) => true,
        _ => return Err("expected a disposable HOME and --rules".into()),
    };
    let copies = match args.next() {
        None => false,
        Some(arg) if rules && arg == "--verify-copies" && args.next().is_none() => true,
        _ => return Err("expected --rules --verify-copies".into()),
    };
    let paths: Vec<String> = serde_json::from_reader(io::stdin().lock())?;
    let state = Arc::new(LiveScanState::default());
    let arena = scan_directory_parallel(&root, 2, &state).ok_or("could not scan root")?;
    let model = TinyDecisionModel::load_embedded();
    let (direct, reused) = if rules {
        (
            selections(scan_with_model(&[], None, &model)),
            selections(scan_with_model(&[], Some(&arena), &model)),
        )
    } else {
        Default::default()
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let mut rows = Vec::with_capacity(paths.len());
    for (index, relative) in paths.iter().enumerate() {
        if Path::new(relative)
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(format!("expected relative path at row {index}").into());
        }
        let full = if relative == "." {
            root.clone()
        } else {
            root.join(relative)
        };
        let key = full.to_str().ok_or("invalid UTF-8")?;
        let live = arena
            .find_by_path(key)
            .and_then(|id| arena.get(id))
            .ok_or_else(|| format!("missing scan node at row {index}"))?;
        let node = arena.decision_node(live);
        let x = features::extract_at(&node, now);
        let probs = model.infer_probabilities(&x);
        let assessment = policy::assess(&node, &x, now);
        let verdict = model.verdict(&node, &x, probs, now);
        let tile = if rules {
            node.parent_id.and_then(|parent| {
                build_treemap_response(&arena, &model, parent, 1800., 1200., 220)?
                    .tiles
                    .into_iter()
                    .find(|t| t.path == key)
                    .map(|t| t.ai_verdict)
            })
        } else {
            None
        };
        let matched = |items: &HashMap<String, (Value, u64)>| {
            items.get(key).map(|(item, token)| {
                let mut result = item.clone();
                result["same_metadata"] = json!(*token == verdict.change_token);
                result
            })
        };
        let copy_status = if copies {
            let reference = root.join("TrustedCopy").join(relative);
            let request = CleanupCandidate {
                path: key.to_owned(),
                size_bytes: node.size_bytes,
                shared_bytes: node.shared_bytes,
                latest_mtime: node.latest_mtime,
                change_token: verdict.change_token,
                recommended_action: verdict.recommended_action.clone(),
                recovery: verdict.recovery,
                minimum_score: policy::DEFAULT_THRESHOLD,
                reasons: verdict.reasons.clone(),
                reference_path: Some(reference.to_str().ok_or("invalid copy path")?.into()),
            };
            let check = recheck_cleanup(&request, &model);
            assert_eq!(
                check.copy_status == Some(CopyStatus::Matched),
                check.valid_paths == [key] && check.blocked_paths.is_empty()
            );
            check.copy_status
        } else {
            None
        };
        rows.push(json!({
            "copy_status": copy_status,
            "features": x.as_slice(), "bytes": node.size_bytes, "shared_bytes": node.shared_bytes,
            "probs": probs, "factor": assessment.multiplier(),
            "hard_protected": verdict.hard_protected, "recovery": verdict.recovery,
            "action": verdict.recommended_action, "score": verdict.reclaim_score,
            "reason": verdict.reasons[0], "recommended": verdict.recommended(policy::DEFAULT_THRESHOLD),
            "bulk_selectable": verdict.bulk_selectable(policy::DEFAULT_THRESHOLD),
            "tile": tile.map(|v| json!({
                "action": v.recommended_action, "recovery": v.recovery,
                "recommended": v.recommended(policy::DEFAULT_THRESHOLD),
                "bulk": v.bulk_selectable(policy::DEFAULT_THRESHOLD),
            })),
            "direct": matched(&direct), "reused": matched(&reused),
        }));
    }
    serde_json::to_writer(io::stdout().lock(), &rows)?;
    Ok(())
}
