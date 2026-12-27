import AppKit
import Foundation
import Observation
import SwiftUI
import CByteWardCore

enum NavigationSection: String, CaseIterable, Identifiable {
    case dashboard = "系统概览"
    case treemap = "空间分析"
    case cleaner = "智能清理"

    var id: String { rawValue }

    var icon: String {
        switch self {
        case .dashboard: return "gauge.with.dots.needle.50percent"
        case .treemap: return "rectangle.3.group"
        case .cleaner: return "sparkles"
        }
    }
}

enum TreemapColorMode: String, CaseIterable, Identifiable {
    case aiScore = "清理建议"
    case category = "文件类型"
    var id: String { rawValue }
}

enum TreemapSortMode: String, CaseIterable, Identifiable {
    case size = "大小"
    case aiPriority = "可清理程度"
    var id: String { rawValue }
}

struct ScanLocation: Identifiable, Equatable {
    var id: String { path }
    let name: String
    let icon: String
    let path: String
}

struct ToastMessage: Equatable {
    let id = UUID()
    let text: String
    var isError = false
    var offersTrash = false
}

/// Helpers for sets of paths where one entry may live inside another.
enum PathSet {
    static func hasAncestor(of path: String, in set: Set<String>) -> Bool {
        var current = (path as NSString).deletingLastPathComponent
        while current.count > 1 {
            if set.contains(current) { return true }
            current = (current as NSString).deletingLastPathComponent
        }
        return false
    }

    /// Drops duplicates and anything already covered by a selected parent folder.
    static func roots(_ paths: some Sequence<String>) -> [String] {
        let set = Set(paths)
        return set.filter { !hasAncestor(of: $0, in: set) }
    }
}

@Observable
@MainActor
final class AppStore {
    static let shared = AppStore()

    static let historyCapacity = 48

    let bridge = RustBridge.shared

    // MARK: - Navigation & Visibility State

    var selectedSection: NavigationSection = .dashboard
    var isPopoverVisible: Bool = false {
        didSet { rescheduleTelemetryTimer() }
    }
    var isMainWindowVisible: Bool = false {
        didSet { rescheduleTelemetryTimer() }
    }
    var onMenuBarNeedsUpdate: (() -> Void)?
    var onRequestOpenMainWindow: ((NavigationSection) -> Void)?
    var onRequestOpenSettings: (() -> Void)?

    // MARK: - User-Configurable Optional Sensor Toggles

    var enableCPU: Bool {
        didSet { defaults.set(enableCPU, forKey: "bw.enableCPU"); triggerImmediatePoll() }
    }
    var enableGPU: Bool {
        didSet { defaults.set(enableGPU, forKey: "bw.enableGPU"); triggerImmediatePoll() }
    }
    var enableMemory: Bool {
        didSet { defaults.set(enableMemory, forKey: "bw.enableMemory"); triggerImmediatePoll() }
    }
    var enableThermal: Bool {
        didSet { defaults.set(enableThermal, forKey: "bw.enableThermal"); triggerImmediatePoll() }
    }
    var enableFan: Bool {
        didSet { defaults.set(enableFan, forKey: "bw.enableFan"); triggerImmediatePoll() }
    }
    var enableNetwork: Bool {
        didSet { defaults.set(enableNetwork, forKey: "bw.enableNetwork"); triggerImmediatePoll() }
    }

    // MARK: - Menu Bar Inline Pill Toggles

    var menuBarShowDisk: Bool {
        didSet { defaults.set(menuBarShowDisk, forKey: "bw.mb.disk"); onMenuBarNeedsUpdate?() }
    }
    var menuBarDiskShowFreeBytes: Bool {
        didSet { defaults.set(menuBarDiskShowFreeBytes, forKey: "bw.mb.diskFree"); onMenuBarNeedsUpdate?() }
    }
    var menuBarShowCPU: Bool {
        didSet { defaults.set(menuBarShowCPU, forKey: "bw.mb.cpu"); triggerImmediatePoll() }
    }
    var menuBarShowGPU: Bool {
        didSet { defaults.set(menuBarShowGPU, forKey: "bw.mb.gpu"); triggerImmediatePoll() }
    }
    var menuBarShowMemory: Bool {
        didSet { defaults.set(menuBarShowMemory, forKey: "bw.mb.mem"); triggerImmediatePoll() }
    }
    var menuBarShowTemp: Bool {
        didSet { defaults.set(menuBarShowTemp, forKey: "bw.mb.temp"); triggerImmediatePoll() }
    }
    var menuBarShowFan: Bool {
        didSet { defaults.set(menuBarShowFan, forKey: "bw.mb.fan"); triggerImmediatePoll() }
    }
    var menuBarShowNetwork: Bool {
        didSet { defaults.set(menuBarShowNetwork, forKey: "bw.mb.net"); triggerImmediatePoll() }
    }

