# ByteWard

<p>
  <strong>Native macOS Disk Space Analyzer, Smart Cache Cleaner &amp; Ultra-Low-Overhead Hardware Telemetry</strong>
</p>

<p>
  <a href="https://www.apple.com/macos/"><img src="https://img.shields.io/badge/macOS-14.0%2B-000000?logo=apple&logoColor=white" alt="macOS 14.0+" /></a>
  <a href="https://www.swift.org/"><img src="https://img.shields.io/badge/Swift-5.10-F05138?logo=swift&logoColor=white" alt="Swift 5.10" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-2021-000000?logo=rust&logoColor=white" alt="Rust 2021" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" alt="License: Apache-2.0" /></a>
</p>

<p>
  English | <a href="./README.zh-CN.md">简体中文</a>
</p>

---

**ByteWard** is a native macOS utility built with **Swift (AppKit / SwiftUI)**, **Rust**, and an **XNU/APFS fast filesystem C layer**, designed in accordance with Apple Human Interface Guidelines (HIG). It combines progressive disk space visualization, an embedded offline model for file classification, rule-based developer &amp; system cache reclamation, and zero-allocation menu bar hardware telemetry.

> **Note:** The application UI currently ships in Simplified Chinese (`zh_CN`).

## Highlights

### 1. APFS-Aware Parallel Disk Scanner &amp; Squarified Treemap
- **XNU Bulk Attribute Kernel Scanning**: Powered by `getattrlistbulk` with `FSOPT_PACK_INVAL_ATTRS` fixed-offset parsing and reusable 128 KB per-worker buffers, avoiding per-file `stat` syscall overhead.
- **True Physical Disk Accounting**: Measures allocated physical blocks (`st_blocks * 512`) while handling APFS clone block sharing (`ATTR_CMNEXT_CLONEID`), purgeable extents (`EF_IS_PURGEABLE`), firmlink cycle prevention (`SF_FIRMLINK`), iCloud dataless stubs (`SF_DATALESS`), and SIMD/CRC32C hard-link &amp; clone deduplication.
- **Incremental snapshots** store local metadata and evidence in `BWCACH10`. A new scan checks the FSEvents journal, refreshes changed directories and recalculates recommendations. An incompatible snapshot or insufficient journal coverage triggers a full scan.
- **Progressive Interactive Treemap**: Priority-scheduled workers (`QOS_CLASS_USER_INITIATED` for the focused subtree, `IOPOL_UTILITY` I/O throttling for background sweeps) stream live updates into a **Bruls–Huizing–van Wijk Squarified Treemap** with drill-down navigation, breadcrumb jumps, AI-score / file-type color modes, and zero-rescan in-place pruning after trashing items.

### 2. Offline classification and cleanup recommendations

- **ByteWard-TinyDM-v2** combines a residual MLP (`96 → 24 → 4`) with 48 gradient-boosted trees. Its 40.1 KiB of weights ship in the Rust library. All inference runs on the Mac.
- **File classification** uses 32 metadata features and 64 hashed filename features. It estimates whether a directory contains cache files, reproducible artifacts, archives or valuable data. Settings reports classification accuracy on synthetic samples and batch inference time.
- **Cleanup recommendations** require additional evidence about location, recent use, project type and recovery cost. A score ranks eligible items. It cannot establish whether the user has another copy. [Evaluation and limitations](./docs/decision-model-v2.md)

### 3. Smart Cache Cleaner &amp; Reversible Trash Workflow
- **30+ Built-in macOS &amp; Developer Rules**: Covers `~/Library/Caches`, application logs, crash reports, Safari / Chrome / Arc / Firefox caches, Xcode (`DerivedData`, `DeviceSupport`, `Archives`), package managers (Homebrew, Cargo, SwiftPM, npm, pnpm, Yarn, Bun, pip, uv, Go, Gradle, CocoaPods), AI model caches (Hugging Face), and stale project build artifacts (`target`, `node_modules`, `.venv`, `.next`).
- **The treemap and cleaner share one policy.** After seven days without observed activity, build outputs with a matching manifest and source files can enter bulk selection. Smart Cleaner selects eligible workspace builds of at least 2 MiB by default. The caches-only preset excludes them. Installed dependencies and virtual environments still require individual review. Locked files, protected credentials and incomplete scans prevent selection.
- **Recovery evidence** keeps logs, patches, partial downloads, symbolic links, download markers and Finder tags out of bulk selection. Folders with sockets or named pipes cannot be selected. Lock files and installer records can suggest how to reinstall a dependency. They cannot rule out local edits.
- **Compare a copy** in either view for supported folders. A local edit made before the scan can have the same metadata as a clean build. The confirmation shows how many builds have no copy check. To check one, choose an independent copy for a byte-by-byte comparison of ordinary files on this Mac. A mismatch shows one relative path and the type of difference. A match still requires manual selection. A failed comparison blocks the move. Clearing the result also removes the selection.
- **Before a move** ByteWard checks the selected tree, project manifest, lock files and conventional source folders again and repeats any requested copy comparison. Cached results alone cannot qualify a folder for bulk selection. Launching the associated application can cancel a selection. ByteWard calls `FileManager.trashItem` only for confirmed items that pass revalidation.

