use super::{collect_metadata, copy_check::CheckError, CandidateMeta, Project};
use crate::model::{is_hard_protected_path, TinyDecisionModel};
use crate::scanner::{arena::ProgressiveArena, evidence};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyStatus {
    Matched,
    Different,
    Blocked,
}

#[derive(Clone, Debug, Serialize)]
pub struct CleanupValidationReport {
    pub copy_status: Option<CopyStatus>,
    pub valid_paths: Vec<String>,
    pub blocked_paths: Vec<BlockedPathInfo>,
    pub estimated_freed_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BlockedPathInfo {
    pub path: String,
    pub reason: String,
}

/// Lightweight preflight for callers that only need a path check or estimate.
/// The UI also performs recheck_cleanup just before each move to the Trash.
pub fn validate_cleanup_paths(
    paths: &[String],
    existing_arena: Option<&ProgressiveArena>,
) -> CleanupValidationReport {
    let mut valid_paths = Vec::new();
    let mut blocked_paths = Vec::new();
    let mut estimated_bytes = 0u64;

    for raw in paths {
        let exact = raw.as_str();
        if exact.is_empty() {
            continue;
        }
        let p = Path::new(exact);
        if !p.is_absolute() {
            blocked_paths.push(BlockedPathInfo {
                path: exact.to_string(),
                reason: "仅允许绝对路径清理".to_string(),
            });
            continue;
        }

        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        if is_hard_protected_path(exact, &name) {
            blocked_paths.push(BlockedPathInfo {
                path: exact.to_string(),
                reason: "命中系统核心目录或用户凭证安全保护规则".to_string(),
            });
            continue;
        }

        match fs::symlink_metadata(p) {
            Ok(meta) => {
                if evidence::is_protected(&meta) || evidence::is_dataless(&meta) {
                    blocked_paths.push(BlockedPathInfo {
                        path: raw.clone(),
                        reason: "项目已锁定或尚未完整下载，请保留".into(),
                    });
                    continue;
                }
                if !(meta.is_file() || meta.is_dir()) || fs::canonicalize(p).as_deref().ok() != Some(p) {
                    blocked_paths.push(BlockedPathInfo {
                        path: raw.clone(),
                        reason: "路径包含链接或位置已变化，请重新扫描".into(),
                    });
                    continue;
                }
                // O(depth) zero-IO size lookup from ProgressiveArena if already scanned
                let sz = existing_arena
                    .and_then(|arena| arena.find_by_path(exact))
                    .and_then(|id| existing_arena.and_then(|a| a.get(id)))
                    .map(|node| node.size_bytes.load(Ordering::Relaxed))
                    .unwrap_or_else(|| {
                        if meta.is_file() && meta.blocks() > 0 {
                            meta.blocks().saturating_mul(512)
                        } else {
                            0
                        }
                    });
                estimated_bytes = estimated_bytes.saturating_add(sz);
                valid_paths.push(exact.to_string());
            }
            Err(_) => {
                blocked_paths.push(BlockedPathInfo {
                    path: exact.to_string(),
                    reason: "路径不存在或无访问权限".to_string(),
                });
            }
        }
    }

    CleanupValidationReport {
        copy_status: None,
        valid_paths,
        blocked_paths,
        estimated_freed_bytes: estimated_bytes,
    }
}

/// Frozen when the user selects an item. No path from an earlier scan or
/// cached verdict alone authorizes a move.
#[derive(Deserialize)]
pub struct CleanupCandidate {
    pub path: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub shared_bytes: u64,
    pub latest_mtime: i64,
    pub change_token: u64,
    pub recommended_action: String,
    #[serde(default)]
    pub recovery: crate::model::policy::Recovery,
    pub minimum_score: f32,
    pub reasons: Vec<String>,
    /// Supplied only by the explicit "compare copy" action. Never persisted.
    #[serde(default)]
    pub reference_path: Option<String>,
}

pub fn recheck_cleanup(request: &CleanupCandidate, model: &TinyDecisionModel) -> CleanupValidationReport {
    let mut report = validate_cleanup_paths(std::slice::from_ref(&request.path), None);
    report.copy_status = request.reference_path.as_ref().map(|_| CopyStatus::Blocked);
    if report.valid_paths.is_empty() {
        return report;
    }
    match verify_current_item(request, model) {
        Ok(bytes) => {
            report.copy_status = request.reference_path.as_ref().map(|_| CopyStatus::Matched);
            report.estimated_freed_bytes = bytes.min(request.size_bytes);
        }
        Err(error) => {
            let reason = match error {
                CheckError::Blocked(reason) => reason.into(),
                CheckError::Different(reason) => {
                    report.copy_status = Some(CopyStatus::Different);
                    reason
                }
            };
            report.valid_paths.clear();
            report.estimated_freed_bytes = 0;
            report.blocked_paths.push(BlockedPathInfo {
                path: request.path.clone(),
                reason,
            });
        }
    }
    report
}

fn verify_current_item(request: &CleanupCandidate, model: &TinyDecisionModel) -> Result<u64, CheckError> {
    let (can_compare, mut bytes) = inspect_current_item(request, model)?;
    if let Some(reference) = &request.reference_path {
        if !can_compare {
            return Err("当前项目不支持副本核对，请重新扫描".into());
        }
        super::copy_check::compare(Path::new(&request.path), Path::new(reference))?;
        // The lock, manifest or app state might have changed while reading.
        let (current, current_bytes) = inspect_current_item(request, model)?;
        bytes = bytes.min(current_bytes);
        if !current {
            return Err("项目状态已变化，请重新扫描".into());
        }
    }
    Ok(bytes)
}

fn inspect_current_item(
    request: &CleanupCandidate,
    model: &TinyDecisionModel,
) -> Result<(bool, u64), &'static str> {
    const CHANGED: &str = "目录内容、活跃状态或清理建议已变化，请重新扫描";
    let path = Path::new(&request.path);
    let meta = fs::symlink_metadata(path).map_err(|_| CHANGED)?;
    let identity = (meta.dev(), meta.ino());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CHANGED)?
        .as_secs() as i64;
    let candidate =
        CandidateMeta::new(path.to_owned(), meta, 0, 0, None, Project::for_root(path), now).ok_or(CHANGED)?;
    collect_metadata(std::slice::from_ref(&candidate), now);
    let node = candidate.node.into_inner().map_err(|_| CHANGED)?;
    let current = fs::symlink_metadata(path).map_err(|_| CHANGED)?;
    if identity != (current.dev(), current.ino())
        || fs::canonicalize(path).as_deref().ok() != Some(path)
        // A whole-volume scan and a single-tree recheck can attribute
        // shared blocks differently. The unadjusted entry total must match.
        || node.size_bytes.checked_add(node.shared_bytes).ok_or(CHANGED)?
            != request.size_bytes.checked_add(request.shared_bytes).ok_or(CHANGED)?
        || node.latest_mtime != request.latest_mtime
        || node.selection_token(now) != request.change_token
    {
        return Err(CHANGED);
    }
    let verdict = model.evaluate_node(&node);
    if verdict.recommended_action != request.recommended_action
        || verdict.recovery != request.recovery
        || verdict.safety_tier == "protected"
    {
        return Err(CHANGED);
    }
    // A build selected from a batch must still have the same recovery
    // evidence at confirmation. Apply the same check to manual reviews.
    let review = verdict.recommended_action == "review";
    if (review || verdict.recovery != crate::model::policy::Recovery::None)
        && verdict.reasons != request.reasons
    {
        return Err(CHANGED);
    }
    if !review && !verdict.recommended(request.minimum_score) {
        return Err(CHANGED);
    }
    Ok((node.is_dir && verdict.recovery.supports_copy(), node.size_bytes))
}
