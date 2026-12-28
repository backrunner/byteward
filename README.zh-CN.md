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

**ByteWard** 是一款采用 **Swift (AppKit / SwiftUI) + Rust + XNU/APFS 底层 C 加速层** 构建的原生 macOS 磁盘空间管理与系统监控应用，遵循 Apple Human Interface Guidelines (HIG) 设计规范。它集成了高速渐进式磁盘方格图透视、本地离线目录分类模型、30+ 项开发者与系统缓存规则清理，以及零堆分配跨语言桥接的菜单栏硬件遥测。

## 核心特性

### 1. APFS 原生并行磁盘扫描与 Squarified 方格图
- **XNU 内核批量属性扫描**：底层通过 `getattrlistbulk` 配合 `FSOPT_PACK_INVAL_ATTRS` 固定偏移解析与每线程 128 KB 复用内核缓冲区批量读取目录元数据，消除逐文件 `stat` 系统调用瓶颈。
- **真实物理占用与 APFS 语义感知**：基于物理分配块 (`st_blocks * 512`) 统计真实磁盘占用，原生识别 APFS 克隆共享块 (`ATTR_CMNEXT_CLONEID`)、系统可清除空间 (`EF_IS_PURGEABLE`)、Firmlink 挂载环路防护 (`SF_FIRMLINK`) 与 iCloud 未下载占位文件 (`SF_DATALESS`)，并通过 SIMD/CRC32C 哈希集合完成硬链接与克隆块去重。
- **增量快照**使用 `BWCACH10` 在本机保存元数据和判断依据。再次扫描时检查 FSEvents 日志，更新变化的目录并重新计算建议。旧快照格式不兼容或日志不足时会重新扫描。
- **渐进式交互方格图 (`Canvas`)**：采用焦点优先调度（当前浏览子树使用 `QOS_CLASS_USER_INITIATED`，后台扫描线程启用 `IOPOL_UTILITY` 礼貌磁盘 I/O 限流），基于 **Bruls–Huizing–van Wijk Squarified Treemap** 算法实时渲染，支持双击下钻、面包屑跳转、AI 清理评分 / 文件类型双视图着色，以及移入废纸篓后的零重扫原地修剪更新。

### 2. 本地离线分类和清理建议

- **ByteWard-TinyDM-v2** 由残差多层感知机（`96 → 24 → 4`）和 48 棵梯度提升树组成。40.1 KiB 的权重随 Rust 库内置，推理全部在本机运行。
- **目录分类**使用 32 维元数据和 64 维文件名哈希特征，估计目录中主要是缓存、可重建产物、归档还是有价值的数据。设置页显示合成样本的分类准确率和批量推理耗时。
- **清理建议**还会考虑目录位置、近期活动、工程类型和恢复成本。分数用于排序，无法证明用户有其他副本。详见[评估方法与已知限制](./docs/decision-model-v2.md)。