    // MARK: - Performance & Polling Preferences

    var refreshInterval: Double {
        didSet { defaults.set(refreshInterval, forKey: "bw.refreshInterval"); rescheduleTelemetryTimer() }
    }
    var ecoBackgroundMode: Bool {
        didSet { defaults.set(ecoBackgroundMode, forKey: "bw.ecoMode"); rescheduleTelemetryTimer() }
    }
    var hideDockWhenWindowClosed: Bool {
        didSet { defaults.set(hideDockWhenWindowClosed, forKey: "bw.hideDock") }
    }
    var aiConfidenceThreshold: Double {
        didSet { defaults.set(aiConfidenceThreshold, forKey: "bw.aiThreshold") }
    }
    var extraWorkspaceRoots: [String] {
        didSet { defaults.set(extraWorkspaceRoots, forKey: "bw.workspaces") }
    }

    // MARK: - Live Telemetry Data & Sparkline Ring Buffers

    var hardwareInfo: SystemHardwareInfo = .placeholder
    var telemetry: TelemetrySample = TelemetrySample()

    var cpuHistory: [Double] = []
    var gpuHistory: [Double] = []
    var memHistory: [Double] = []
    var tempHistory: [Double] = []
    var fanHistory: [Double] = []
    var diskReadHistory: [Double] = []
    var diskWriteHistory: [Double] = []
    var netRxHistory: [Double] = []
    var netTxHistory: [Double] = []

    // MARK: - Progressive Disk Treemap & AI State

    var scanTargetPath: String
    var scanProgress: ScanProgressState = ScanProgressState()
    var treemapResponse: TreemapQueryResponse?
    var currentFocusNodeId: UInt32 = 0
    var selectedTile: TreemapTile?
    var hoveredTileId: String?
    /// Path → size of everything ticked in the space view, across folder levels.
    var checkedTreemapItems: [String: UInt64] = [:]
    var treemapColorMode: TreemapColorMode = .aiScore
    var treemapSortMode: TreemapSortMode = .size
    var lastViewportSize: CGSize = CGSize(width: 820, height: 520)
    /// Viewport the current tiles were laid out for; the canvas scales from this.
    var treemapLayoutSize: CGSize = CGSize(width: 820, height: 520)
    private var treemapRequestID = 0
    private var isLayoutQueryInFlight = false
    private var lastProgressiveLayoutAt: Date = .distantPast

    // MARK: - Cache Cleaner State

    private(set) var cacheScanStartedAt: Date?
    var isScanningCaches: Bool { cacheScanStartedAt != nil }
    var cacheReport: CacheRulesScanReport?
    var selectedCachePaths: Set<String> = []
    var cleanerCategoryFilter: String = "全部"
    var cleanerSearchQuery: String = ""

    // MARK: - Diagnostics & Feedback Banner

    var modelBenchmark: ModelBenchmarkReport?
    var toast: ToastMessage?
    /// Non-nil while items are being moved to the Trash.
    var trashProgress: (done: Int, total: Int)?

    private let defaults = UserDefaults.standard
    private var telemetryTimer: Timer?
    private var scanProgressTimer: Timer?
    private var isPollingTelemetry = false