### 4. Menu Bar Popover &amp; Eco Hardware Telemetry
- **Full-Spectrum Native Sensors**: Tracks startup &amp; external volume capacity, NVMe read/write throughput, CPU (including Apple Silicon performance/efficiency core clusters via Mach `host_processor_info`), GPU (`IOKit` `IOAccelerator` utilization &amp; unified memory pools), Unified Memory &amp; Swap pressure, chip temperature &amp; fan RPM (dynamic `AppleSMC` FourCC key discovery), and physical network interface Rx/Tx rates.
- **Zero-Allocation C-ABI Bridge**: High-frequency telemetry crosses the Swift ↔ Rust boundary via flat `#[repr(C)]` value structs (`BWTelemetrySnapshot`) with zero heap allocations.
- **Eco Zero-Syscall Policy**: Sensor polling is bitmask-gated (`BW_SENSOR_*`). When both the main window and menu bar popover are closed, unpinned sensors execute **zero system calls**.

## Architecture &amp; Repository Layout

```text
byteward/
├── Cargo.toml                  # Rust workspace configuration (LTO release profile)
├── Package.swift               # SwiftPM manifest linking libbyteward_core.a
├── project.yml                 # XcodeGen specification for generating ByteWard.xcodeproj
├── crates/
│   └── byteward-core/          # Rust + C core static library (libbyteward_core.a)
│       ├── include/            # C-ABI header (byteward_core.h) & Clang modulemap
│       ├── models/             # Embedded TinyDecisionModel weights (decision_model_v2.json)
│       └── src/
│           ├── ffi.rs          # #[repr(C)] FFI structs & sensor bitmasks
│           ├── macos_fastfs.c  # XNU getattrlistbulk, APFS clone/purgeable & FSEvents C layer
│           ├── scanner/        # ProgressiveArena, SIMD dedup, FSEvents snapshot & treemap layout
│           ├── model/          # Feature extractor & Accelerate BLAS MLP + GBDT inference
│           ├── rules/          # 30+ cache rule catalog, workspace scanner & path guardrails
│           └── telemetry/      # Mach CPU/VM, IOKit GPU/NVMe, AppleSMC thermal/fan & net I/O
├── macos/
│   ├── ByteWardApp/            # Native macOS app (AppKit lifecycle + SwiftUI views)
│   │   ├── Bridge/             # Swift wrapper around CByteWardCore FFI
│   │   ├── Store/              # Observable AppStore & Eco telemetry scheduler
│   │   └── Views/              # Menu bar popover, overview, Canvas treemap, cleaner & settings
│   └── ByteWardTests/          # Swift ↔ Rust FFI integration & presentation tests
└── scripts/
    ├── build_app.sh            # End-to-end release builder, Retina .icns generator & bundler
    ├── generate_icon.swift     # Programmatic macOS Retina AppIcon generator
    ├── decision_eval/          # Local replay, controls and classifier comparisons
    └── train_decision_model.py # Reproducible trainer for decision_model_v2.json
```

## Requirements

- **macOS 14.0 (Sonoma)** or later (Apple Silicon &amp; Intel `x86_64` supported)
- **Xcode Command Line Tools** / Swift **5.10+** (`xcode-select --install`)
- **Rust Toolchain** (`cargo`, `rustc` stable via [rustup](https://rustup.rs/))
- *(Optional)* [XcodeGen](https://github.com/yonaskolb/XcodeGen) if you want to generate `ByteWard.xcodeproj`
- *(Optional)* **Python 3.10+** (standard library only) if you want to retrain `decision_model_v2.json`

## Build &amp; Run

Build the Rust static library (`release` + Thin LTO), compile the Swift macOS executable, generate Retina `AppIcon.icns`, and package an ad-hoc signed `dist/ByteWard.app` in one step:

```bash
./scripts/build_app.sh
```

Launch the packaged application:

```bash
# Open main window + menu bar item
open dist/ByteWard.app

# Or start quietly in the menu bar only
dist/ByteWard.app/Contents/MacOS/ByteWard --tray-only
```

### Development &amp; Testing

```bash
# 1. Build release Rust static library (linked by SwiftPM) and run Rust unit tests
cargo build --release
cargo test --release

# 2. Run Swift ↔ Rust FFI bridge and presentation tests
swift test

# 3. (Optional) Generate Xcode project from project.yml
xcodegen generate
```

Run `bash scripts/test_decisions.sh` for the [cleanup validation suite](./docs/decision-validation.md). It uses a disposable home to exercise snapshot replay, builds, installation evidence, provenance and copy comparisons. The report lists four edited builds selected before a copy check. The suite checks the exact cases at all three entry points and requires all 23 edited copies to be detected. Add `--strict-twins` to require zero selection errors before comparison. The four edits currently fail that stricter test. Reports go to `dist/DecisionValidation/`. Add `--models` to compare classifiers or `--installers` to test offline reinstalls with npm, pnpm and uv.

### Retraining the Offline Decision Model

The standard library suffices to train on the frozen examples and replay the native model. Python 3.12 was used for the published results. The [evaluation guide](./docs/decision-model-v2.md) covers optional classifiers and local projects.

```bash
python3 scripts/train_decision_model.py
cargo build --release --lib --example decision_audit
python3 scripts/decision_eval/regression.py
python3 scripts/decision_eval/compare.py --native-only --challenge
```

## Safety &amp; Privacy Principles

1. **On-device processing** keeps paths and hardware metrics on your Mac. Local scan snapshots under `~/Library/Caches/com.byteward.macos/snapshots/` can contain names, paths, sizes and timestamps. Automatic classification uses metadata, including extended attribute names in candidate folders. Only an explicit copy check reads ordinary file contents from both trees. It does not verify permissions, extended attributes or the origin of a copy.
2. **Trash-only cleanup** sends confirmed items to the macOS Trash. Review the results before emptying it.
3. **Path protection** blocks system locations, Git metadata, recognized credential paths and symbolic links during validation.

## License

Licensed under the [Apache License, Version 2.0](./LICENSE).
