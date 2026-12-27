import SwiftUI

/// Overview: how much space is left, what can be done about it, and how the Mac is doing.
struct DashboardView: View {
    @Bindable var store: AppStore

    private var snap: TelemetrySample { store.telemetry }
    private var hw: SystemHardwareInfo { store.hardwareInfo }

    private var mainVolume: VolumeInfo? {
        hw.displayVolumes.first(where: { $0.mount_point == "/" }) ?? hw.displayVolumes.first
    }

    var body: some View {
        GeometryReader { geometry in
            let compact = geometry.size.height < 610 || geometry.size.width < 724
            ScrollView {
                VStack(alignment: .leading, spacing: compact ? 12 : 16) {
                    if let mainVolume {
                        storageHero(mainVolume, compact: compact)
                    }
                    let others = hw.displayVolumes.filter { $0.id != mainVolume?.id }
                    if !others.isEmpty {
                        VStack(spacing: 0) {
                            ForEach(others) { volume in
                                if volume.id != others.first?.id { Divider().padding(.leading, 52) }
                                VolumeRow(volume: volume) { store.analyze(volume.mount_point) }
                            }
                        }
                        .contentSurface()
                    }

                    HStack(alignment: .firstTextBaseline) {
                        Text("系统活动").font(.title3.weight(.semibold))
                        Spacer()
                        Text("每 \(Int(store.refreshInterval)) 秒更新，点按查看详情")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    }
                    .padding(.top, compact ? 2 : 8)
                    .padding(.bottom, compact ? -4 : -6)

                    activity(compact: compact, narrow: geometry.size.width < 600)
                }
                .padding(.horizontal, DS.pagePadding)
                .padding(.top, compact ? 4 : 8)
                .padding(.bottom, compact ? 14 : DS.pagePadding)
                .frame(maxWidth: 1040)
                .frame(maxWidth: .infinity)
            }
            .fadesUnderToolbar()
        }
        .navigationTitle(NavigationSection.dashboard.rawValue)
        .navigationSubtitle("\(hw.cpu_brand) · \(ByteFormatter.memoryCapacity(from: hw.memory_total_bytes)) · \(hw.os_version)")
        .onAppear { store.refreshVolumes() }
    }

    // MARK: - Storage

