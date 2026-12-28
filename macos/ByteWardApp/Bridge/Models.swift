import Foundation
import CByteWardCore

// MARK: - Hardware Metadata & Volumes

struct VolumeInfo: Codable, Identifiable, Equatable, Sendable {
    var id: String { mount_point }
    let name: String
    let mount_point: String
    let fs_type: String
    let total_bytes: UInt64
    let used_bytes: UInt64
    let avail_bytes: UInt64
    let usage_percent: Float
    let is_internal: Bool
}

struct SystemHardwareInfo: Codable, Equatable, Sendable {
    let hostname: String
    let os_version: String
    let cpu_brand: String
    let cpu_total_cores: UInt32
    let cpu_cluster0_name: String
    let cpu_cluster0_cores: UInt32
    let cpu_cluster1_name: String
    let cpu_cluster1_cores: UInt32
    let gpu_model: String
    let memory_total_bytes: UInt64
    var volumes: [VolumeInfo]

    static let placeholder = SystemHardwareInfo(
        hostname: "Mac",
        os_version: "macOS",
        cpu_brand: "Apple Silicon",
        cpu_total_cores: 8,
        cpu_cluster0_name: "Performance",
        cpu_cluster0_cores: 4,
        cpu_cluster1_name: "Efficiency",
        cpu_cluster1_cores: 4,
        gpu_model: "Apple GPU",
        memory_total_bytes: 16 * 1024 * 1024 * 1024,
        volumes: []
    )
}

extension SystemHardwareInfo {
    /// Volumes worth showing. Skips small mounted installer images.
    var displayVolumes: [VolumeInfo] {
        let real = volumes.filter { $0.is_internal || $0.total_bytes >= 512 * 1024 * 1024 }
        return real.isEmpty ? volumes : real
    }
}

// MARK: - Real-time Telemetry

struct FanMetric: Identifiable, Equatable, Sendable {
    let id: Int
    let name: String
    let currentRPM: Int32
    let minRPM: Int32
    let maxRPM: Int32
    let loadPercent: Float
}

struct TelemetrySample: Equatable, Sendable {
    var timestampMs: UInt64 = 0
    var activeFlags: UInt32 = 0

    // Disk
    var diskTotalBytes: UInt64 = 0
    var diskUsedBytes: UInt64 = 0
    var diskAvailBytes: UInt64 = 0
    var diskUsagePercent: Float = 0
    var diskReadBytesPerSec: Double = 0
    var diskWriteBytesPerSec: Double = 0

    // CPU
    var cpuTotalPercent: Float = 0
    var cpuUserPercent: Float = 0
    var cpuSystemPercent: Float = 0
    var cpuPerfClusterPercent: Float = 0
    var cpuEffClusterPercent: Float = 0
    var cpuCoreCount: Int = 0
    var cpuCoreUsages: [Float] = []
    var loadAvg1m: Double = 0
    var loadAvg5m: Double = 0
    var loadAvg15m: Double = 0

    // Memory
    var memTotalBytes: UInt64 = 0
    var memUsedBytes: UInt64 = 0
    var memAppBytes: UInt64 = 0
    var memWiredBytes: UInt64 = 0
    var memCompressedBytes: UInt64 = 0
    var memCachedBytes: UInt64 = 0
    var swapTotalBytes: UInt64 = 0
    var swapUsedBytes: UInt64 = 0
    var memUsagePercent: Float = 0
    var memPressureLevel: UInt32 = 1

    // GPU
    var gpuAvailable: Bool = false
    var gpuDevicePercent: Float = 0
    var gpuRendererPercent: Float = 0
    var gpuTilerPercent: Float = 0
    var gpuInUseMemoryBytes: UInt64 = 0
    var gpuAllocMemoryBytes: UInt64 = 0

    // Thermal & Fan
    var thermalAvailable: Bool = false
    var cpuTempCelsius: Float = 0
    var gpuTempCelsius: Float = 0
    var socMaxTempCelsius: Float = 0
    var thermalPressureState: UInt32 = 0
    var fans: [FanMetric] = []

    // Network
    var netRxBytesPerSec: Double = 0
    var netTxBytesPerSec: Double = 0
    var netTotalRxBytes: UInt64 = 0
    var netTotalTxBytes: UInt64 = 0
    var netPrimaryInterface: String = "en0"

    init() {}