    private init() {
        let d = UserDefaults.standard
        self.enableCPU = d.object(forKey: "bw.enableCPU") as? Bool ?? true
        self.enableGPU = d.object(forKey: "bw.enableGPU") as? Bool ?? true
        self.enableMemory = d.object(forKey: "bw.enableMemory") as? Bool ?? true
        self.enableThermal = d.object(forKey: "bw.enableThermal") as? Bool ?? true
        self.enableFan = d.object(forKey: "bw.enableFan") as? Bool ?? true
        self.enableNetwork = d.object(forKey: "bw.enableNetwork") as? Bool ?? true

        self.menuBarShowDisk = d.object(forKey: "bw.mb.disk") as? Bool ?? true
        self.menuBarDiskShowFreeBytes = d.object(forKey: "bw.mb.diskFree") as? Bool ?? false
        self.menuBarShowCPU = d.object(forKey: "bw.mb.cpu") as? Bool ?? true
        self.menuBarShowGPU = d.object(forKey: "bw.mb.gpu") as? Bool ?? false
        self.menuBarShowMemory = d.object(forKey: "bw.mb.mem") as? Bool ?? false
        self.menuBarShowTemp = d.object(forKey: "bw.mb.temp") as? Bool ?? false
        self.menuBarShowFan = d.object(forKey: "bw.mb.fan") as? Bool ?? false
        self.menuBarShowNetwork = d.object(forKey: "bw.mb.net") as? Bool ?? false

        let savedRefresh = d.double(forKey: "bw.refreshInterval")
        self.refreshInterval = savedRefresh > 0 ? savedRefresh : 2.0
        self.ecoBackgroundMode = d.object(forKey: "bw.ecoMode") as? Bool ?? true
        self.hideDockWhenWindowClosed = d.object(forKey: "bw.hideDock") as? Bool ?? false
        let savedThresh = d.double(forKey: "bw.aiThreshold")
        self.aiConfidenceThreshold = savedThresh > 0 ? savedThresh : 0.65

        let home = FileManager.default.homeDirectoryForCurrentUser.path
        self.scanTargetPath = home

        self.extraWorkspaceRoots = d.stringArray(forKey: "bw.workspaces") ?? []

        self.hardwareInfo = bridge.fetchSystemInfo()
        rescheduleTelemetryTimer()

        // Prime initial rate delta asynchronously off the main thread (0ms launch stall!)
        let initialMask = activeSensorBitmask(forceVisible: true)
        let bridgeRef = bridge
        Task.detached(priority: .utility) {
            _ = bridgeRef.pollTelemetry(flags: initialMask)
            try? await Task.sleep(nanoseconds: 45_000_000)
            let snap = bridgeRef.pollTelemetry(flags: initialMask)
            await MainActor.run {
                self.applyTelemetrySnapshot(snap, flags: initialMask)
            }
        }
    }

    // MARK: - Smart Eco Telemetry Scheduling (Non-Blocking Off-MainActor Sampling)

    func activeSensorBitmask(forceVisible: Bool = false) -> UInt32 {
        var mask: UInt32 = UInt32(BW_SENSOR_DISK.rawValue)
        let uiVisible = forceVisible || isPopoverVisible || isMainWindowVisible

        if uiVisible {
            if enableCPU { mask |= UInt32(BW_SENSOR_CPU.rawValue) }
            if enableMemory { mask |= UInt32(BW_SENSOR_MEMORY.rawValue) }
            if enableGPU { mask |= UInt32(BW_SENSOR_GPU.rawValue) }
            if enableThermal { mask |= UInt32(BW_SENSOR_THERMAL.rawValue) }
            if enableFan { mask |= UInt32(BW_SENSOR_FAN.rawValue) }
            if enableNetwork { mask |= UInt32(BW_SENSOR_NETWORK.rawValue) }
        } else {
            if enableCPU && menuBarShowCPU { mask |= UInt32(BW_SENSOR_CPU.rawValue) }
            if enableMemory && menuBarShowMemory { mask |= UInt32(BW_SENSOR_MEMORY.rawValue) }
            if enableGPU && menuBarShowGPU { mask |= UInt32(BW_SENSOR_GPU.rawValue) }
            if enableThermal && menuBarShowTemp { mask |= UInt32(BW_SENSOR_THERMAL.rawValue) }
            if enableFan && menuBarShowFan { mask |= UInt32(BW_SENSOR_FAN.rawValue) }
            if enableNetwork && menuBarShowNetwork { mask |= UInt32(BW_SENSOR_NETWORK.rawValue) }
        }
        return mask
    }

    func effectivePollingInterval() -> TimeInterval {
        if isPopoverVisible || isMainWindowVisible {
            return refreshInterval
        }
        if ecoBackgroundMode {
            let mask = activeSensorBitmask()
            let diskOnly = (mask == UInt32(BW_SENSOR_DISK.rawValue))
            return diskOnly ? 10.0 : max(refreshInterval, 3.0)
        }
        return refreshInterval
    }

