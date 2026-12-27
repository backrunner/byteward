import AppKit
import SwiftUI
import ScreenCaptureKit

/// Renders every screen to PNG (`--capture-screenshots <dir>`), in light and dark. Never deletes anything.
/// Add `--only overview,space,cleaner,panels` to capture some of them. Run one process at a time:
/// ScreenCaptureKit drops the connection when several copies of the app capture at once.
@MainActor
enum ScreenshotCapturer {
    nonisolated private static let windowSize = CGSize(width: 1080, height: 700)

    static func runCaptureSuite(outputDir: String, store: AppStore) async {
        let args = ProcessInfo.processInfo.arguments
        let only = args.firstIndex(of: "--only").flatMap { $0 + 1 < args.count ? args[$0 + 1] : nil }
        let parts = Set((only ?? "overview,space,cleaner,panels").split(separator: ",").map(String.init))
        let fm = FileManager.default
        try? fm.createDirectory(atPath: outputDir, withIntermediateDirectories: true)

        store.isMainWindowVisible = true
        store.isPopoverVisible = true

        // Collect live samples so the sparklines have some history
        for _ in 0..<30 {
            await pause(0.1)
            store.triggerImmediatePoll()
        }

        if parts.contains("overview") { await captureOverview(outputDir, store) }
        if parts.contains("space") { await captureSpace(outputDir, store) }
        if parts.contains("cleaner") { await captureCleaner(outputDir, store) }
        if parts.contains("panels") { await capturePanels(outputDir, store) }

        NSApplication.shared.terminate(nil)
    }

    private static func captureOverview(_ outputDir: String, _ store: AppStore) async {
        store.selectedSection = .dashboard
        await captureMain(store, .aqua, "\(outputDir)/02_overview_initial.png")
        await captureMain(store, .darkAqua, "\(outputDir)/02_overview_compact.png", size: CGSize(width: 860, height: 560))
    }

    private static func captureSpace(_ outputDir: String, _ store: AppStore) async {
        let fm = FileManager.default
        store.selectedSection = .treemap
        await captureMain(store, .aqua, "\(outputDir)/03_space_empty.png")

        store.startScan(path: "\(fm.homeDirectoryForCurrentUser.path)/Library/Caches")
        await wait(upTo: 30) { !store.scanProgress.isScanning && store.treemapResponse != nil }
        await captureMain(store, .darkAqua, "\(outputDir)/03_space.png")
        store.selectedTile = store.treemapResponse?.tiles.first(where: { $0.isCheckable })
        for tile in store.recommendedTiles.prefix(2) { store.toggleChecked(tile) }
        await captureMain(store, .aqua, "\(outputDir)/03_space_selected.png")
        store.treemapColorMode = .category
        await captureMain(store, .darkAqua, "\(outputDir)/03_space_compact.png", size: CGSize(width: 860, height: 560))
        store.treemapColorMode = .aiScore
        store.checkedTreemapItems.removeAll()
        if let folder = store.treemapResponse?.tiles.first(where: { $0.canOpen }) {
            store.drillDown(to: folder)
            await wait(upTo: 5) { store.treemapResponse?.focus_node_id == folder.node_id }
            await captureMain(store, .darkAqua, "\(outputDir)/03_space_folder.png")
        }
    }

    private static func captureCleaner(_ outputDir: String, _ store: AppStore) async {
        store.selectedSection = .cleaner
        store.runCacheRulesScan()
        await captureMain(store, .aqua, "\(outputDir)/04_cleaner_scanning.png")
        await wait(upTo: 180) { !store.isScanningCaches }
        await captureMain(store, .aqua, "\(outputDir)/04_cleaner.png")
        await captureMain(store, .darkAqua, "\(outputDir)/04_cleaner_dark.png")
        await captureMain(store, .aqua, "\(outputDir)/04_cleaner_scrolled.png", scrolledBy: 260)
        await captureMain(store, .darkAqua, "\(outputDir)/04_cleaner_compact.png", size: CGSize(width: 860, height: 560))
        store.cleanerSearchQuery = "node_modules"
        await captureMain(store, .aqua, "\(outputDir)/04_cleaner_search.png")
        store.cleanerSearchQuery = ""

        // The overview shows what can be cleaned once a scan has finished.
        store.selectedSection = .dashboard
        await captureMain(store, .aqua, "\(outputDir)/02_overview.png")
        await captureMain(store, .darkAqua, "\(outputDir)/02_overview_dark.png")
    }