    private func storageHero(_ volume: VolumeInfo, compact: Bool) -> some View {
        let live = volume.mount_point == "/" && snap.diskTotalBytes > 0
        let percent = live ? snap.diskUsagePercent : volume.usage_percent
        let level = StatusLevel.disk(percent: percent)
        let available = live ? snap.diskAvailBytes : volume.avail_bytes
        let used = live ? snap.diskUsedBytes : volume.used_bytes
        let total = live ? snap.diskTotalBytes : volume.total_bytes
        let found = volume.mount_point == "/" ? reclaimableBytes(onExternalVolumes: hw.volumes.filter { $0.id != "/" }) : 0
        let reclaimable = min(found, used)

        return HStack(spacing: compact ? 20 : 30) {
            CapacityDial(percent: percent, reclaimable: Double(reclaimable) / Double(max(total, 1)),
                         diameter: compact ? 142 : 172)

            VStack(alignment: .leading, spacing: compact ? 8 : 12) {
                HStack(spacing: 8) {
                    Text(volume.name).font(.headline).lineLimit(1)
                    if level != .normal {
                        StatusChip(text: level == .critical ? "空间不足" : "空间偏低", color: level.color)
                    }
                    Spacer(minLength: 8)
                    heroActions(volume, reclaimable: reclaimable)
                }

                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Readout(ByteFormatter.string(from: available), size: compact ? 46 : 56)
                    Text("可用，共 \(ByteFormatter.string(from: total))")
                        .font(.title3)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }

                HStack(spacing: compact ? 20 : 30) {
                    if reclaimable > 0 {
                        LegendStat(title: "其他已用", value: ByteFormatter.string(from: used - reclaimable), color: level.color)
                        LegendStat(title: "可清理", value: ByteFormatter.string(from: reclaimable), color: Palette.aqua)
                            .help("这块磁盘上的缓存和可重新生成的项目，不含需要先确认的项目")
                    } else {
                        LegendStat(title: "已用", value: ByteFormatter.string(from: used), color: level.color)
                    }
                }
            }
        }
        .padding(.vertical, compact ? 12 : 18)
        .padding(.leading, compact ? 14 : 20)
        .padding(.trailing, compact ? 18 : 24)
        .background {
            RadialGradient(colors: [Palette.azure.opacity(0.13), Palette.aqua.opacity(0.05), .clear],
                           center: UnitPoint(x: 0.1, y: 0.5), startRadius: 20, endRadius: 520)
                .clipShape(RoundedRectangle(cornerRadius: DS.heroRadius, style: .continuous))
        }
        .contentSurface(radius: DS.heroRadius)
    }

    private func heroActions(_ volume: VolumeInfo, reclaimable: UInt64) -> some View {
        HStack(spacing: 8) {
            Button("分析磁盘") { store.analyze(volume.mount_point) }
                .buttonStyle(.bordered)
                .help("查看 \(volume.name) 上哪些内容占用空间")
            Button {
                store.selectedSection = .cleaner
            } label: {
                Label(reclaimable > 0 ? "清理" : "查找可清理项", systemImage: "sparkles")
            }
            .buttonStyle(.borderedProminent)
            .help("查看可以清理的缓存和构建产物")
        }
        .buttonBorderShape(.capsule)
        .fixedSize()
    }

    /// Leaves out the "check first" tier: those files may still be wanted.
    private func reclaimableBytes(onExternalVolumes externals: [VolumeInfo]) -> UInt64 {
        guard let report = store.cacheReport else { return 0 }
        let paths = report.groups.filter { $0.safety_tier != "review" }.flatMap { $0.items.map(\.path) }.filter { path in
            !externals.contains { path.hasPrefix($0.mount_point + "/") }
        }
        return report.totalBytes(of: Set(paths))
    }

    // MARK: - Activity

    private var showsGPU: Bool { store.enableGPU && snap.gpuAvailable }
    private var showsThermal: Bool {
        (store.enableThermal && snap.thermalAvailable) || (store.enableFan && !snap.fans.isEmpty)
    }

    /// CPU and memory get the room their breakdowns need; everything else shares one row.
    private func activity(compact: Bool, narrow: Bool) -> some View {
        let gap: CGFloat = compact ? 10 : 14
        let small = 1 + [showsGPU, showsThermal, store.enableNetwork].filter { $0 }.count
        return VStack(spacing: gap) {
            if store.enableCPU || store.enableMemory {
                HStack(spacing: gap) {
                    if store.enableCPU { cpuTile }
                    if store.enableMemory { memoryTile }
                }
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: gap), count: narrow ? min(small, 2) : small),
                      spacing: gap) {
                if showsGPU { gpuTile }
                if showsThermal { thermalTile }
                if store.enableNetwork { networkTile }
                diskTile
            }
        }
        .controlSize(compact ? .small : .regular)
    }

    private var cpuTile: some View {
        MetricTile(
            kind: .cpu, title: "CPU",
            value: percent(snap.cpuTotalPercent),
            note: "\(hw.cpu_total_cores) 核心",
            history: store.cpuHistory,
            maxValue: 100,
            historyLabel: { percent(store.cpuHistory[$0]) },
            wide: true
        ) {
            CoreBars(usages: snap.cpuCoreUsages, firstCluster: Int(hw.cpu_cluster0_cores))
        } detail: {
            DetailRow("用户", percent(snap.cpuUserPercent))
            DetailRow("系统", percent(snap.cpuSystemPercent))
            DetailRow("平均负载", String(format: "%.1f  %.1f  %.1f", snap.loadAvg1m, snap.loadAvg5m, snap.loadAvg15m))
            DetailRow("核心", "\(hw.cpu_cluster0_cores) \(hw.cpu_cluster0_name) + \(hw.cpu_cluster1_cores) \(hw.cpu_cluster1_name)")
        }
    }

    private var memoryTile: some View {
        let level = StatusLevel.memory(pressure: snap.memPressureLevel)
        return MetricTile(
            kind: .memory, title: "内存",
            value: percent(snap.memUsagePercent),
            note: level == .normal
                ? "\(ByteFormatter.memory(from: snap.memUsedBytes)) / \(ByteFormatter.memoryCapacity(from: snap.memTotalBytes))"
                : (level == .critical ? "压力很高" : "压力偏高"),
            level: level,
            history: store.memHistory,
            maxValue: 100,
            historyLabel: { percent(store.memHistory[$0]) },
            wide: true
        ) {
            MemoryBreakdown(snap: snap)
        } detail: {
            DetailRow("已用", "\(ByteFormatter.memory(from: snap.memUsedBytes)) / \(ByteFormatter.memoryCapacity(from: snap.memTotalBytes))")
            DetailRow("应用", ByteFormatter.memory(from: snap.memAppBytes))
            DetailRow("联动内存", ByteFormatter.memory(from: snap.memWiredBytes))
            DetailRow("已压缩", ByteFormatter.memory(from: snap.memCompressedBytes))
            DetailRow("文件缓存", ByteFormatter.memory(from: snap.memCachedBytes))
            DetailRow("交换", ByteFormatter.memory(from: snap.swapUsedBytes))
        }
    }

    private var gpuTile: some View {
        MetricTile(
            kind: .gpu, title: "GPU",
            value: percent(snap.gpuDevicePercent),
            note: snap.gpuInUseMemoryBytes > 0 ? ByteFormatter.memory(from: snap.gpuInUseMemoryBytes) : nil,
            history: store.gpuHistory,
            maxValue: 100,
            historyLabel: { percent(store.gpuHistory[$0]) }
        ) {
            DetailRow("渲染", percent(snap.gpuRendererPercent))
            DetailRow("几何", percent(snap.gpuTilerPercent))
            DetailRow("使用中的显存", ByteFormatter.memory(from: snap.gpuInUseMemoryBytes))
            DetailRow("已分配的显存", ByteFormatter.memory(from: snap.gpuAllocMemoryBytes))
        }
    }

    private var thermalTile: some View {
        let showsTemperature = store.enableThermal && snap.thermalAvailable
        let fan = store.enableFan ? snap.fans.first : nil
        let fanText = fan.map { "\($0.currentRPM) 转/分" }

        return MetricTile(
            kind: showsTemperature ? .temperature : .fan,
            title: showsTemperature ? "温度" : "风扇",
            value: showsTemperature ? String(format: "%.0f°C", snap.cpuTempCelsius) : (fanText ?? "–"),
            note: showsTemperature ? fanText : nil,
            level: showsTemperature ? .temperature(celsius: snap.cpuTempCelsius) : .normal,
            history: showsTemperature ? store.tempHistory : store.fanHistory,
            maxValue: showsTemperature ? 110 : fan.flatMap { $0.maxRPM > 0 ? Double($0.maxRPM) : nil },
            historyLabel: {
                showsTemperature ? String(format: "%.0f°C", store.tempHistory[$0]) : String(format: "%.0f 转/分", store.fanHistory[$0])
            }
        ) {
            if showsTemperature {
                DetailRow("CPU", String(format: "%.0f°C", snap.cpuTempCelsius))
                DetailRow("GPU", String(format: "%.0f°C", snap.gpuTempCelsius))
            }
            if store.enableFan {
                ForEach(snap.fans) { fan in
                    DetailRow(fan.name, "\(fan.currentRPM) / \(fan.maxRPM) 转/分")
                }
            }
        }
    }

    private var networkTile: some View {
        MetricTile(
            kind: .network, title: "网络",
            value: rate(snap.netRxBytesPerSec),
            valuePrefix: "↓",
            note: "↑ \(rate(snap.netTxBytesPerSec))",
            history: store.netRxHistory,
            secondary: store.netTxHistory,
            historyLabel: { pairLabel("下载", store.netRxHistory, "上传", store.netTxHistory, at: $0) }
        ) {
            DetailRow("下载", rate(snap.netRxBytesPerSec), key: ActivityKind.network.color)
            DetailRow("上传", rate(snap.netTxBytesPerSec), key: DS.secondaryLine)
            DetailRow("累计下载", ByteFormatter.string(from: snap.netTotalRxBytes))
            DetailRow("累计上传", ByteFormatter.string(from: snap.netTotalTxBytes))
            DetailRow("接口", snap.netPrimaryInterface)
        }
    }

    private var diskTile: some View {
        MetricTile(
            kind: .disk, title: "磁盘",
            value: rate(snap.diskReadBytesPerSec),
            valuePrefix: "读",
            note: "写 \(rate(snap.diskWriteBytesPerSec))",
            history: store.diskReadHistory,
            secondary: store.diskWriteHistory,
            historyLabel: { pairLabel("读取", store.diskReadHistory, "写入", store.diskWriteHistory, at: $0) }
        ) {
            DetailRow("读取", rate(snap.diskReadBytesPerSec), key: ActivityKind.disk.color)
            DetailRow("写入", rate(snap.diskWriteBytesPerSec), key: DS.secondaryLine)
        }
    }

    private func percent(_ value: some BinaryFloatingPoint) -> String {
        String(format: "%.0f%%", Double(value))
    }

    private func rate(_ bytesPerSec: Double) -> String {
        ByteFormatter.rateString(bytesPerSec: bytesPerSec)
    }

    private func pairLabel(_ first: String, _ a: [Double], _ second: String, _ b: [Double], at index: Int) -> String {
        let other = index < b.count ? "，\(second) \(rate(b[index]))" : ""
        return "\(first) \(rate(a[index]))\(other)"
    }
}

