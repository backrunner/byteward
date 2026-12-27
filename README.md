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

**ByteWard** is a native macOS utility built with **Swift (AppKit / SwiftUI)**, **Rust**, and an **XNU/APFS fast filesystem C layer**, designed in accordance with Apple Human Interface Guidelines (HIG). It combines progressive disk space visualization, an embedded microsecond-latency offline decision model for cleanup recommendations, rule-based developer &amp; system cache reclamation, and zero-allocation menu bar hardware telemetry.

> **Note:** The application UI currently ships in Simplified Chinese (`zh_CN`).

## Highlights

### 1. APFS-Aware Parallel Disk Scanner &amp; Squarified Treemap
- **XNU Bulk Attribute Kernel Scanning**: Powered by `getattrlistbulk` with `FSOPT_PACK_INVAL_ATTRS` fixed-offset parsing and reusable 128 KB per-worker buffers, avoiding per-file `stat` syscall overhead.
- **True Physical Disk Accounting**: Measures allocated physical blocks (`st_blocks * 512`) while handling APFS clone block sharing (`ATTR_CMNEXT_CLONEID`), purgeable extents (`EF_IS_PURGEABLE`), firmlink cycle prevention (`SF_FIRMLINK`), iCloud dataless stubs (`SF_DATALESS`), and SIMD/CRC32C hard-link &amp; clone deduplication.
- **FSEvents Incremental Snapshots**: Persists zero-pointer binary arena snapshots (`BWCACHE2`) and replays macOS `FSEvents` journals on subsequent scans to refresh only dirty directories.
- **Progressive Interactive Treemap**: Priority-scheduled workers (`QOS_CLASS_USER_INITIATED` for the focused subtree, `IOPOL_UTILITY` I/O throttling for background sweeps) stream live updates into a **Bruls–Huizing–van Wijk Squarified Treemap** with drill-down navigation, breadcrumb jumps, AI-score / file-type color modes, and zero-rescan in-place pruning after trashing items.

### 2. Embedded Offline Tiny Decision Model (`ByteWard-TinyDM-v1`)
- **Hybrid Architecture**: Combines a **Residual-MLP (`88 → 24 → 4`)** dispatched through Apple `Accelerate.framework` (`cblas_sgemm` / Apple Silicon AMX) with **48 Gradient-Boosted Decision Trees (GBDT)**.
- **88-Dimensional Feature Vector**: Pairs 24 structural, staleness, manifest-context, and extension-entropy features with a 64-dim FNV-1a character 3-gram lexical hash vector.
- **Tiny Footprint &amp; Microsecond Latency**: Model weights are ~28 KB compiled directly into the Rust static library — **100% offline, zero VRAM, zero network requests**, with **~1.4 µs** single-directory latency (&gt;650,000 directories/sec on a single core) and human-readable explanations.

### 3. Smart Cache Cleaner &amp; Reversible Trash Workflow
- **30+ Built-in macOS &amp; Developer Rules**: Covers `~/Library/Caches`, application logs, crash reports, Safari / Chrome / Arc / Firefox caches, Xcode (`DerivedData`, `DeviceSupport`, `Archives`), package managers (Homebrew, Cargo, SwiftPM, npm, pnpm, Yarn, Bun, pip, uv, Go, Gradle, CocoaPods), AI model caches (Hugging Face), and stale project build artifacts (`target`, `node_modules`, `.venv`, `.next`).
- **Active Workspace Awareness**: Automatically skips selecting project build artifacts modified within the last 7 days so active development builds stay warm.
- **Zero-Duplicate-I/O Arena Reuse**: Resolves candidate directory sizes in `O(depth)` directly from the in-memory `ProgressiveArena` whenever already scanned.
- **Deterministic Safety Guardrails &amp; Finder Trash**: Every candidate path is validated by deterministic Rust protection rules (blocking `/System`, `/Library`, `.git` repository roots, `.ssh`, `.gnupg`, `Keychains`, and user credentials) and moved strictly via macOS `FileManager.trashItem` — never permanent deletion, always restorable via Finder **Put Back**.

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
│       ├── models/             # Embedded TinyDecisionModel weights (decision_model_v1.json)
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
    └── train_decision_model.py # Reproducible trainer for decision_model_v1.json
```

## Requirements

- **macOS 14.0 (Sonoma)** or later (Apple Silicon &amp; Intel `x86_64` supported)
- **Xcode Command Line Tools** / Swift **5.10+** (`xcode-select --install`)
- **Rust Toolchain** (`cargo`, `rustc` stable via [rustup](https://rustup.rs/))
- *(Optional)* [XcodeGen](https://github.com/yonaskolb/XcodeGen) if you want to generate `ByteWard.xcodeproj`
- *(Optional)* **Python 3** (standard library only) if you want to retrain `decision_model_v1.json`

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

### Retraining the Offline Decision Model

The embedded weights in `crates/byteward-core/models/decision_model_v1.json` can be regenerated with zero external Python dependencies:

```bash
python3 scripts/train_decision_model.py
cargo build --release
```

## Safety &amp; Privacy Principles

1. **100% Local &amp; Offline**: ByteWard contains no telemetry uploaders, analytics SDKs, or network client code. File paths and system metrics never leave your Mac.
2. **Trash-Only Reclamation**: ByteWard never invokes `unlink` / `rm -rf` on user files. Every cleanup action uses macOS `FileManager.trashItem` so items can be restored from Trash.
3. **Hard-Coded System &amp; Credential Protection**: Even if a user manually selects a sensitive directory, the Rust validation layer deterministically blocks system hierarchies, `.git` metadata/roots, SSH/GPG keys, and Keychains before execution.

## License

Licensed under the [Apache License, Version 2.0](./LICENSE).