### 3. 智能缓存清理与原生废纸篓安全护栏
- **内置 30+ 项系统与研发缓存规则**：覆盖 `~/Library/Caches`、运行日志与崩溃转储、Safari / Chrome / Arc / Firefox 浏览器缓存、Xcode (`DerivedData` / `DeviceSupport` / `Archives`)、主流包管理器（Homebrew、Cargo、SwiftPM、npm、pnpm、Yarn、Bun、pip、uv、Go、Gradle、CocoaPods）、本地大模型缓存（Hugging Face），以及代码工作区内的陈旧构建产物（`target`、`node_modules`、`.venv`、`.next`）。
- **空间分析和智能清理共用一套规则**。有匹配的工程清单和源码、至少 7 天未观察到活动且通过检查的构建产物可批量勾选。智能清理会默认勾选工作区内符合条件且至少 2 MiB 的构建产物。「仅缓存」预设会排除这类项目。依赖与虚拟环境仍需逐项确认。系统锁定、命中凭证保护或扫描不完整的项目不可选。
- **识别需要保留的信息**。日志、补丁、未完成的下载、符号链接、带来源标记或访达标签的内容不参与批量勾选。含套接字或命名管道的目录不可选。锁文件和安装记录有助于判断能否重装，无法排除本地修改。
- **核对副本**。扫描前的等长改写可能无法通过元数据识别。移动确认框会显示未核对副本的构建产物数量。需要核对时，可在任一视图选一份独立副本，在本机逐字节比较普通文件。发现差异时会显示一处相对路径和原因。匹配后仍需手动勾选。核对失败时会阻止移动，清除核对结果会同时取消勾选。
- **移动前复查**。缓存不能单独授权批量勾选。应用启动时会撤下相关勾选。确认移动后，ByteWard 会重新检查目录、工程清单、锁文件及常规源码目录的变化，并再次核对已指定的副本。只有通过复查的项目才会交给 macOS 的 `FileManager.trashItem`。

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
│       ├── models/             # 内嵌 TinyDecisionModel 权重 (decision_model_v2.json)
│       └── src/
│           ├── ffi.rs          # #[repr(C)] 跨语言结构体与传感器位掩码定义
│           ├── macos_fastfs.c  # XNU getattrlistbulk、APFS 克隆/可清除块与 FSEvents C 加速层
│           ├── scanner/        # ProgressiveArena、SIMD 去重、FSEvents 增量快照与方格图布局
│           ├── model/          # 96 维特征提取与 Accelerate BLAS MLP + GBDT 推理引擎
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
    ├── decision_eval/          # 本地回放、对照样本和分类器比较
    └── train_decision_model.py # 零第三方依赖的本地决策模型训练脚本
```

## 环境要求

- **macOS 14.0 (Sonoma)** 及以上（支持 Apple Silicon 与 Intel `x86_64`）
- **Xcode Command Line Tools** / Swift **5.10+** (`xcode-select --install`)
- **Rust 工具链**（通过 [rustup](https://rustup.rs/) 安装 stable `cargo` / `rustc`）
- *（可选）* [XcodeGen](https://github.com/yonaskolb/XcodeGen)：用于从 `project.yml` 生成 `ByteWard.xcodeproj`
- *（可选）* **Python 3.10+**（仅使用标准库）：用于重新训练 `decision_model_v2.json`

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

运行 `bash scripts/test_decisions.sh` 可执行[清理验证](./docs/decision-validation.md)。脚本在临时主目录中验证快照、构建产物、安装记录、来源标记和副本核对。报告列出核对前误选的 4 个改写产物。回归会逐项比对三个入口的误选名单，并要求核对时能识别全部 23 处改写。可加 `--strict-twins` 要求核对前零误选，目前这 4 个样本会使该严格检查失败。结果写入 `dist/DecisionValidation/`。可加 `--models` 对比分类器，或加 `--installers` 用 npm、pnpm、uv 在本机离线重装。

### 重新训练本地决策模型

使用冻结数据重新训练和回放内置模型仅需 Python 标准库。本次评估使用 Python 3.12。更多分类器及本地项目的测试方式见[评估说明](./docs/decision-model-v2.md)。

```bash
python3 scripts/train_decision_model.py
cargo build --release --lib --example decision_audit
python3 scripts/decision_eval/regression.py
python3 scripts/decision_eval/compare.py --native-only --challenge
```

## 安全与隐私原则

1. **本机处理**。路径与硬件指标保留在本机。`~/Library/Caches/com.byteward.macos/snapshots/` 内的扫描快照可能包含名称、路径、大小和时间戳。自动分类只检查元数据，包括候选目录的扩展属性名。仅在你使用「核对副本」后才会读取两个目录内的普通文件内容，比较不涵盖权限、扩展属性或副本来源。
2. **仅移至废纸篓**。请在清空废纸篓之前核对内容。
3. **路径保护**。执行前会拦截系统目录、Git 元数据、已识别的凭证路径和符号链接。

## 开源许可

本项目基于 [Apache License, Version 2.0](./LICENSE) 开源发布。