// MARK: - Volumes

private struct VolumeRow: View {
    let volume: VolumeInfo
    let action: () -> Void
    @State private var isHovered = false

    var body: some View {
        let level = StatusLevel.disk(percent: volume.usage_percent)
        Button(action: action) {
            HStack(spacing: 14) {
                Image(systemName: volume.is_internal ? "internaldrive.fill" : "externaldrive.fill")
                    .font(.title3)
                    .foregroundStyle(.secondary)
                    .frame(width: 26)
                VStack(alignment: .leading, spacing: 1) {
                    Text(volume.name).fontWeight(.medium).lineLimit(1)
                    Text("\(volume.fs_type) · \(ByteFormatter.string(from: volume.total_bytes))")
                        .foregroundStyle(.secondary).font(.caption)
                }
                if level != .normal {
                    StatusChip(text: level == .critical ? "空间不足" : "空间偏低", color: level.color)
                }
                Spacer(minLength: 0)
                UsageBar(fraction: Double(volume.usage_percent) / 100, level: level)
                    .frame(maxWidth: 200)
                Text(String(format: "%.0f%%", volume.usage_percent))
                    .foregroundStyle(.secondary)
                Text("\(ByteFormatter.string(from: volume.avail_bytes)) 可用")
                    .fixedSize()
                Image(systemName: "chevron.forward")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.tertiary)
            }
            .monospacedDigit()
            .padding(.horizontal, 18)
            .frame(height: 54)
            .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: DS.radius, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .help("分析 \(volume.name) 的空间占用")
    }
}

