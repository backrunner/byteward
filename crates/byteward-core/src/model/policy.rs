//! The model estimates file kind. A separate, shared decision decides whether
//! there is enough evidence to recommend moving the entire item to the Trash.
use super::features::INPUT_DIM;
use super::{DecisionVerdict, CLASS_NAMES};
use crate::rules::catalog::{location_tier, package_cache};
use crate::scanner::{arena::DiskNode, evidence};
use std::path::Path;

pub const DEFAULT_THRESHOLD: f32 = 0.65;
pub const PROJECT_WINDOW: i64 = 7 * 86_400;
pub const CACHE_WINDOW: i64 = 30 * 60;
const LARGE_DOWNLOAD: u64 = 1 << 30;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Locked,
    Keep,
    Review,
    Cache,
    Rebuild,
}

/// Recovery evidence accompanies both optional copy checks and manual reviews.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recovery {
    #[default]
    None,
    Log,
    OpaqueCache,
    MissingSource,
    ProjectBuild,
    Dependency,
    InstalledDependency,
    InstalledWithLinks,
    LocalChange,
    PartialDownload,
    UnknownData,
    DownloadOrigin,
    ExtraData,
    Linked,
}

impl Recovery {
    pub fn supports_copy(self) -> bool {
        !matches!(
            self,
            Recovery::None | Recovery::ExtraData | Recovery::Linked | Recovery::InstalledWithLinks
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Assessment {
    pub action: Action,
    pub reason: &'static str,
    pub recent: bool,
    pub recovery: Recovery,
}

/// Safety gate shared with offline comparisons. An alternative classifier
/// cannot promote an item whose location/content policy has zero weight.
pub fn recommendation_score(probs: [f32; 4], multiplier: f32) -> f32 {
    let positive = probs[0] + probs[1];
    // Alternative predictors must provide a normalized distribution too.
    if !probs.iter().all(|p| (0.0..=1.0).contains(p))
        || (probs.iter().sum::<f32>() - 1.0).abs() > 1e-5
        || !(0.0..=1.0).contains(&multiplier)
        || positive < 0.70
        || probs[3] > 0.15
    {
        return 0.0;
    }
    positive.min(1.0) * multiplier
}

impl Assessment {
    fn new(action: Action, reason: &'static str) -> Self {
        Self {
            action,
            reason,
            recent: false,
            recovery: Recovery::None,
        }
    }

    fn with_recovery(mut self, recovery: Recovery) -> Self {
        self.recovery = recovery;
        self
    }

    pub(crate) fn recent(reason: &'static str) -> Self {
        Self {
            action: Action::Review,
            reason,
            recent: true,
            recovery: Recovery::None,
        }
    }

    pub fn multiplier(self) -> f32 {
        match self.action {
            Action::Cache => 1.0,
            Action::Rebuild => 0.88,
            _ => 0.0,
        }
    }

    pub fn verdict(self, probs: [f32; 4], change_token: u64) -> DecisionVerdict {
        let (best, &confidence) = probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        let mut action = self.action;
        let mut reasons = vec![self.reason.to_owned()];
        if self.recovery == Recovery::InstalledWithLinks {
            reasons.insert(
                0,
                "有安装记录，但含符号链接，未读取链接目标，请单独检查本地改动".into(),
            );
        }
        let score = recommendation_score(probs, self.multiplier());
        if matches!(action, Action::Cache | Action::Rebuild) && score == 0.0 {
            action = Action::Review;
            reasons.insert(0, "文件组成与典型缓存或构建产物不够吻合，请先检查内容".into());
        }
        let (label, recommended, tier) = match action {
            Action::Locked => ("系统受保护", "keep", "protected"),
            Action::Keep => ("建议保留", "keep", "protected"),
            Action::Review => ("请先确认", "review", "review"),
            Action::Cache => ("可清理的缓存", "safe_clean", "safe"),
            Action::Rebuild
                if matches!(
                    self.recovery,
                    Recovery::InstalledDependency | Recovery::InstalledWithLinks
                ) =>
            {
                ("有安装记录，需核对", "rebuildable_clean", "recreate_cost")
            }
            Action::Rebuild if self.recovery == Recovery::ProjectBuild => {
                ("有匹配源码，可重建", "rebuildable_clean", "recreate_cost")
            }
            Action::Rebuild => ("可重新生成", "rebuildable_clean", "recreate_cost"),
        };
        DecisionVerdict {
            reclaim_score: score,
            confidence,
            predicted_class: CLASS_NAMES[best].into(),
            badge_label: label.into(),
            recommended_action: recommended.into(),
            safety_tier: tier.into(),
            hard_protected: matches!(action, Action::Locked),
            reasons,
            class_probabilities: probs,
            change_token,
            recovery: self.recovery,
        }
    }
}

/// A database suffix can be part of the application identifier, and a Python
/// cache can mirror a module named venv. Only the cache root can qualify.
/// Contents such as a nested database still retain their independent veto.
fn compiled_app_cache(node: &DiskNode) -> bool {
    use crate::scanner::arena::EXT_BUCKET_BUILD;
    if node.file_count == 0
        || node.comp.bucket_counts[EXT_BUCKET_BUILD] as u64 != node.file_count
        || node.shared_bytes != 0
        || node.comp.has_hardlinks
        || node.name.split('.').count() < 3
        || !node.name.split('.').all(|label| {
            !label.is_empty()
                && label.as_bytes()[0].is_ascii_alphabetic()
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return false;
    }
    std::env::var_os("HOME").is_some_and(|home| {
        Path::new(&node.path).parent() == Some(Path::new(&home).join("Library/Caches").as_path())
    })
}

pub fn assess(node: &DiskNode, x: &[f32; INPUT_DIM], now: i64) -> Assessment {
    let ancestors = evidence::ancestor_signals(Path::new(&node.path));
    let mut flags = node.comp.evidence | (ancestors & (evidence::PRIVATE | evidence::PERSONAL));
    // A scan beginning at this folder has no parent callback for its name.
    let mut own = evidence::directory_signals(&node.name);
    if node.is_dir {
        if own & evidence::DATABASE != 0 && compiled_app_cache(node) {
            own &= !evidence::DATABASE;
        }
        flags |= own;
    } else {
        // A document package can also be stored as a single regular file.
        flags |= own & evidence::PERSONAL;
    }
    let result = assess_contents(node, x, now, flags);
    // A review is manually selectable. Never replace a stronger keep or
    // credential restriction with a warning about an enclosing folder.
    if result.multiplier() > 0.0 {
        if let Some(reason) = boundary_review(node, flags, ancestors, result.recovery) {
            return Assessment::new(Action::Review, reason);
        }
    }
    if node.comp.evidence & evidence::LINKED == 0 {
        return result;
    }
    // Installed packages commonly expose commands through links. Retain
    // the observed installer hint, never authorize a comparison or bulk move.
    if result.recovery == Recovery::InstalledDependency {
        return result.with_recovery(Recovery::InstalledWithLinks);
    }
    if result.multiplier() > 0.0 || result.recovery.supports_copy() {
        return Assessment::new(
            Action::Review,
            "包含符号链接，未跟随链接读取目标，请单独确认目录用途",
        )
        .with_recovery(Recovery::Linked);
    }
    result
}

fn boundary_review(node: &DiskNode, flags: u32, ancestors: u32, recovery: Recovery) -> Option<&'static str> {
    if (flags | ancestors) & evidence::TRASH != 0 {
        return Some("涉及废纸篓中的项目，请单独确认是否还需要恢复");
    }
    if (flags | ancestors) & evidence::APP_BUNDLE != 0 {
        return Some("涉及应用程序包，单独移动其中的文件可能导致应用无法运行");
    }
    if ancestors & evidence::BACKUP != 0 {
        return Some("位于备份目录内，请先确认其他位置有可用副本");
    }
    if ancestors & (evidence::DATABASE | evidence::MODEL | evidence::UNKNOWN_DATA) != 0 {
        return Some("上级目录可能存有数据库、模型或其他数据，请先核对用途");
    }
    if ancestors & (evidence::LOG | evidence::PARTIAL_DOWNLOAD | evidence::LOCAL_EDIT) != 0 {
        return Some("上级目录可能包含日志、未完成的下载或本地改动，请先核对");
    }
    // An installer hint remains manual. A rebuild candidate must not
    // select a dependency indirectly, or bypass an enclosing output.
    if recovery == Recovery::InstalledDependency {
        return None;
    }
    // A Python source project can itself be named venv. Only its own
    // bytecode cache can use this exception, never a deeper dependency.
    let project = node.comp.parent_project;
    if recovery == Recovery::ProjectBuild && project.is_environment() {
        return Some("上级目录含虚拟环境配置，请单独确认");
    }
    let python_module = ancestors & evidence::VENV_NAME != 0
        && recovery == Recovery::ProjectBuild
        && node.name == "__pycache__"
        && project.has_pyproject()
        && Path::new(&node.path).parent().is_some_and(|parent| {
            parent.file_name().is_some_and(|name| name == "venv")
                && evidence::ancestor_signals(parent) & evidence::VENV_NAME == 0
        });
    if ancestors & evidence::OUTPUT_TREE != 0 || (ancestors & evidence::VENV_NAME != 0 && !python_module) {
        return Some("位于工程产物或依赖目录内，请先核对所属工程");
    }
    if recovery == Recovery::ProjectBuild {
        // Directories such as target/debug/build are normal compiler output.
        // The scanner records nested installations separately from those names.
        return (node.comp.evidence & (evidence::DEPENDENCY_TREE | evidence::VENV_NAME) != 0)
            .then_some("构建目录内含依赖或虚拟环境，请单独确认");
    }
    // A mirrored CPython package can have the same name as an environment.
    // Only its enclosing, entirely compiled app cache may be eligible.
    let unverified_env =
        flags & evidence::VENV_NAME != 0 && (flags & evidence::PY_MODULE == 0 || !compiled_app_cache(node));
    if flags & (evidence::OUTPUT_TREE | evidence::DEPENDENCY_TREE) != 0 || unverified_env {
        return Some("涉及工程产物或依赖目录，请逐项检查能否恢复");
    }
    None
}

fn assess_contents(node: &DiskNode, x: &[f32; INPUT_DIM], now: i64, flags: u32) -> Assessment {
    use Action::*;
    let comp = &node.comp;
    let name = node.name.as_str();
    let path = Path::new(&node.path);
    if super::protected_with_evidence(&node.path, name, flags) {
        return Assessment::new(Locked, "系统保护目录或包含凭证，请保留");
    }
    if comp.has_git_repo || comp.has_project_manifest {
        return Assessment::new(Keep, "包含 Git 仓库或工程清单，请进入子目录检查构建产物");
    }
    if flags & evidence::INCOMPLETE != 0 || node.is_deleted || node.is_virtual_group {
        return Assessment::new(Keep, "扫描信息不完整，暂不建议清理");
    }
    if flags & evidence::SPECIAL_FILE != 0 {
        return Assessment::new(Keep, "含套接字、命名管道或其他特殊文件，可能仍有进程使用");
    }
    if flags & evidence::FILE_PROTECTED != 0 {
        return Assessment::new(Keep, "含系统锁定或仅允许追加的文件，请保留");
    }
    if flags & evidence::PERSONAL != 0 {
        return Assessment::new(Keep, "包含文稿、媒体资料或创作工程，请保留");
    }
    // A mixed directory may carry several independent reasons to abstain.
    // Check the content vetoes before any individually selectable warning.
    let artifact = node.is_dir && evidence::family(name) != 0;
    if flags & evidence::CODE != 0 && (!artifact || matches!(name, "target" | ".build" | "__pycache__")) {
        return Assessment::new(Keep, "含源代码文件，请先检查是否有自行编写的内容");
    }
    if x[10] + x[11] >= 0.30 {
        return Assessment::new(Keep, "包含文档、图像或影音资料，请保留");
    }
    if !artifact && x[9] >= 0.30 {
        return Assessment::new(Keep, "包含源代码与配置，请保留");
    }
    if flags & evidence::BACKUP != 0 {
        return Assessment::new(Review, "包含 .bak、.old 或 .backup 备份，可能是仅存的副本");
    }
    if flags & evidence::OBJECT != 0 {
        return Assessment::new(Review, ".obj 可能是三维模型，无法仅凭扩展名确认可重建");
    }
    if flags & evidence::DATABASE != 0 {
        return Assessment::new(Review, "包含数据库或数据集，请先确认其他位置有可用副本");
    }
    if flags & evidence::MODEL != 0 {
        return Assessment::new(Review, "包含模型权重，重新下载或训练可能代价较高");
    }
    if x[30] > 0.5 {
        return Assessment::new(Review, "可能存放交付文件，无法确认能从当前工程重新生成");
    }
    let dependencies = matches!(name, "node_modules" | ".venv" | "venv");
    if flags & evidence::ARCHIVE != 0 && !dependencies && !package_cache(path) {
        return Assessment::new(Review, "含压缩包或安装文件，无法确认能从其他地方恢复");
    }
    if flags & evidence::NESTED_MANIFEST != 0 && !dependencies {
        return Assessment::new(Review, "子目录中有工程清单，请单独检查");
    }
    // READMEs and icons are expected inside installed packages. Elsewhere a
    // single small document or image can be the only copy in a large cache.
    if flags & evidence::DOCUMENT_OR_IMAGE != 0 && !dependencies && !package_cache(path) {
        return Assessment::new(Review, "夹有文档或图片，请确认是否有需要保留的原件");
    }
    if node.latest_mtime <= 0 || node.file_count == 0 {
        return Assessment::new(Review, "缺少文件或修改时间信息，无法判断是否闲置");
    }

    let origin_review = || {
        if flags & evidence::EXTRA_DATA != 0 {
            Some(
                Assessment::new(
                    Review,
                    "含文稿标记、访达标签、评论或资源分支，普通文件副本不能确认这些信息已保留",
                )
                .with_recovery(Recovery::ExtraData),
            )
        } else if flags & evidence::DOWNLOAD_ORIGIN != 0 {
            Some(
                Assessment::new(Review, "带下载来源或隔离标记，请确认文件可再次获取或另有副本")
                    .with_recovery(Recovery::DownloadOrigin),
            )
        } else if flags & evidence::LOCAL_EDIT != 0 {
            Some(
                Assessment::new(Review, "含编辑器恢复文件、补丁或本地安装痕迹，请确认改动另有副本")
                    .with_recovery(Recovery::LocalChange),
            )
        } else if flags & evidence::PARTIAL_DOWNLOAD != 0 {
            Some(
                Assessment::new(Review, "含未完成的下载，可能仍需续传，请确认任务已结束")
                    .with_recovery(Recovery::PartialDownload),
            )
        } else if x[17] > 0.5 || flags & evidence::LOG != 0 {
            Some(
                Assessment::new(Review, "历史日志无法重新生成，请确认排障记录已留存或不再需要")
                    .with_recovery(Recovery::Log),
            )
        } else if artifact && flags & evidence::UNKNOWN_DATA != 0 {
            Some(
                Assessment::new(Review, "构建目录含用途不明的数据文件，请确认另有可用副本")
                    .with_recovery(Recovery::UnknownData),
            )
        } else {
            None
        }
    };
    let tier = location_tier(path);
    if tier == Some("review") || x[18] > 0.5 {
        return Assessment::new(Review, "下载、归档或高成本数据需要人工确认");
    }
    if artifact {
        if !comp.parent_project.matches(name) {
            return Assessment::new(Review, "未找到匹配的上级工程清单，无法确认能重新生成");
        }
        if path
            .parent()
            .is_some_and(|p| std::env::current_dir().is_ok_and(|cwd| cwd.starts_with(p)))
        {
            return Assessment::recent("当前工作目录所在的工程仍在使用");
        }
        if now.saturating_sub(node.latest_mtime.max(comp.parent_project.modified)) < PROJECT_WINDOW {
            return Assessment::recent("工程或构建目录在 7 天内有修改，建议暂时保留");
        }
        if comp.parent_project.unverified {
            return Assessment::new(Review, "无法完整确认工程活动，请先检查源码目录");
        }
        if let Some(review) = origin_review() {
            return review;
        }
        if !dependencies && !comp.parent_project.has_source(name) {
            return Assessment::new(Review, "未找到可用的匹配源码或工程清单，请先确认能重新构建")
                .with_recovery(Recovery::MissingSource);
        }
        if dependencies && !comp.parent_project.locked(name) {
            return Assessment::new(Review, "未发现配套的依赖锁文件，重装后版本可能变化")
                .with_recovery(Recovery::Dependency);
        }
        if matches!(name, "target" | ".build" | "__pycache__") && x[6] < 0.10 {
            return Assessment::new(Review, "未识别到足够的编译产物，请先确认目录用途");
        }
        if dependencies && node.size_bytes >= LARGE_DOWNLOAD {
            return Assessment::new(Review, "依赖占用至少 1 GiB，重新下载前请确认网络与版本");
        }
        if dependencies {
            return match comp.installation.inspect(name, comp.parent_project, flags) {
                Ok(manager) => Assessment::new(Rebuild, manager).with_recovery(Recovery::InstalledDependency),
                Err(reason) => Assessment::new(Review, reason).with_recovery(Recovery::Dependency),
            };
        }
        // Source evidence enables bulk selection but cannot exclude local edits.
        return Assessment::new(Rebuild, "已找到匹配源码。构建产物如有手动改动，可先核对副本")
            .with_recovery(Recovery::ProjectBuild);
    }

    // A name such as Cache or Logs on its own never proves disposability.
    let local_cache = path.components().any(|c| c.as_os_str() == ".cache");
    if tier.is_none() && (!local_cache || x[7] < 0.5 || x[19] > 0.5) {
        return if x[8] >= 0.5 {
            Assessment::new(Review, "包含压缩包或安装文件，请先确认是否需要")
        } else {
            Assessment::new(Keep, "缺少缓存位置或可重建的工程依据，建议保留")
        };
    }
    if now.saturating_sub(node.latest_mtime) < CACHE_WINDOW {
        return Assessment::recent("最近 30 分钟内有修改，可能仍在使用");
    }
    if let Some(review) = origin_review() {
        return review;
    }
    if (flags & evidence::OPAQUE != 0 || (x[6] + x[7] == 0.0 && tier == Some("safe"))) && !package_cache(path)
    {
        return Assessment::new(Review, "缓存中有来源不明的数据，无法确认应用能重新生成")
            .with_recovery(Recovery::OpaqueCache);
    }
    if tier == Some("recreate_cost")
        || local_cache
        || (node.size_bytes >= LARGE_DOWNLOAD && package_cache(path))
    {
        if node.size_bytes >= LARGE_DOWNLOAD {
            return Assessment::new(Review, "缓存至少 1 GiB，重新下载或构建可能耗时较长");
        }
        return Assessment::new(Rebuild, "位于工具缓存目录，清理后可能需要重新下载或构建");
    }
    Assessment::new(Cache, "位于已知缓存位置，最近 30 分钟内没有修改")
}