    init(cSnap: BWTelemetrySnapshot) {
        self.timestampMs = cSnap.timestamp_ms
        self.activeFlags = cSnap.active_flags

        self.diskTotalBytes = cSnap.disk_total_bytes
        self.diskUsedBytes = cSnap.disk_used_bytes
        self.diskAvailBytes = cSnap.disk_avail_bytes
        self.diskUsagePercent = cSnap.disk_usage_percent
        self.diskReadBytesPerSec = cSnap.disk_read_bytes_per_sec
        self.diskWriteBytesPerSec = cSnap.disk_write_bytes_per_sec

        self.cpuTotalPercent = cSnap.cpu_total_percent
        self.cpuUserPercent = cSnap.cpu_user_percent
        self.cpuSystemPercent = cSnap.cpu_system_percent
        self.cpuPerfClusterPercent = cSnap.cpu_performance_cluster_percent
        self.cpuEffClusterPercent = cSnap.cpu_efficiency_cluster_percent
        let coreCnt = min(Int(cSnap.cpu_core_count), 32)
        self.cpuCoreCount = coreCnt
        if coreCnt > 0 {
            var cores: [Float] = []
            cores.reserveCapacity(coreCnt)
            withUnsafeBytes(of: cSnap.cpu_core_usages) { rawBuf in
                let floatBuf = rawBuf.bindMemory(to: Float.self)
                for i in 0..<coreCnt {
                    cores.append(floatBuf[i])
                }
            }
            self.cpuCoreUsages = cores
        }
        self.loadAvg1m = cSnap.load_avg_1m
        self.loadAvg5m = cSnap.load_avg_5m
        self.loadAvg15m = cSnap.load_avg_15m

        self.memTotalBytes = cSnap.mem_total_bytes
        self.memUsedBytes = cSnap.mem_used_bytes
        self.memAppBytes = cSnap.mem_app_bytes
        self.memWiredBytes = cSnap.mem_wired_bytes
        self.memCompressedBytes = cSnap.mem_compressed_bytes
        self.memCachedBytes = cSnap.mem_cached_bytes
        self.swapTotalBytes = cSnap.swap_total_bytes
        self.swapUsedBytes = cSnap.swap_used_bytes
        self.memUsagePercent = cSnap.mem_usage_percent
        self.memPressureLevel = cSnap.mem_pressure_level

        self.gpuAvailable = cSnap.gpu_available
        self.gpuDevicePercent = cSnap.gpu_device_percent
        self.gpuRendererPercent = cSnap.gpu_renderer_percent
        self.gpuTilerPercent = cSnap.gpu_tiler_percent
        self.gpuInUseMemoryBytes = cSnap.gpu_in_use_memory_bytes
        self.gpuAllocMemoryBytes = cSnap.gpu_alloc_memory_bytes

        self.thermalAvailable = cSnap.thermal_available
        self.cpuTempCelsius = cSnap.cpu_temp_celsius
        self.gpuTempCelsius = cSnap.gpu_temp_celsius
        self.socMaxTempCelsius = cSnap.soc_max_temp_celsius
        self.thermalPressureState = cSnap.thermal_pressure_state

        let fanCnt = min(Int(cSnap.fan_count), 4)
        if fanCnt > 0 {
            var parsedFans: [FanMetric] = []
            parsedFans.reserveCapacity(fanCnt)
            let tupleFans = [cSnap.fans.0, cSnap.fans.1, cSnap.fans.2, cSnap.fans.3]
            for i in 0..<fanCnt {
                let rawFan = tupleFans[i]
                let fname = decodeCCharTuple(rawFan.name)
                parsedFans.append(
                    FanMetric(
                        id: i,
                        name: fname.isEmpty ? "Fan \(i + 1)" : fname,
                        currentRPM: rawFan.current_rpm,
                        minRPM: rawFan.min_rpm,
                        maxRPM: rawFan.max_rpm,
                        loadPercent: rawFan.load_percent
                    )
                )
            }
            self.fans = parsedFans
        }

        self.netRxBytesPerSec = cSnap.net_rx_bytes_per_sec
        self.netTxBytesPerSec = cSnap.net_tx_bytes_per_sec
        self.netTotalRxBytes = cSnap.net_total_rx_bytes
        self.netTotalTxBytes = cSnap.net_total_tx_bytes
        let iface = decodeCCharTuple(cSnap.net_primary_interface)
        self.netPrimaryInterface = iface.isEmpty ? "en0" : iface
    }
}

