#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleMatchKind {
    /// Clean or list immediate children inside this directory (e.g. ~/Library/Caches/*)
    ChildrenOfDir,
    /// Match the exact directory as a single cleanable item (e.g. ~/.npm/_cacache)
    ExactDir,
    /// Match files inside a directory filtered by extension (e.g. ~/Downloads/*.dmg, *.pkg)
    ExtensionsInDir(&'static [&'static str]),
}

#[derive(Clone, Copy, Debug)]
pub struct CacheRuleDef {
    pub id: &'static str,
    pub category: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Path relative to $HOME (or absolute if starting with '/')
    pub relative_path: &'static str,
    pub safety_tier: &'static str, // "safe", "recreate_cost", "review"
    pub match_kind: RuleMatchKind,
    pub excluded_child_prefixes: &'static [&'static str],
}

pub const BUILTIN_CACHE_RULES: &[CacheRuleDef] = &[
    // 1. System & App Caches
    CacheRuleDef {
        id: "macos.user_app_caches",
        category: "系统与应用缓存",
        title: "用户应用程序缓存 (~/Library/Caches)",
        description: "各 macOS 应用运行时产生的本地缓存，清理后应用会在下次启动时按需重建",
        relative_path: "Library/Caches",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[
            "CloudKit",
            "com.apple.bird",
            "com.apple.icloud",
            "com.apple.HomeKit",
            "com.apple.ap.adprivacyd",
            "FamilyCircle",
            // Specialized rules below handle these separately so they aren't double-counted!
            "Homebrew",
            "org.swift.swiftpm",
            "pip",
            "uv",
            "Yarn",
            "pnpm",
            "CocoaPods",
            "go-build",
            "ms-playwright",
            "Google",
            "Mozilla",
            "com.apple.Safari",
            "company.thebrowser.Browser",
        ],
    },
    CacheRuleDef {
        id: "macos.user_logs",
        category: "系统与应用缓存",
        title: "应用程序运行日志 (~/Library/Logs)",
        description: "各类桌面软件与后台服务积累的历史调试日志文件",
        relative_path: "Library/Logs",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &["DiagnosticReports"],
    },
    CacheRuleDef {
        id: "macos.crash_reports",
        category: "系统与应用缓存",
        title: "崩溃诊断报告 (DiagnosticReports)",
        description: "历史应用崩溃转储 (.ips / .crash)，仅在排查旧崩溃时需要",
        relative_path: "Library/Logs/DiagnosticReports",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "macos.saved_app_state",
        category: "系统与应用缓存",
        title: "旧窗口保存状态 (Saved Application State)",
        description: "应用退出时的窗口滚动位置快照缓存",
        relative_path: "Library/Saved Application State",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "macos.trash",
        category: "系统与应用缓存",
        title: "废纸篓残留文件 (~/.Trash)",
        description: "已移入废纸篓但尚未清空的文件与目录",
        relative_path: ".Trash",
        safety_tier: "review",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "macos.download_installers",
        category: "系统与应用缓存",
        title: "下载目录磁盘映像与安装包 (~/Downloads/*.dmg, *.pkg)",
        description: "软件安装完毕后常被遗忘在下载文件夹中的大型 .dmg / .pkg / .xip 安装镜像",
        relative_path: "Downloads",
        safety_tier: "review",
        match_kind: RuleMatchKind::ExtensionsInDir(&["dmg", "pkg", "xip", "ipsw"]),
        excluded_child_prefixes: &[],
    },

    // 2. Browser Caches
    CacheRuleDef {
        id: "browser.safari_cache",
        category: "浏览器与网络缓存",
        title: "Safari 网页与媒体缓存",
        description: "Safari 浏览器静态资源缓存（不会删除书签、密码或登录 Cookie）",
        relative_path: "Library/Caches/com.apple.Safari",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "browser.chrome_cache",
        category: "浏览器与网络缓存",
        title: "Google Chrome 浏览器缓存",
        description: "Chrome 网页资源、Shader 与更新包缓存（不影响账号与书签）",
        relative_path: "Library/Caches/Google/Chrome",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "browser.arc_cache",
        category: "浏览器与网络缓存",
        title: "Arc 浏览器缓存",
        description: "Arc 浏览器的渲染与静态网络缓存",
        relative_path: "Library/Caches/company.thebrowser.Browser",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "browser.firefox_cache",
        category: "浏览器与网络缓存",
        title: "Firefox 浏览器缓存",
        description: "Mozilla Firefox 离线页面与静态媒体缓存",
        relative_path: "Library/Caches/Mozilla/Firefox",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },

    // 3. Xcode & Apple Development
    CacheRuleDef {
        id: "xcode.derived_data",
        category: "Xcode 与 Apple 开发",
        title: "Xcode DerivedData 编译索引缓存",
        description: "Xcode 构建项目的中间产物、索引与预编译头文件，清理后重新编译即可恢复",
        relative_path: "Library/Developer/Xcode/DerivedData",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &["ModuleCache.noindex"],
    },
    CacheRuleDef {
        id: "xcode.ios_device_support",
        category: "Xcode 与 Apple 开发",
        title: "iOS 真机调试符号缓存 (iOS DeviceSupport)",
        description: "连接不同版本 iPhone 真机调试时下载的大型符号表，旧系统版本通常可达数十 GB",
        relative_path: "Library/Developer/Xcode/iOS DeviceSupport",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "xcode.archives",
        category: "Xcode 与 Apple 开发",
        title: "Xcode 历史打包归档 (Archives)",
        description: "历史 App Store / AdHoc 归档包 (.xcarchive)，如无需符号化旧版本线上崩溃可清理",
        relative_path: "Library/Developer/Xcode/Archives",
        safety_tier: "review",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "xcode.coresimulator_caches",
        category: "Xcode 与 Apple 开发",
        title: "CoreSimulator 模拟器缓存",
        description: "iOS / watchOS / visionOS 模拟器的运行时临时缓存",
        relative_path: "Library/Developer/CoreSimulator/Caches",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "xcode.swiftpm_cache",
        category: "Xcode 与 Apple 开发",
        title: "Swift Package Manager 仓库缓存",
        description: "SwiftPM 远端依赖包克隆与构建缓存",
        relative_path: "Library/Caches/org.swift.swiftpm",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "xcode.cocoapods_cache",
        category: "Xcode 与 Apple 开发",
        title: "CocoaPods 依赖包缓存",
        description: "CocoaPods 已下载的 Pod 压缩包与规格缓存",
        relative_path: "Library/Caches/CocoaPods",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },

    // 4. Package Managers & Toolchains
    CacheRuleDef {
        id: "pkg.homebrew",
        category: "包管理器与开发工具链",
        title: "Homebrew 下载安装包缓存",
        description: "brew install / upgrade 已安装软件留下的历史 bottle 与源码包",
        relative_path: "Library/Caches/Homebrew",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.cargo_registry",
        category: "包管理器与开发工具链",
        title: "Rust Cargo Crate 下载缓存 (~/.cargo/registry/cache)",
        description: "Cargo 下载的 .crate 压缩包缓存，按需自动重新拉取",
        relative_path: ".cargo/registry/cache",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.npm_cacache",
        category: "包管理器与开发工具链",
        title: "Node.js npm 包缓存 (~/.npm/_cacache)",
        description: "npm 本地 HTTP 内容寻址 tarball 缓存",
        relative_path: ".npm/_cacache",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.pnpm_store",
        category: "包管理器与开发工具链",
        title: "pnpm 全局缓存与元数据 (~/Library/Caches/pnpm)",
        description: "pnpm 下载缓存与包索引元数据",
        relative_path: "Library/Caches/pnpm",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.yarn_cache",
        category: "包管理器与开发工具链",
        title: "Yarn 全局依赖缓存",
        description: "Yarn 离线 tarball 镜像缓存",
        relative_path: "Library/Caches/Yarn",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.bun_cache",
        category: "包管理器与开发工具链",
        title: "Bun JavaScript 包缓存 (~/.bun/install/cache)",
        description: "Bun 运行时下载的全局 npm 依赖副本",
        relative_path: ".bun/install/cache",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.pip_cache",
        category: "包管理器与开发工具链",
        title: "Python pip Wheel 缓存",
        description: "pip 安装 Python 库时保留的历史 .whl 与源码归档",
        relative_path: "Library/Caches/pip",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.uv_cache",
        category: "包管理器与开发工具链",
        title: "Python uv 包与虚拟环境缓存",
        description: "Astral uv 构建与 wheel 缓存目录",
        relative_path: ".cache/uv",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.uv_macos_cache",
        category: "包管理器与开发工具链",
        title: "Python uv macOS 缓存 (~/Library/Caches/uv)",
        description: "Astral uv 在 macOS Library/Caches 下的 wheel 缓存",
        relative_path: "Library/Caches/uv",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.go_build_cache",
        category: "包管理器与开发工具链",
        title: "Go 编译增量缓存 (go-build)",
        description: "Go 编译器生成的中间对象文件缓存",
        relative_path: "Library/Caches/go-build",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "pkg.gradle_caches",
        category: "包管理器与开发工具链",
        title: "Gradle 构建与依赖缓存 (~/.gradle/caches)",
        description: "Java / Kotlin / Android 项目构建与 Jar 缓存",
        relative_path: ".gradle/caches",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },

    // 5. IDE & AI / Container Caches
    CacheRuleDef {
        id: "ide.vscode_cached_data",
        category: "IDE 与 AI 模型缓存",
        title: "VS Code V8 编译与扩展安装包缓存",
        description: "Visual Studio Code 旧版本扩展 VSIX 与 JS 字节码缓存",
        relative_path: "Library/Application Support/Code/CachedExtensionVSIXs",
        safety_tier: "safe",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "ide.playwright_browsers",
        category: "IDE 与 AI 模型缓存",
        title: "Playwright 自动化测试浏览器镜像",
        description: "Playwright 下载的无头 Chromium / WebKit / Firefox 测试内核",
        relative_path: "Library/Caches/ms-playwright",
        safety_tier: "recreate_cost",
        match_kind: RuleMatchKind::ExactDir,
        excluded_child_prefixes: &[],
    },
    CacheRuleDef {
        id: "ai.huggingface_hub",
        category: "IDE 与 AI 模型缓存",
        title: "Hugging Face 本地模型与数据集缓存 (~/.cache/huggingface)",
        description: "本地推理或训练下载的大模型权重快照，体积通常较大，请确认不再使用后清理",
        relative_path: ".cache/huggingface/hub",
        safety_tier: "review",
        match_kind: RuleMatchKind::ChildrenOfDir,
        excluded_child_prefixes: &[],
    },
];