// MARK: - Metric Tiles

/// One number and its recent trend. Clicking shows the breakdown.
private struct MetricTile<Breakdown: View, Detail: View>: View {
    @Environment(\.controlSize) private var controlSize
    let kind: ActivityKind
    let title: String
    let value: String
    var valuePrefix: String? = nil
    var note: String? = nil
    var level: StatusLevel = .normal
    let history: [Double]
    var secondary: [Double] = []
    var maxValue: Double? = nil
    let historyLabel: (Int) -> String
    var wide = false
    @ViewBuilder let breakdown: () -> Breakdown
    @ViewBuilder let detail: () -> Detail

    @State private var isHovered = false
    @State private var showsDetail = false

    private var tint: Color { level == .normal ? kind.color : level.color }
    private var compact: Bool { controlSize == .small }

    var body: some View {
        Button { showsDetail.toggle() } label: {
            VStack(alignment: .leading, spacing: compact ? 6 : 9) {
                header
                if wide {
                    HStack(alignment: .bottom, spacing: 16) {
                        readout(size: compact ? 28 : 34)
                            .frame(minWidth: compact ? 62 : 76, alignment: .leading)
                        sparkline.frame(height: compact ? 32 : 42)
                    }
                    breakdown()
                } else {
                    readout(size: compact ? 20 : 24)
                    sparkline.frame(height: compact ? 24 : 34)
                }
            }
            .padding(.horizontal, compact ? 12 : 16)
            .padding(.vertical, compact ? 10 : 14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(isHovered || showsDetail ? tint.opacity(0.07) : .clear,
                        in: RoundedRectangle(cornerRadius: DS.radius, style: .continuous))
            .contentSurface()
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .help("查看\(title)详情")
        .popover(isPresented: $showsDetail, arrowEdge: .bottom) {
            MetricDetail(kind: kind, title: title, history: history, secondary: secondary, maxValue: maxValue,
                         tint: tint, label: historyLabel, rows: detail)
        }
    }

    private var header: some View {
        HStack(spacing: 7) {
            Image(systemName: level == .normal ? kind.symbol : "exclamationmark.triangle.fill")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(tint)
                .frame(width: 18, height: 16)
            Text(title).fontWeight(.medium).fixedSize()
            Spacer(minLength: 4)
            if let note {
                Text(note)
                    .font(compact ? .caption : .callout)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
                    .minimumScaleFactor(0.75)
            }
        }
        .lineLimit(1)
    }

    private func readout(size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            if let valuePrefix {
                Text(valuePrefix)
                    .font(.system(size: size * 0.6, weight: .semibold, design: .rounded))
                    .foregroundStyle(.secondary)
            }
            Readout(value, size: size)
        }
    }

    private var sparkline: some View {
        SparklineView(values: history, secondary: secondary, maxValue: maxValue, tint: tint)
            .padding(.horizontal, -4)
    }
}

extension MetricTile where Breakdown == EmptyView {
    init(kind: ActivityKind, title: String, value: String, valuePrefix: String? = nil, note: String? = nil,
         level: StatusLevel = .normal, history: [Double], secondary: [Double] = [], maxValue: Double? = nil,
         historyLabel: @escaping (Int) -> String, @ViewBuilder detail: @escaping () -> Detail) {
        self.init(kind: kind, title: title, value: value, valuePrefix: valuePrefix, note: note, level: level,
                  history: history, secondary: secondary, maxValue: maxValue, historyLabel: historyLabel,
                  wide: false, breakdown: { EmptyView() }, detail: detail)
    }
}

/// Load per core. A wider gap separates the two core clusters.
private struct CoreBars: View {
    let usages: [Float]
    let firstCluster: Int