private func decodeCCharTuple<T>(_ tuple: T) -> String {
    withUnsafeBytes(of: tuple) { raw in
        let prefix = raw.prefix { $0 != 0 }
        return String(decoding: prefix, as: UTF8.self)
    }
}

// MARK: - Progressive Disk Scanner, Treemap & Local AI Decision Model

struct ScanProgressState: Equatable, Sendable {
    var isScanning: Bool = false
    var isCompleted: Bool = false
    var wasCancelled: Bool = false
    var scannedFiles: UInt64 = 0
    var scannedDirs: UInt64 = 0
    var scannedBytes: UInt64 = 0
    var elapsedMs: UInt64 = 0
    var rootNodeId: UInt32 = 0
    var currentPath: String = ""

    init() {}

    init(cProg: BWScanProgress) {
        self.isScanning = cProg.is_scanning
        self.isCompleted = cProg.is_completed
        self.wasCancelled = cProg.was_cancelled
        self.scannedFiles = cProg.scanned_files
        self.scannedDirs = cProg.scanned_dirs
        self.scannedBytes = cProg.scanned_bytes
        self.elapsedMs = cProg.elapsed_ms
        self.rootNodeId = cProg.root_node_id
        self.currentPath = decodeCCharTuple(cProg.current_path)
    }
}

struct DecisionVerdict: Codable, Equatable, Sendable {
    let reclaim_score: Float
    let confidence: Float
    let predicted_class: String
    let badge_label: String
    let recommended_action: String
    let safety_tier: String
    let hard_protected: Bool
    let reasons: [String]
    let class_probabilities: [Float]
    var change_token: UInt64 = 0
    var recovery: String = "none"

    /// An installer receipt does not establish a source-backed build.
    var supportsBulkSelection: Bool {
        isRecommendedForClean && (recovery == "none"
            || (recovery == "project_build" && recommended_action == "rebuildable_clean"))
    }

    var canCompareCopy: Bool {
        guard allowsManualSelection else { return false }
        return ["log", "opaque_cache", "missing_source", "project_build", "dependency", "installed_dependency",
                "local_change", "partial_download", "unknown_data", "download_origin"].contains(recovery)
    }

    var allowsManualSelection: Bool {
        !hard_protected && (isRecommendedForClean || (recommended_action == "review" && safety_tier == "review"))
    }

    var isRecommendedForClean: Bool {
        !hard_protected && ((recommended_action == "safe_clean" && safety_tier == "safe")
            || (recommended_action == "rebuildable_clean" && safety_tier == "recreate_cost"))
    }
}

struct TreemapRect: Codable, Equatable, Sendable {
    let x: Double
    let y: Double
    let width: Double
    let height: Double
}

struct BreadcrumbItem: Codable, Identifiable, Equatable, Sendable {
    var id: UInt32 { node_id }
    let node_id: UInt32
    let name: String
    let path: String
    let size_bytes: UInt64
}

struct TreemapTile: Codable, Identifiable, Equatable, Sendable {
    var id: String { "\(node_id)-\(path)" }
    let node_id: UInt32
    let name: String
    let path: String
    let is_dir: Bool
    let is_aggregated_other: Bool
    let is_unscanned_space: Bool
    let is_scanning_subtree: Bool
    let size_bytes: UInt64
    let shared_clone_bytes: UInt64
    let purgeable_bytes: UInt64
    let share_of_parent: Float
    let file_count: UInt64
    let latest_mtime: Int64
    let category: String
    let rect: TreemapRect
    var ai_verdict: DecisionVerdict
}

struct TreemapQueryResponse: Codable, Equatable, Sendable {
    let focus_node_id: UInt32
    let focus_name: String
    let focus_path: String
    let focus_size_bytes: UInt64
    let focus_shared_clone_bytes: UInt64
    let focus_file_count: UInt64
    let focus_dir_count: UInt64
    var reclaimable_recommended_bytes: UInt64
    let scan_duration_ms: UInt64
    let is_scanning: Bool
    let is_from_cache: Bool
    let volume_used_bytes: UInt64
    let volume_purgeable_bytes: UInt64
    let volume_vm_bytes: UInt64
    let permission_denied_dirs: UInt32
    var focus_ai_verdict: DecisionVerdict
    let breadcrumbs: [BreadcrumbItem]
    var tiles: [TreemapTile]
}

// MARK: - Built-in Cache Rules & Cleanup