/// Resolve the same catalogue for a treemap item, a standalone folder and a
/// rule candidate. Do not treat a lookalike project path as a system cache.
pub fn location_tier(path: &std::path::Path) -> Option<&'static str> {
    let home = std::env::var_os("HOME")?;
    let relative = path.strip_prefix(&home).ok()?;
    let mut excluded = false;
    for rule in BUILTIN_CACHE_RULES {
        let Ok(tail) = relative.strip_prefix(rule.relative_path) else { continue };
        match rule.match_kind {
            RuleMatchKind::ExactDir => return Some(rule.safety_tier),
            RuleMatchKind::ChildrenOfDir => {
                let Some(child) = tail.iter().next().and_then(|part| part.to_str()) else {
                    return Some("review");
                };
                if rule.excludes(child) {
                    excluded = true;
                    continue;
                }
                return Some(rule.safety_tier);
            }
            RuleMatchKind::ExtensionsInDir(_) => return Some("review"),
        }
    }
    excluded.then_some("review")
}

/// Only a narrowly scoped package cache supplies a reason to expect archives.
/// A generic application cache can also contain exported work.
pub fn package_cache(path: &std::path::Path) -> bool {
    let Some(home) = std::env::var_os("HOME") else { return false };
    let Ok(relative) = path.strip_prefix(home) else { return false };
    BUILTIN_CACHE_RULES.iter().any(|r| r.id.starts_with("pkg.") && relative.starts_with(r.relative_path))
}

impl CacheRuleDef {
    pub fn excludes(&self, name: &str) -> bool {
        self.excluded_child_prefixes.iter().any(|prefix| {
            name.as_bytes().get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix.as_bytes()))
        })
    }
}