    private static func capturePanels(_ outputDir: String, _ store: AppStore) async {
        for (name, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
            await capturePanel(MenuBarPopoverView(store: store, closePopover: {}), appearance, "\(outputDir)/01_menubar_\(name).png")
        }

        let rate = { ByteFormatter.rateString(bytesPerSec: $0) }
        await capturePanel(
            MetricDetail(kind: .network, title: "网络", history: store.netRxHistory, secondary: store.netTxHistory,
                         label: { "下载 \(rate(store.netRxHistory[$0]))，上传 \(rate(store.netTxHistory[$0]))" }) {
                DetailRow("下载", rate(store.telemetry.netRxBytesPerSec), key: ActivityKind.network.color)
                DetailRow("上传", rate(store.telemetry.netTxBytesPerSec), key: DS.secondaryLine)
            }, .darkAqua, "\(outputDir)/02_metric_detail.png")

        let settings = SettingsWindow.make(store: store)
        NSApp.appearance = NSAppearance(named: .aqua)
        settings.appearance = NSApp.appearance
        settings.makeKeyAndOrderFront(nil)
        for (index, name) in ["general", "monitor", "cleaner"].enumerated() {
            (settings.contentViewController as? NSTabViewController)?.selectedTabViewItemIndex = index
            await pause(0.8)
            await write(settings, to: "\(outputDir)/05_settings_\(name).png")
        }
        settings.close()
    }

    private static func pause(_ seconds: Double) async {
        try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
    }

    private static func wait(upTo seconds: Double, until done: () -> Bool) async {
        let deadline = Date().addingTimeInterval(seconds)
        while !done() && Date() < deadline { await pause(0.05) }
    }

    private static func captureMain(_ store: AppStore, _ appearance: NSAppearance.Name, _ path: String, size: CGSize = windowSize, scrolledBy offset: CGFloat = 0) async {
        let window = NSWindow(
            contentRect: NSRect(origin: NSPoint(x: 120, y: 120), size: size),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        NSApp.appearance = NSAppearance(named: appearance)
        window.appearance = NSApp.appearance
        window.applyMainWindowStyle()
        window.contentViewController = NSHostingController(rootView: MainWindowView(store: store))
        window.setContentSize(size)
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        await pause(1.0)
        if offset > 0, let scroll = window.contentView.flatMap(tallestScrollView) {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: offset - scroll.contentInsets.top))
            scroll.reflectScrolledClipView(scroll.contentView)
            await pause(0.4)
        }
        await write(window, to: path)
        window.close()
    }

    /// The page itself, as opposed to the sidebar or a horizontal strip.
    private static func tallestScrollView(in view: NSView) -> NSScrollView? {
        var found: [NSScrollView] = []
        func visit(_ view: NSView) {
            if let scroll = view as? NSScrollView { found.append(scroll) }
            view.subviews.forEach(visit)
        }
        visit(view)
        return found.max { ($0.documentView?.frame.height ?? 0) < ($1.documentView?.frame.height ?? 0) }
    }

    private static func capturePanel(_ view: some View, _ appearance: NSAppearance.Name, _ path: String) async {
        let hosting = NSHostingView(rootView: view.background(Color(nsColor: .windowBackgroundColor)))
        let window = NSWindow(
            contentRect: NSRect(origin: NSPoint(x: 160, y: 160), size: hosting.fittingSize),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        NSApp.appearance = NSAppearance(named: appearance)
        window.appearance = NSApp.appearance
        window.contentView = hosting
        window.makeKeyAndOrderFront(nil)
        await pause(0.5)
        await write(window, to: path)
        window.close()
    }

    private static func write(_ window: NSWindow, to path: String) async {
        // cacheDisplay misses the compositor's glass and vibrancy layers.
        // Capture only our own window when screen recording is already permitted.
        if CGPreflightScreenCaptureAccess(),
           let content = try? await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true),
           let target = content.windows.first(where: { $0.windowID == window.windowNumber }) {
            let filter = SCContentFilter(desktopIndependentWindow: target)
            let config = SCStreamConfiguration()
            config.width = Int(window.frame.width * window.backingScaleFactor)
            config.height = Int(window.frame.height * window.backingScaleFactor)
            config.showsCursor = false
            config.ignoreShadowsSingleWindow = true
            if let image = try? await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) {
                let rep = NSBitmapImageRep(cgImage: image)
                try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
                return
            }
        }
        guard let view = window.contentView?.superview, let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
    }
}