struct MatchedCacheEntry: Codable, Identifiable, Equatable, Sendable {
    var id: String { path }
    let name: String
    let path: String
    let size_bytes: UInt64
    let latest_mtime: Int64
    var is_recently_active: Bool
    var default_selected: Bool
    var bulk_eligible: Bool
    var ai_verdict: DecisionVerdict
    var is_directory: Bool = false
    var shared_bytes: UInt64 = 0
}

struct CacheRuleMatchGroup: Codable, Identifiable, Equatable, Sendable {
    var id: String { rule_id }
    let rule_id: String
    let category: String
    let title: String
    let description: String
    let safety_tier: String
    let total_bytes: UInt64
    let item_count: Int
    let items: [MatchedCacheEntry]
}

struct CacheRulesScanReport: Codable, Equatable, Sendable {
    let scan_duration_ms: UInt64
    let total_reclaimable_bytes: UInt64
    let safe_reclaimable_bytes: UInt64
    let total_matched_items: Int
    let groups: [CacheRuleMatchGroup]
}

struct BlockedPathInfo: Codable, Identifiable, Equatable, Sendable {
    var id: String { path }
    let path: String
    let reason: String
}

struct CleanupValidationReport: Codable, Equatable, Sendable {
    let valid_paths: [String]
    let blocked_paths: [BlockedPathInfo]
    let estimated_freed_bytes: UInt64
    var copy_status: String? = nil
}

struct ModelBenchmarkReport: Codable, Equatable, Sendable {
    let model_id: String
    let architecture: String
    let validation_accuracy: Float
    let parameter_footprint_bytes: Int
    let iterations: UInt32
    let total_elapsed_us: UInt64
    let avg_latency_us: Double
    let throughput_dirs_per_sec: Double
}

// MARK: - Fast Human-Readable Formatters

enum ByteFormatter {
    /// File and disk sizes. Decimal units, so numbers match Finder.
    static func string(from bytes: UInt64) -> String {
        scaled(Double(bytes), base: 1000)
    }

    /// RAM sizes. Binary units, so a 64 GB Mac reads as 64 GB.
    static func memory(from bytes: UInt64) -> String {
        scaled(Double(bytes), base: 1024)
    }

    /// Installed RAM, always a whole number of GB.
    static func memoryCapacity(from bytes: UInt64) -> String {
        String(format: "%.0f GB", Double(bytes) / 1_073_741_824)
    }

    static func rateString(bytesPerSec: Double) -> String {
        scaled(max(0, bytesPerSec), base: 1000) + "/s"
    }

    static func compactString(from bytes: UInt64) -> String {
        let b = Double(bytes)
        if b < 1e9 { return String(format: "%.0fM", b / 1e6) }
        if b < 1e12 { return String(format: "%.0fG", b / 1e9) }
        return String(format: "%.1fT", b / 1e12)
    }

    static func compactRateString(bytesPerSec: Double) -> String {
        bytesPerSec < 1e6
            ? String(format: "%.0fK/s", max(0, bytesPerSec) / 1e3)
            : String(format: "%.1fM/s", bytesPerSec / 1e6)
    }

    private static func scaled(_ value: Double, base: Double) -> String {
        let kb = value / base, mb = kb / base, gb = mb / base, tb = gb / base
        if tb >= 1 { return String(format: "%.2f TB", tb) }
        if gb >= 1 { return String(format: gb >= 100 ? "%.0f GB" : "%.1f GB", gb) }
        if mb >= 1 { return String(format: mb >= 10 ? "%.0f MB" : "%.1f MB", mb) }
        return String(format: "%.0f KB", kb)
    }

    static func relativeDays(unixTimestamp: Int64) -> String {
        guard unixTimestamp > 0 else { return "时间未知" }
        let diff = max(0, Int64(Date().timeIntervalSince1970) - unixTimestamp)
        let days = diff / 86_400
        if days == 0 {
            let hours = diff / 3600
            return hours == 0 ? "刚刚" : "\(hours) 小时前"
        }
        if days < 30 { return "\(days) 天前" }
        if days < 365 { return "\(days / 30) 个月前" }
        return "\(days / 365) 年前"
    }
}

// MARK: - Presentation Helpers

/// What the app tells the user about an item, collapsed from the model's tiers.
enum Verdict {
    case clean, rebuildable, review, keep, locked, mixed

