import AppKit
import SwiftUI

/// Native toolbar-tab settings window (⌘,).
@MainActor
enum SettingsWindow {
    static func make(store: AppStore) -> NSWindow {
        let tabs = NSTabViewController()
        tabs.tabStyle = .toolbar
        tabs.addTabViewItem(tab("通用", icon: "gearshape", GeneralSettings(store: store)))
        tabs.addTabViewItem(tab("监测", icon: "chart.xyaxis.line", MonitorSettings(store: store)))
        tabs.addTabViewItem(tab("清理", icon: "sparkles", CleanerSettings(store: store)))

        let window = NSWindow(contentViewController: tabs)
        window.styleMask = [.titled, .closable]
        window.toolbarStyle = .preference
        window.isReleasedWhenClosed = false
        window.center()
        return window
    }

    private static func tab(_ title: String, icon: String, _ view: some View) -> NSTabViewItem {
        let hosting = NSHostingController(rootView: view)
        hosting.sizingOptions = .preferredContentSize
        hosting.title = title
        let item = NSTabViewItem(viewController: hosting)
        item.label = title
        item.image = NSImage(systemSymbolName: icon, accessibilityDescription: title)
        return item
    }
}

private extension View {
    func settingsForm() -> some View {
        formStyle(.grouped)
            .scrollDisabled(true)
            .frame(width: 480)
            .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - General

struct GeneralSettings: View {
    @Bindable var store: AppStore

    var body: some View {
        Form {
            Picker("刷新频率", selection: $store.refreshInterval) {
                Text("每秒").tag(1.0)
                Text("每 2 秒").tag(2.0)
                Text("每 5 秒").tag(5.0)
            }
            Toggle(isOn: $store.ecoBackgroundMode) {
                Text("后台省电")
                Text("窗口关闭时降低刷新频率")
            }
            Toggle(isOn: $store.hideDockWhenWindowClosed) {
                Text("关闭窗口后隐藏程序坞图标")
                Text("ByteWard 仍会留在菜单栏")
            }
        }
        .toggleStyle(.switch)
        .settingsForm()
    }
}

// MARK: - Monitoring

/// One row per metric: whether it is monitored, and whether it also shows in the menu bar.
struct MonitorSettings: View {
    @Bindable var store: AppStore

    var body: some View {
        Form {
            Section {
                LabeledContent("菜单栏预览") {
                    HStack(spacing: 5) {
                        Image(systemName: "internaldrive.fill")
                        Text(store.menuBarInlineText).monospacedDigit()
                    }
                }
            }

            Section {
                Grid(horizontalSpacing: 0, verticalSpacing: 12) {
                    GridRow {
                        Text("").frame(maxWidth: .infinity, alignment: .leading)
                        Text("监测").frame(width: 80)
                        Text("菜单栏").frame(width: 80)
                    }
                    .font(.callout)
                    .foregroundStyle(.secondary)

                    row(.disk, "磁盘", monitor: nil, menuBar: $store.menuBarShowDisk)
                    row(.cpu, "CPU", monitor: $store.enableCPU, menuBar: $store.menuBarShowCPU)
                    row(.memory, "内存", monitor: $store.enableMemory, menuBar: $store.menuBarShowMemory)
                    row(.gpu, "GPU", monitor: $store.enableGPU, menuBar: $store.menuBarShowGPU)
                    row(.temperature, "温度", monitor: $store.enableThermal, menuBar: $store.menuBarShowTemp)
                    row(.fan, "风扇", monitor: $store.enableFan, menuBar: $store.menuBarShowFan)
                    row(.network, "网络", monitor: $store.enableNetwork, menuBar: $store.menuBarShowNetwork)
                }
                .padding(.vertical, 4)
            } footer: {
                Text("关闭某项监测后，菜单栏也会隐藏这一项。")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            Section {
                Picker("菜单栏中的磁盘", selection: $store.menuBarDiskShowFreeBytes) {
                    Text("已用百分比").tag(false)
                    Text("剩余空间").tag(true)
                }
                .disabled(!store.menuBarShowDisk)
            }
        }
        .settingsForm()
    }

    private func row(_ kind: ActivityKind, _ title: String, monitor: Binding<Bool>?, menuBar: Binding<Bool>) -> some View {
        GridRow {
            HStack(spacing: 10) {
                Image(systemName: kind.symbol).foregroundStyle(kind.color).frame(width: 20)
                Text(title)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Toggle("监测\(title)", isOn: monitor ?? .constant(true))
                .disabled(monitor == nil)
            Toggle("在菜单栏显示\(title)", isOn: menuBar)
                .disabled(monitor?.wrappedValue == false)
        }
        .toggleStyle(.checkbox)
        .labelsHidden()
    }
}

// MARK: - Cleaner

struct CleanerSettings: View {
    @Bindable var store: AppStore
    @State private var showModelDetails = false

    var body: some View {
        Form {
            Section {
                if store.extraWorkspaceRoots.isEmpty {
                    Text("还没有添加文件夹").foregroundStyle(.secondary)
                }
                ForEach(store.extraWorkspaceRoots, id: \.self) { root in
                    HStack {
                        Label(root.abbreviatedPath, systemImage: "folder")
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        Button {
                            store.extraWorkspaceRoots.removeAll { $0 == root }
                        } label: {
                            Image(systemName: "minus.circle").foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .help("移除")
                        .accessibilityLabel("移除 \(root)")
                    }
                }
                Button("添加文件夹…", action: addWorkspace)
            } header: {
                Text("项目文件夹")
                Text("有匹配源码、至少 7 天未发现改动且通过检查的构建产物会默认勾选。可按需核对副本。依赖和虚拟环境需逐项确认。")
            }

            Section {
                Slider(value: $store.aiConfidenceThreshold, in: 0.50...0.95, step: 0.05) {
                    Text("建议清理的标准")
                } minimumValueLabel: {
                    Text("宽松").font(.callout).foregroundStyle(.secondary)
                } maximumValueLabel: {
                    Text("严格").font(.callout).foregroundStyle(.secondary)
                }

                DisclosureGroup("本地模型", isExpanded: $showModelDetails) {
                    if let bench = store.modelBenchmark {
                        DetailRow("模型", bench.model_id)
                        DetailRow("结构", bench.architecture)
                        DetailRow("批量推理均值", String(format: "%.2f µs", bench.avg_latency_us))
                        DetailRow("权重文件", String(format: "%.1f KiB", Double(bench.parameter_footprint_bytes) / 1024))
                        DetailRow("合成样本分类准确率", String(format: "%.1f%%", bench.validation_accuracy * 100))
                    } else {
                        ProgressView().controlSize(.small)
                    }
                }
                .onChange(of: showModelDetails) { _, isShown in
                    if isShown { store.runModelBenchmark() }
                }
            } header: {
                Text("空间建议")
                Text("空间分析的推荐分数门槛为 \(Int((store.aiConfidenceThreshold * 100).rounded()))%。分数用于排序，无法证明文件可以安全删除。")
            }
        }
        .settingsForm()
    }

    private func addWorkspace() {
        let panel = NSOpenPanel()
        panel.title = "添加项目文件夹"
        panel.prompt = "添加"
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        if panel.runModal() == .OK, let path = panel.url?.path, !store.extraWorkspaceRoots.contains(path) {
            store.extraWorkspaceRoots.append(path)
        }
    }
}