    var body: some View {
        Canvas { context, size in
            guard !usages.isEmpty else { return }
            let gap: CGFloat = 3
            let clusterGap: CGFloat = firstCluster > 0 && firstCluster < usages.count ? 8 : 0
            let width = (size.width - gap * CGFloat(usages.count - 1) - clusterGap) / CGFloat(usages.count)
            guard width > 0 else { return }
            for (index, usage) in usages.enumerated() {
                let x = CGFloat(index) * (width + gap) + (index >= firstCluster ? clusterGap : 0)
                let height = max(2, size.height * CGFloat(min(max(usage, 0), 100) / 100))
                let slot = Path(roundedRect: CGRect(x: x, y: 0, width: width, height: size.height), cornerRadius: 2.5)
                context.fill(slot, with: .color(DS.track))
                var clipped = context
                clipped.clip(to: slot)
                clipped.fill(Path(CGRect(x: x, y: size.height - height, width: width, height: height)),
                             with: .color(Palette.azure))
            }
        }
        .frame(height: 28)
        .accessibilityHidden(true)
    }
}

/// What the used memory is made of.
private struct MemoryBreakdown: View {
    let snap: TelemetrySample

    var body: some View {
        let parts: [(name: String, bytes: UInt64, color: Color)] = [
            ("应用", snap.memAppBytes, Palette.rose),
            ("联动", snap.memWiredBytes, Palette.cyan),
            ("压缩", snap.memCompressedBytes, Palette.ember)
        ]
        VStack(alignment: .leading, spacing: 6) {
            SegmentedMeter(parts: parts.map { .init(id: $0.name, value: Double($0.bytes), color: $0.color) },
                           total: Double(snap.memTotalBytes))
            HStack(spacing: 10) {
                ForEach(parts, id: \.name) { part in
                    HStack(spacing: 4) {
                        Circle().fill(part.color).frame(width: 6, height: 6)
                        Text("\(part.name) \(ByteFormatter.memory(from: part.bytes))")
                    }
                }
            }
            .font(.caption)
            .monospacedDigit()
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .minimumScaleFactor(0.75)
            .frame(height: 14)
        }
        .frame(height: 28)
    }
}
