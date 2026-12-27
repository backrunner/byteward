import AppKit
import SwiftUI

/// Menu bar popover: a glance at space and load, and two ways to act.
struct MenuBarPopoverView: View {
    @Bindable var store: AppStore
    var closePopover: () -> Void

    private var snap: TelemetrySample { store.telemetry }

    private var mainVolumeName: String {
        store.hardwareInfo.volumes.first(where: { $0.mount_point == "/" })?.name ?? "Macintosh HD"
    }

    private var externalDrives: [VolumeInfo] {
        store.hardwareInfo.volumes.filter { !$0.is_internal && $0.total_bytes >= 512 * 1024 * 1024 }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 14) {
                mainVolume
                ForEach(externalDrives.prefix(2)) { drive in externalVolume(drive) }
            }
            .padding(16)

            Divider().padding(.horizontal, 16)

            VStack(spacing: 11) { metrics }
                .padding(16)

            Divider()

            footer
        }
        .frame(width: 326)
    }

    // MARK: - Volumes

    /// Free space on the startup disk is the reason to open this panel, so it leads.
    private var mainVolume: some View {
        let level = StatusLevel.disk(percent: snap.diskUsagePercent)
        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(mainVolumeName).fontWeight(.medium).lineLimit(1)
                Spacer()
                if level != .normal {
                    StatusChip(text: level == .critical ? "空间不足" : "空间偏低", color: level.color)
                }
            }
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Readout(ByteFormatter.string(from: snap.diskAvailBytes), size: 32)
                Text("可用").foregroundStyle(.secondary)
                Spacer()
                Text(String(format: "已用 %.0f%%", snap.diskUsagePercent))
                    .font(.callout).foregroundStyle(.secondary).monospacedDigit()
            }
            UsageBar(fraction: Double(snap.diskUsagePercent) / 100, level: level, height: 8)
        }
        .accessibilityElement(children: .combine)
    }

    private func externalVolume(_ drive: VolumeInfo) -> some View {
        let level = StatusLevel.disk(percent: drive.usage_percent)
        return VStack(spacing: 6) {
            HStack(spacing: 6) {
                Text(drive.name).lineLimit(1)
                if level != .normal {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(level.color)
                        .accessibilityLabel(level == .critical ? "空间不足" : "空间偏低")
                }
                Spacer()
                Text("\(ByteFormatter.string(from: drive.avail_bytes)) 可用")
                    .foregroundStyle(.secondary)
                    .fixedSize()
                    .monospacedDigit()
            }
            .font(.callout)
            UsageBar(fraction: Double(drive.usage_percent) / 100, level: level, height: 4)
        }
        .accessibilityElement(children: .combine)
    }

    // MARK: - Metrics

    @ViewBuilder
    private var metrics: some View {
        if store.enableCPU {
            metric(.cpu, "CPU", String(format: "%.0f%%", snap.cpuTotalPercent), store.cpuHistory, max: 100)
        }
        if store.enableMemory {
            metric(
                .memory, "内存", String(format: "%.0f%%", snap.memUsagePercent), store.memHistory, max: 100,
                level: .memory(pressure: snap.memPressureLevel)
            )
        }
        if store.enableGPU && snap.gpuAvailable {
            metric(.gpu, "GPU", String(format: "%.0f%%", snap.gpuDevicePercent), store.gpuHistory, max: 100)
        }
        if store.enableThermal && snap.thermalAvailable {
            metric(
                .temperature, "温度", String(format: "%.0f°C", snap.cpuTempCelsius), store.tempHistory, max: 110,
                level: .temperature(celsius: snap.cpuTempCelsius)
            )
        }
        if store.enableFan, let fan = snap.fans.first {
            metric(.fan, "风扇", fan.currentRPM <= 30 ? "停转" : "\(fan.currentRPM) 转/分",
                   store.fanHistory, max: fan.maxRPM > 0 ? Double(fan.maxRPM) : nil)
        }
        if store.enableNetwork {
            metric(.network, "网络", ByteFormatter.rateString(bytesPerSec: snap.netRxBytesPerSec), store.netRxHistory)
        }
        metric(
            .disk, "读写",
            ByteFormatter.rateString(bytesPerSec: snap.diskReadBytesPerSec + snap.diskWriteBytesPerSec),
            zip(store.diskReadHistory, store.diskWriteHistory).map(+)
        )
    }

    private func metric(
        _ kind: ActivityKind, _ title: String,
        _ value: String,
        _ history: [Double] = [],
        max: Double? = nil,
        level: StatusLevel = .normal
    ) -> some View {
        let tint = level == .normal ? kind.color : level.color
        return HStack(spacing: 9) {
            Image(systemName: level == .normal ? kind.symbol : "exclamationmark.triangle.fill")
                .foregroundStyle(tint)
                .frame(width: 18)
            Text(title)
                .frame(width: 36, alignment: .leading)
            SparklineView(values: history, maxValue: max, tint: tint, compact: true)
                .frame(height: 18)
            Text(value)
                .font(.system(.body, design: .rounded, weight: .medium))
                .monospacedDigit()
                .frame(width: 90, alignment: .trailing)
        }
        .accessibilityElement(children: .combine)
    }

    // MARK: - Footer

    private var footer: some View {
        HStack(spacing: 8) {
            Button("打开 ByteWard") { open(.dashboard) }
                .buttonStyle(.borderedProminent)
            Button("分析") { open(.treemap) }
            Button("清理") { open(.cleaner) }
            Spacer()
            Menu {
                Button("设置…") {
                    closePopover()
                    store.openSettings()
                }
                Divider()
                Button("退出 ByteWard") { NSApplication.shared.terminate(nil) }
            } label: {
                Image(systemName: "ellipsis.circle").font(.title3)
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .accessibilityLabel("更多")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    private func open(_ section: NavigationSection) {
        closePopover()
        store.openMainWindow(section: section)
    }
}