    var label: String {
        switch self {
        case .clean: return "可以清理"
        case .rebuildable: return "可清理，需重新构建或下载"
        case .review: return "清理前请先确认"
        case .keep: return "建议保留"
        case .locked: return "已保护，不可清理"
        case .mixed: return "零散小文件"
        }
    }
}

extension DecisionVerdict {
    var verdict: Verdict {
        if recovery != "none" && recommended_action == "rebuildable_clean" && !supportsBulkSelection {
            return .review
        }
        switch recommended_action {
        case "safe_clean": return .clean
        case "rebuildable_clean": return .rebuildable
        case "review": return .review
        default: return hard_protected ? .locked : .keep
        }
    }
}

extension TreemapTile {
    var verdict: Verdict {
        if is_unscanned_space || is_aggregated_other { return .mixed }
        return ai_verdict.verdict
    }
    var isCheckable: Bool {
        !is_aggregated_other && !is_unscanned_space && !is_scanning_subtree && ai_verdict.allowsManualSelection
    }
    var canOpen: Bool { is_dir && !is_aggregated_other && !is_unscanned_space && node_id != UInt32.max }
}

extension CacheRuleMatchGroup {
    /// Title without the trailing "(~/path)" hint; the paths are listed when expanded.
    var displayTitle: String {
        guard title.hasSuffix(")"), let open = title.range(of: " (", options: .backwards) else { return title }
        return String(title[..<open.lowerBound])
    }

    func replacingItems(_ newItems: [MatchedCacheEntry]) -> CacheRuleMatchGroup {
        CacheRuleMatchGroup(
            rule_id: rule_id, category: category, title: title, description: description,
            safety_tier: safety_tier,
            total_bytes: newItems.reduce(0) { $0 + $1.size_bytes },
            item_count: newItems.count, items: newItems
        )
    }
}

extension CacheRulesScanReport {
    /// Item hits narrow a group to matching paths. A group title alone
    /// keeps the whole group available for inspection.
    func matchingGroups(category: String?, query: String) -> [CacheRuleMatchGroup] {
        groups.compactMap { group in
            guard category == nil || group.category == category else { return nil }
            if query.isEmpty { return group }
            let hits = group.items.filter {
                $0.name.localizedCaseInsensitiveContains(query) || $0.path.localizedCaseInsensitiveContains(query)
            }
            if !hits.isEmpty { return group.replacingItems(hits) }
            return group.title.localizedCaseInsensitiveContains(query) ? group : nil
        }
    }

    /// Total size of the given paths, counting nested or repeated paths once.
    func totalBytes(of paths: Set<String>) -> UInt64 {
        var sizes: [String: UInt64] = [:]
        for group in groups {
            for item in group.items where paths.contains(item.path) {
                sizes[item.path] = item.size_bytes
            }
        }
        return PathSet.roots(sizes.keys).reduce(0) { $0 + (sizes[$1] ?? 0) }
    }

    var allItemsBytes: UInt64 {
        totalBytes(of: Set(groups.flatMap { $0.items.map(\.path) }))
    }

    /// Moving the Trash into the Trash frees nothing, so that rule is not offered.
    func withoutTrashRule() -> CacheRulesScanReport {
        rebuilt(groups.filter { $0.rule_id != "macos.trash" && !$0.rule_id.hasPrefix("macos.trash.") })
    }

    func removingItems(where isGone: (String) -> Bool) -> CacheRulesScanReport {
        rebuilt(groups.compactMap { group in
            let kept = group.items.filter { !isGone($0.path) }
            return kept.isEmpty ? nil : group.replacingItems(kept)
        })
    }

    func rebuilt(_ newGroups: [CacheRuleMatchGroup]) -> CacheRulesScanReport {
        let next = CacheRulesScanReport(
            scan_duration_ms: scan_duration_ms,
            total_reclaimable_bytes: 0, safe_reclaimable_bytes: 0,
            total_matched_items: newGroups.reduce(0) { $0 + $1.items.count },
            groups: newGroups
        )
        return CacheRulesScanReport(
            scan_duration_ms: scan_duration_ms,
            total_reclaimable_bytes: next.allItemsBytes,
            safe_reclaimable_bytes: next.totalBytes(of: next.defaultSelection),
            total_matched_items: next.total_matched_items,
            groups: newGroups
        )
    }
}

extension String {
    /// Replaces the home directory with "~".
    var abbreviatedPath: String { (self as NSString).abbreviatingWithTildeInPath }
}
