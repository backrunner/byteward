use crate::model::is_hard_protected_path;
use crate::scanner::arena::ProgressiveArena;
use serde::Serialize;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering;

#[derive(Clone, Debug, Serialize)]
pub struct CleanupValidationReport {
    pub valid_paths: Vec<String>,
    pub blocked_paths: Vec<BlockedPathInfo>,
    pub estimated_freed_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BlockedPathInfo {
    pub path: String,
    pub reason: String,
}

/// Strictly validates candidate paths in `O(1)` syscalls before allowing Swift/AppKit to move them to Trash.
/// Reuses `ProgressiveArena` metrics when available instead of recursively re-scanning millions of files!
pub fn validate_cleanup_paths(
    paths: &[String],
    existing_arena: Option<&ProgressiveArena>,
) -> CleanupValidationReport {
    let mut valid_paths = Vec::new();
    let mut blocked_paths = Vec::new();
    let mut estimated_bytes = 0u64;

    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if !p.is_absolute() {
            blocked_paths.push(BlockedPathInfo {
                path: trimmed.to_string(),
                reason: "仅允许绝对路径清理".to_string(),
            });
            continue;
        }

        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        if is_hard_protected_path(trimmed, &name) {
            blocked_paths.push(BlockedPathInfo {
                path: trimmed.to_string(),
                reason: "命中系统核心目录或用户凭证安全保护规则".to_string(),
            });
            continue;
        }

        match fs::symlink_metadata(p) {
            Ok(meta) => {
                // O(depth) zero-IO size lookup from ProgressiveArena if already scanned
                let sz = existing_arena
                    .and_then(|arena| arena.find_by_path(trimmed))
                    .and_then(|id| existing_arena.and_then(|a| a.get(id)))
                    .map(|node| node.size_bytes.load(Ordering::Relaxed))
                    .unwrap_or_else(|| {
                        if meta.is_file() && meta.blocks() > 0 {
                            (meta.blocks() as u64).saturating_mul(512)
                        } else {
                            0
                        }
                    });
                estimated_bytes = estimated_bytes.saturating_add(sz);
                valid_paths.push(trimmed.to_string());
            }
            Err(_) => {
                blocked_paths.push(BlockedPathInfo {
                    path: trimmed.to_string(),
                    reason: "路径不存在或无访问权限".to_string(),
                });
            }
        }
    }

    CleanupValidationReport {
        valid_paths,
        blocked_paths,
        estimated_freed_bytes: estimated_bytes,
    }
}
