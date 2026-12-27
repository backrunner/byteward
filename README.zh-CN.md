# ByteWard

<p>
  <strong>基于 Swift + Rust 构建的原生 macOS 磁盘空间透视、智能缓存清理与超低开销硬件遥测工具</strong>
</p>

<p>
  <a href="https://www.apple.com/macos/"><img src="https://img.shields.io/badge/macOS-14.0%2B-000000?logo=apple&logoColor=white" alt="macOS 14.0+" /></a>
  <a href="https://www.swift.org/"><img src="https://img.shields.io/badge/Swift-5.10-F05138?logo=swift&logoColor=white" alt="Swift 5.10" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-2021-000000?logo=rust&logoColor=white" alt="Rust 2021" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" alt="License: Apache-2.0" /></a>
</p>

<p>
  <a href="./README.md">English</a> | 简体中文
</p>

---

**ByteWard** 是一款采用 **Swift (AppKit / SwiftUI) + Rust + XNU/APFS 底层 C 加速层** 构建的原生 macOS 磁盘空间管理与系统监控应用，遵循 Apple Human Interface Guidelines (HIG) 设计规范。它集成了高速渐进式磁盘方格图透视、微秒级本地离线 AI 清理决策模型、30+ 项开发者与系统缓存规则清理，以及零堆分配跨语言桥接的菜单栏硬件遥测。

## 核心特性

### 1. APFS 原生并行磁盘扫描与 Squarified 方格图
- **XNU 内核批量属性扫描**：底层通过 `getattrlistbulk` 配合 `FSOPT_PACK_INVAL_ATTRS` 固定偏移解析与每线程 128 KB 复用内核缓冲区批量读取目录元数据，消除逐文件 `stat` 系统调用瓶颈。
- **真实物理占用与 APFS 语义感知**：基于物理分配块 (`st_blocks * 512`) 统计真实磁盘占用，原生识别 APFS 克隆共享块 (`ATTR_CMNEXT_CLONEID`)、系统可清除空间 (`EF_IS_PURGEABLE`)、Firmlink 挂载环路防护 (`SF_FIRMLINK`) 与 iCloud 未下载占位文件 (`SF_DATALESS`)，并通过 SIMD/CRC32C 哈希集合完成硬链接与克隆块去重。
- **FSEvents 增量快照加速**：扫描完成后异步持久化零指针二进制快照 (`BWCACHE2`)；再次扫描时重放 macOS `FSEvents` 文件系统日志，仅对变更目录执行增量刷新。
- **渐进式交互方格图 (`Canvas`)**：采用焦点优先调度（当前浏览子树使用 `QOS_CLASS_USER_INITIATED`，后台扫描线程启用 `IOPOL_UTILITY` 礼貌磁盘 I/O 限流），基于 **Bruls–Huizing–van Wijk Squarified Treemap** 算法实时渲染，支持双击下钻、面包屑跳转、AI 清理评分 / 文件类型双视图着色，以及移入废纸篓后的零重扫原地修剪更新。

### 2. 本地离线微型决策模型 (`ByteWard-TinyDM-v1`)
- **混合推理架构**：融合 **Residual-MLP (`88 → 24 → 4`)**（直接调度 Apple `Accelerate.framework` `cblas_sgemm` / Apple Silicon AMX 矩阵协处理器）与 **48 棵梯度提升决策树 (GBDT)**。
- **88 维目录特征表达**：结合 24 维目录结构、时间陈旧度、工程清单上下文与扩展名信息熵特征，以及 64 维 FNV-1a 字符 3-gram 词法哈希特征。
- **极致轻量与可解释性**：模型权重仅 **~28 KB**（编译期内嵌于 Rust 静态库中，**纯离线运行、零显存占用、零网络请求**），单目录推理延迟 **~1.4 µs**（单核吞吐 **&gt;650,000 目录/秒**），自动生成可解释的中文判断依据。

### 3. 智能缓存清理与原生废纸篓安全护栏
- **内置 30+ 项系统与研发缓存规则**：覆盖 `~/Library/Caches`、运行日志与崩溃转储、Safari / Chrome / Arc / Firefox 浏览器缓存、Xcode (`DerivedData` / `DeviceSupport` / `Archives`)、主流包管理器（Homebrew、Cargo、SwiftPM、npm、pnpm、Yarn、Bun、pip、uv、Go、Gradle、CocoaPods）、本地大模型缓存（Hugging Face），以及代码工作区内的陈旧构建产物（`target`、`node_modules`、`.venv`、`.next`）。
- **活跃工程保护**：自动识别工程清单，默认不勾选 **7 天内有修改**的活跃项目构建目录，避免打断日常编译缓存。
- **零重复磁盘 I/O 复用**：当目标路径已在空间透视 `ProgressiveArena` 中完成扫描时，直接以 `O(depth)` 内存查找瞬时获取体积与修改时间。
- **确定性安全护栏 + 原生废纸篓**：所有待清理路径先经 Rust 安全层严格校验（强制拦截 `/System`、`/Library`、`.git` 仓库根、`.ssh`、`.gnupg`、`Keychains` 等系统与密钥目录），随后仅通过 macOS 原生 `FileManager.trashItem` 移至废纸篓，绝不执行永久删除，随时可在访达中「放回原处」。