    func rescheduleTelemetryTimer() {
        telemetryTimer?.invalidate()
        let interval = effectivePollingInterval()
        let timer = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.pollTelemetryTick()
            }
        }
        timer.tolerance = interval * 0.2
        RunLoop.main.add(timer, forMode: .common)
        telemetryTimer = timer
        pollTelemetryTick()
    }

    func triggerImmediatePoll() {
        rescheduleTelemetryTimer()
        onMenuBarNeedsUpdate?()
    }

    private func pollTelemetryTick() {
        guard !isPollingTelemetry else { return }
        isPollingTelemetry = true
        let flags = activeSensorBitmask()
        let bridgeRef = bridge

        Task.detached(priority: .utility) {
            let snap = bridgeRef.pollTelemetry(flags: flags)
            await MainActor.run {
                self.isPollingTelemetry = false
                self.applyTelemetrySnapshot(snap, flags: flags)
            }
        }
    }

    private func applyTelemetrySnapshot(_ snap: TelemetrySample, flags: UInt32) {
        self.telemetry = snap

        if (flags & UInt32(BW_SENSOR_DISK.rawValue)) != 0 {
            appendRing(&diskReadHistory, snap.diskReadBytesPerSec)
            appendRing(&diskWriteHistory, snap.diskWriteBytesPerSec)
        }
        if (flags & UInt32(BW_SENSOR_CPU.rawValue)) != 0 {
            appendRing(&cpuHistory, Double(snap.cpuTotalPercent))
        }
        if (flags & UInt32(BW_SENSOR_GPU.rawValue)) != 0 {
            appendRing(&gpuHistory, Double(snap.gpuDevicePercent))
        }
        if (flags & UInt32(BW_SENSOR_MEMORY.rawValue)) != 0 {
            appendRing(&memHistory, Double(snap.memUsagePercent))
        }
        if (flags & UInt32(BW_SENSOR_THERMAL.rawValue)) != 0 {
            appendRing(&tempHistory, Double(snap.cpuTempCelsius))
        }
        if (flags & UInt32(BW_SENSOR_FAN.rawValue)) != 0, let fan = snap.fans.first {
            appendRing(&fanHistory, Double(fan.currentRPM))
        }
        if (flags & UInt32(BW_SENSOR_NETWORK.rawValue)) != 0 {
            appendRing(&netRxHistory, snap.netRxBytesPerSec)
            appendRing(&netTxHistory, snap.netTxBytesPerSec)
        }

        onMenuBarNeedsUpdate?()
    }

    func refreshVolumes() {
        let bridgeRef = bridge
        Task.detached(priority: .utility) {
            let info = bridgeRef.fetchSystemInfo()
            await MainActor.run {
                self.hardwareInfo = info
            }
        }
    }

    private func appendRing(_ arr: inout [Double], _ value: Double) {
        if arr.count >= Self.historyCapacity {
            arr.removeFirst()
        }
        arr.append(value)
    }

    // MARK: - Menu Bar Formatted Title Segments

    var menuBarInlineText: String {
        var parts: [String] = []
        if menuBarShowDisk {
            if menuBarDiskShowFreeBytes && telemetry.diskTotalBytes > 0 {
                parts.append("磁盘 \(ByteFormatter.compactString(from: telemetry.diskAvailBytes))")
            } else {
                parts.append(String(format: "%.0f%%", telemetry.diskUsagePercent))
            }
        }
        if enableCPU && menuBarShowCPU {
            parts.append(String(format: "CPU %.0f%%", telemetry.cpuTotalPercent))
        }
        if enableGPU && menuBarShowGPU && telemetry.gpuAvailable {
            parts.append(String(format: "GPU %.0f%%", telemetry.gpuDevicePercent))
        }
        if enableMemory && menuBarShowMemory {
            parts.append(String(format: "内存 %.0f%%", telemetry.memUsagePercent))
        }
        if enableThermal && menuBarShowTemp && telemetry.thermalAvailable {
            parts.append(String(format: "%.0f°C", telemetry.cpuTempCelsius))
        }
        if enableFan && menuBarShowFan, let firstFan = telemetry.fans.first {
            parts.append("\(firstFan.currentRPM)RPM")
        }
        if enableNetwork && menuBarShowNetwork {
            parts.append("↓\(ByteFormatter.compactRateString(bytesPerSec: telemetry.netRxBytesPerSec))")
        }
        return parts.joined(separator: "  ")
    }

    // MARK: - Progressive Disk Treemap Scanning & Focus-Aware Navigation

    func analyze(_ path: String) {
        selectedSection = .treemap
        if path != scanTargetPath || (treemapResponse == nil && !scanProgress.isScanning) {
            startScan(path: path, forceFullRescan: false)
        }
    }

    func startScan(path: String? = nil, forceFullRescan: Bool = false) {
        let target = path ?? scanTargetPath
        treemapRequestID += 1
        hoveredTileId = nil
        scanTargetPath = target
        selectedTile = nil
        checkedTreemapItems.removeAll()
        treemapResponse = nil
        currentFocusNodeId = 0
        lastProgressiveLayoutAt = .distantPast

        guard bridge.startDiskScan(rootPath: target, forceFullRescan: forceFullRescan) else {
            showBanner("无法打开 \(target)", isError: true)
            return
        }
        let initialProg = bridge.getScanProgress()
        scanProgress = initialProg

        scanProgressTimer?.invalidate()

        // If FSEvents + .bwcache satisfied the scan synchronously in < 50ms, render right away!
        if !initialProg.isScanning && initialProg.isCompleted {
            currentFocusNodeId = initialProg.rootNodeId
            reloadTreemapLayout()
            return
        }

        // Schedule fast first progressive skeleton paint at ~90ms, then smooth 100ms progress / 360ms layout ticks
        let timer = Timer(timeInterval: 0.10, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.checkScanProgressTick()
            }
        }
        timer.tolerance = 0.025
        RunLoop.main.add(timer, forMode: .common)
        scanProgressTimer = timer
    }

    func cancelScan() {
        bridge.cancelDiskScan()
    }

    private func checkScanProgressTick() {
        let prog = bridge.getScanProgress()
        scanProgress = prog

        if !prog.isScanning {
            scanProgressTimer?.invalidate()
            scanProgressTimer = nil
            if prog.isCompleted && !prog.wasCancelled {
                if treemapResponse == nil {
                    currentFocusNodeId = prog.rootNodeId
                }
                reloadTreemapLayout(force: true)
            }
            return
        }

        // Stream live progressive Treemap frames!
        // First paint triggers as soon as top-level directories have bytes; subsequent frames throttle to ~360ms.
        let now = Date()
        let needsFirstPaint = (treemapResponse == nil && prog.scannedBytes > 0)
        let intervalElapsed = now.timeIntervalSince(lastProgressiveLayoutAt) >= 0.36
        if !isLayoutQueryInFlight && (needsFirstPaint || intervalElapsed) {
            lastProgressiveLayoutAt = now
            reloadTreemapLayout()
        }
    }

    func reloadTreemapLayout(viewport: CGSize? = nil, force: Bool = false) {
        if let vp = viewport, vp.width > 120, vp.height > 120 {
            lastViewportSize = vp
        }
        let targetId = currentFocusNodeId
        let vp = lastViewportSize
        let bridgeRef = bridge
        treemapRequestID += 1
        let requestID = treemapRequestID
        isLayoutQueryInFlight = true
        if force {
            lastProgressiveLayoutAt = Date()
        }

        Task.detached(priority: .userInitiated) {
            let resp = bridgeRef.queryTreemap(
                nodeId: targetId,
                viewportWidth: Double(vp.width),
                viewportHeight: Double(vp.height),
                maxTiles: 110
            )
            await MainActor.run {
                self.isLayoutQueryInFlight = false
                guard requestID == self.treemapRequestID else { return }
                if let resp {
                    self.treemapResponse = resp
                    self.treemapLayoutSize = CGSize(width: max(200, vp.width), height: max(200, vp.height))
                    self.currentFocusNodeId = resp.focus_node_id
                    if let sel = self.selectedTile {
                        self.selectedTile = resp.tiles.first(where: { $0.path == sel.path })
                    }
                } else if targetId != 0 && !self.scanProgress.isScanning {
                    self.currentFocusNodeId = 0
                    self.reloadTreemapLayout()
                }
            }
        }
    }

    func drillDown(to tile: TreemapTile) {
        guard tile.canOpen else { return }
        hoveredTileId = nil
        currentFocusNodeId = tile.node_id
        selectedTile = nil
        // Hijack background scanner priority immediately so the user's opened folder converges first!
        bridge.setScanFocus(nodeId: tile.node_id)
        reloadTreemapLayout(force: true)
    }

    func jumpToBreadcrumb(_ crumb: BreadcrumbItem) {
        hoveredTileId = nil
        currentFocusNodeId = crumb.node_id
        selectedTile = nil
        bridge.setScanFocus(nodeId: crumb.node_id)
        reloadTreemapLayout(force: true)
    }

    func navigateUp() {
        guard let crumbs = treemapResponse?.breadcrumbs, crumbs.count >= 2 else { return }
        let parent = crumbs[crumbs.count - 2]
        jumpToBreadcrumb(parent)
    }

    func chooseFolderAndScan() {
        let panel = NSOpenPanel()
        panel.title = "选择要分析的文件夹或磁盘"
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "分析"
        if panel.runModal() == .OK, let url = panel.url {
            startScan(path: url.path, forceFullRescan: false)
        }
    }

    var scanLocations: [ScanLocation] {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let rootVolName = hardwareInfo.volumes.first(where: { $0.mount_point == "/" })?.name ?? "Macintosh HD"
        var result = [
            ScanLocation(name: rootVolName, icon: "internaldrive", path: "/"),
            ScanLocation(name: "个人文件夹", icon: "house", path: home),
            ScanLocation(name: "下载", icon: "arrow.down.circle", path: "\(home)/Downloads"),
            ScanLocation(name: "资源库", icon: "books.vertical", path: "\(home)/Library"),
            ScanLocation(name: "应用程序", icon: "square.grid.3x3", path: "/Applications")
        ]
        for vol in hardwareInfo.volumes where !vol.is_internal && vol.total_bytes >= 1_000_000_000 {
            result.append(ScanLocation(name: vol.name, icon: "externaldrive", path: vol.mount_point))
        }
        return result
    }

    var scanTargetName: String {
        if scanTargetPath == "/" {
            return hardwareInfo.volumes.first(where: { $0.mount_point == "/" })?.name ?? "Macintosh HD"
        }
        return scanLocations.first(where: { $0.path == scanTargetPath })?.name
            ?? (scanTargetPath as NSString).lastPathComponent
    }

    /// Items the model recommends cleaning in the current folder.
    var recommendedTiles: [TreemapTile] {
        (treemapResponse?.tiles ?? []).filter {
            $0.isCheckable
                && $0.ai_verdict.isRecommendedForClean
                && Double($0.ai_verdict.reclaim_score) >= aiConfidenceThreshold
        }
    }

    func checkRecommendedTiles() {
        for tile in recommendedTiles {
            checkedTreemapItems[tile.path] = tile.size_bytes
        }
    }

    func toggleChecked(_ tile: TreemapTile) {
        guard tile.isCheckable else { return }
        if checkedTreemapItems[tile.path] != nil {
            checkedTreemapItems[tile.path] = nil
        } else {
            checkedTreemapItems[tile.path] = tile.size_bytes
        }
    }

    var checkedTreemapTotalBytes: UInt64 {
        PathSet.roots(checkedTreemapItems.keys).reduce(0) { $0 + (checkedTreemapItems[$1] ?? 0) }
    }

    // MARK: - Built-in Cache Rules & Safe Trash Cleanup

    func runCacheRulesScan() {
        guard !isScanningCaches else { return }
        cacheScanStartedAt = Date()
        let roots = extraWorkspaceRoots
        let bridgeRef = bridge

        Task.detached(priority: .utility) {
            let report = bridgeRef.scanCacheRules(extraWorkspaceRoots: roots)
            await MainActor.run {
                self.cacheScanStartedAt = nil
                let report = report?.withoutTrashRule()
                self.cacheReport = report
                if report == nil {
                    self.showBanner("扫描失败，请重试", isError: true)
                }
                var defaultsSelected = Set<String>()
                if let groups = report?.groups {
                    for g in groups {
                        for item in g.items where item.default_selected {
                            defaultsSelected.insert(item.path)
                        }
                    }
                }
                self.selectedCachePaths = defaultsSelected
            }
        }
    }

    func selectCachePreset(includeRebuildable: Bool) {
        guard let groups = cacheReport?.groups else { return }
        var next = Set<String>()
        for g in groups {
            if g.safety_tier == "safe" || (includeRebuildable && g.safety_tier == "recreate_cost") {
                for it in g.items where !it.is_recently_active {
                    next.insert(it.path)
                }
            }
        }
        selectedCachePaths = next
    }

    var selectedCacheTotalBytes: UInt64 {
        cacheReport?.totalBytes(of: selectedCachePaths) ?? 0
    }

    /// Validates each path through O(1) Rust guardrails, then moves it to the Finder Trash off the main thread.
    func movePathsToTrash(_ candidatePaths: [String]) {
        let paths = PathSet.roots(candidatePaths)
        guard !paths.isEmpty, trashProgress == nil else { return }

        // Pre-snapshot known sizes so validation never needs to recursively walk subtrees on disk!
        var knownSizes: [String: UInt64] = checkedTreemapItems
        if let groups = cacheReport?.groups {
            for g in groups {
                for item in g.items where knownSizes[item.path] == nil {
                    knownSizes[item.path] = item.size_bytes
                }
            }
        }
        if let tiles = treemapResponse?.tiles {
            for t in tiles where knownSizes[t.path] == nil {
                knownSizes[t.path] = t.size_bytes
            }
        }

        trashProgress = (0, paths.count)
        let bridgeRef = bridge

        Task.detached(priority: .userInitiated) {
            var trashed: [String] = []
            var freedBytes: UInt64 = 0
            var skipped = 0
            var blockedReason: String?

            for (index, path) in paths.enumerated() {
                if let check = bridgeRef.validateCleanupPaths([path]), !check.valid_paths.isEmpty {
                    do {
                        try FileManager.default.trashItem(at: URL(fileURLWithPath: path), resultingItemURL: nil)
                        trashed.append(path)
                        let known = knownSizes[path] ?? 0
                        freedBytes += max(known, check.estimated_freed_bytes)
                    } catch {
                        skipped += 1
                    }
                } else {
                    skipped += 1
                    blockedReason = blockedReason ?? "部分项目受保护或已不存在"
                }
                await MainActor.run { self.trashProgress = (index + 1, paths.count) }
            }

            if !trashed.isEmpty {
                _ = bridgeRef.pruneDeletedPaths(trashed)
            }
            let result = (trashed, freedBytes, skipped, blockedReason)
            await MainActor.run {
                self.finishTrash(trashed: result.0, freedBytes: result.1, skipped: result.2, blockedReason: result.3)
            }
        }
    }

    private func finishTrash(trashed: [String], freedBytes: UInt64, skipped: Int, blockedReason: String?) {
        trashProgress = nil
        guard !trashed.isEmpty else {
            showBanner(blockedReason ?? "无法移到废纸篓：文件正在使用，或需要「完全磁盘访问权限」", isError: true)
            return
        }

        var text = "已将 \(ByteFormatter.string(from: freedBytes)) 移到废纸篓，清倒后释放空间"
        if skipped > 0 { text += "（\(skipped) 项已跳过）" }
        toast(ToastMessage(text: text, offersTrash: true))

        let removed = Set(trashed)
        func isGone(_ path: String) -> Bool {
            removed.contains(path) || PathSet.hasAncestor(of: path, in: removed)
        }
        checkedTreemapItems = checkedTreemapItems.filter { !isGone($0.key) }
        selectedCachePaths = selectedCachePaths.filter { !isGone($0) }
        cacheReport = cacheReport?.removingItems(where: isGone)
        if let sel = selectedTile, isGone(sel.path) { selectedTile = nil }
        if treemapResponse != nil { reloadTreemapLayout(force: true) }

        refreshVolumes()
        pollTelemetryTick()
    }

    func openTrash() {
        let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")
        NSWorkspace.shared.open(url)
    }

    func openFullDiskAccessSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles") {
            NSWorkspace.shared.open(url)
        }
    }

    // MARK: - Helpers & Diagnostics

    func revealInFinder(_ path: String) {
        let url = URL(fileURLWithPath: path)
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    func runModelBenchmark() {
        let bridgeRef = bridge
        Task.detached(priority: .utility) {
            let rep = bridgeRef.benchmarkDecisionModel(iterations: 51_200)
            await MainActor.run {
                self.modelBenchmark = rep
            }
        }
    }

    func openMainWindow(section: NavigationSection) {
        selectedSection = section
        onRequestOpenMainWindow?(section)
    }

    func openSettings() {
        onRequestOpenSettings?()
    }

    func showBanner(_ message: String, isError: Bool = false) {
        toast(ToastMessage(text: message, isError: isError))
    }

    private func toast(_ message: ToastMessage) {
        toast = message
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 6_000_000_000)
            if self.toast?.id == message.id {
                self.toast = nil
            }
        }
    }
}
