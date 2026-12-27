import AppKit
import SwiftUI

extension NSWindow {
    /// Lets the page run under the toolbar, so the window reads as one plane. Older systems
    /// keep the standard title bar because nothing would separate titles from scrolled content.
    func applyMainWindowStyle() {
        toolbarStyle = .unified
        if #available(macOS 26, *) {
            titlebarAppearsTransparent = true
            titlebarSeparatorStyle = .none
        }
    }
}

struct MainWindowView: View {
    @Bindable var store: AppStore

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        NavigationSplitView {
            List(selection: $store.selectedSection) {
                Section {
                    ForEach(NavigationSection.allCases) { section in
                        navigationRow(section).tag(section)
                    }
                }
                Section("分析位置") {
                    ForEach(store.scanLocations) { location in
                        locationRow(location).selectionDisabled()
                    }
                }
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden)
            .safeAreaInset(edge: .bottom, spacing: 0) {
                Button { store.openSettings() } label: {
                    Label("设置", systemImage: "gearshape")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(18)
                .help("设置（⌘,）")
            }
            .navigationSplitViewColumnWidth(min: 184, ideal: 208, max: 250)
        } detail: {
            Group {
                switch store.selectedSection {
                case .dashboard: DashboardView(store: store)
                case .treemap: DiskTreemapView(store: store)
                case .cleaner: SmartCleanerView(store: store)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .pageCanvas()
            .overlay(alignment: .top) {
                if let toast = store.toast {
                    ToastView(
                        toast: toast,
                        onOpenTrash: { store.openTrash() },
                        onDismiss: { store.toast = nil }
                    )
                    .padding(.top, 12)
                    .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
            .animation(reduceMotion ? nil : .snappy, value: store.toast)
        }
        .frame(minWidth: 860, minHeight: 560)
    }

    // MARK: - Sidebar Rows

    /// Shows a spinner while the section is scanning.
    private func navigationRow(_ section: NavigationSection) -> some View {
        HStack(spacing: 6) {
            Label(section.rawValue, systemImage: section.icon)
            Spacer(minLength: 0)
            if (section == .treemap && store.scanProgress.isScanning) || (section == .cleaner && store.isScanningCaches) {
                ProgressView().controlSize(.small).accessibilityLabel("正在扫描")
            }
        }
    }

    /// Locations are shortcuts, not pages: neutral icons, tinted only while being analysed.
    private func locationRow(_ location: ScanLocation) -> some View {
        let isOpen = store.selectedSection == .treemap && store.scanTargetPath == location.path
            && (store.treemapResponse != nil || store.scanProgress.isScanning)
        let volume = store.hardwareInfo.volumes.first { $0.mount_point == location.path }
        return Button {
            store.analyze(location.path)
        } label: {
            HStack(spacing: 6) {
                Label {
                    Text(location.name)
                } icon: {
                    Image(systemName: location.icon)
                        .foregroundStyle(isOpen ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                }
                Spacer(minLength: 0)
                if let volume { trailingNote(ByteFormatter.string(from: volume.avail_bytes)) }
            }
            .lineLimit(1)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(volume.map { "分析 \($0.name)，剩余 \(ByteFormatter.string(from: $0.avail_bytes))" }
              ?? "分析 \(location.path.abbreviatedPath)")
        .accessibilityAddTraits(isOpen ? .isSelected : [])
    }

    private func trailingNote(_ text: String) -> some View {
        Text(text).font(.caption).monospacedDigit().foregroundStyle(.secondary).fixedSize()
    }
}