### 4. 菜单栏常驻弹窗与 Eco 极低开销硬件遥测
- **全维度原生传感器**：实时监测主磁盘与外置卷容量、NVMe 读写吞吐、CPU（含 Mach `host_processor_info` Apple Silicon 大小核簇与单核负载）、GPU（`IOKit` `IOAccelerator` 利用率与统一显存分配）、统一内存与 Swap 压力、芯片温度与风扇转速（动态 `AppleSMC` FourCC 传感器探测）以及物理网卡上下行速率。
- **零堆分配 C-ABI 跨语言桥接**：高频遥测通过 `#[repr(C)]` 扁平结构体 (`BWTelemetrySnapshot`) 跨越 Swift ↔ Rust 边界，零堆内存分配。
- **Eco 零系统调用后台策略**：传感器采样由位掩码 (`BW_SENSOR_*`) 精确控制；当主窗口与菜单栏弹窗均关闭时，未固定在顶部菜单栏展示的传感器真正实现 **零系统调用开销**。

## 架构与目录结构

```text
byteward/
├── Cargo.toml                  # Rust Workspace 配置（启用 LTO 的 Release 编译配置）
├── Package.swift               # SwiftPM 包清单（链接 libbyteward_core.a 与系统框架）
├── project.yml                 # XcodeGen 工程描述文件（按需生成 ByteWard.xcodeproj）
├── crates/
│   └── byteward-core/          # Rust + C 核心静态库 (libbyteward_core.a)
│       ├── include/            # C-ABI 头文件 (byteward_core.h) 与 Clang modulemap
│       ├── models/             # 内嵌 TinyDecisionModel 权重 (decision_model_v1.json)
│       └── src/
│           ├── ffi.rs          # #[repr(C)] 跨语言结构体与传感器位掩码定义
│           ├── macos_fastfs.c  # XNU getattrlistbulk、APFS 克隆/可清除块与 FSEvents C 加速层
│           ├── scanner/        # ProgressiveArena、SIMD 去重、FSEvents 增量快照与方格图布局
│           ├── model/          # 88 维特征提取与 Accelerate BLAS MLP + GBDT 推理引擎
│           ├── rules/          # 30+ 缓存规则库、工程构建产物扫描与确定性路径保护
│           └── telemetry/      # Mach CPU/内存、IOKit GPU/磁盘、AppleSMC 温控风扇与网卡采样
├── macos/
│   ├── ByteWardApp/            # 原生 macOS 客户端（AppKit 生命周期 + SwiftUI 界面）
│   │   ├── Bridge/             # CByteWardCore FFI Swift 封装与数据模型
│   │   ├── Store/              # Observable AppStore 状态中枢与 Eco 遥测调度器
│   │   └── Views/              # 菜单栏弹窗、系统概览、Canvas 方格图、智能清理与原生设置窗口
│   └── ByteWardTests/          # Swift ↔ Rust FFI 集成测试与视图模型测试
└── scripts/
    ├── build_app.sh            # 一键构建 Release 核心库、生成 Retina 图标并打包签名 .app
    ├── generate_icon.swift     # 原生 Retina AppIcon 图标生成脚本
    └── train_decision_model.py # 零第三方依赖的本地决策模型训练脚本
```

## 环境要求

- **macOS 14.0 (Sonoma)** 及以上（支持 Apple Silicon 与 Intel `x86_64`）
- **Xcode Command Line Tools** / Swift **5.10+** (`xcode-select --install`)
- **Rust 工具链**（通过 [rustup](https://rustup.rs/) 安装 stable `cargo` / `rustc`）
- *（可选）* [XcodeGen](https://github.com/yonaskolb/XcodeGen)：用于从 `project.yml` 生成 `ByteWard.xcodeproj`
- *（可选）* **Python 3**（仅使用标准库）：用于重新训练 `decision_model_v1.json`

## 构建与运行

使用内置打包脚本一键编译 Rust 静态库（Release + Thin LTO）、Swift 原生可执行文件、生成 Retina `AppIcon.icns` 并完成本地 Ad-hoc 签名打包：

```bash
./scripts/build_app.sh
```

启动打包完成的应用：

```bash
# 正常启动（打开主窗口并常驻顶部菜单栏）
open dist/ByteWard.app

# 仅在菜单栏静默常驻启动
dist/ByteWard.app/Contents/MacOS/ByteWard --tray-only
```

### 开发与测试

```bash
# 1. 编译 Rust Release 核心静态库并运行 Rust 单元测试
cargo build --release
cargo test --release

# 2. 运行 Swift ↔ Rust FFI 桥接集成测试与视图层测试
swift test

# 3. （可选）使用 XcodeGen 生成 Xcode 工程
xcodegen generate
```

### 重新训练本地决策模型

`crates/byteward-core/models/decision_model_v1.json` 可通过纯 Python 标准库脚本复现生成：

```bash
python3 scripts/train_decision_model.py
cargo build --release
```

## 安全与隐私原则

1. **100% 本地离线运行**：不包含任何遥测上报、统计 SDK 或联网请求代码，所有文件路径与硬件指标均保留在本机内存。
2. **仅使用系统废纸篓清理**：绝不直接对用户文件调用 `unlink` 或 `rm -rf`，所有清理操作均通过 macOS `FileManager.trashItem` 移至废纸篓，随时可恢复。
3. **确定性系统与凭证硬保护**：即使手动选中敏感路径，Rust 校验层也会在执行前强制拦截系统核心目录、`.git` 仓库根、SSH/GPG 密钥及钥匙串目录。

## 开源许可

本项目基于 [Apache License, Version 2.0](./LICENSE) 开源发布。
