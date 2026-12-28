import AppKit
import SwiftUI

@main
struct ByteWardMain {
    static func main() {
        let app = NSApplication.shared
        let delegate = ByteWardAppDelegate()
        app.delegate = delegate
        app.run()
    }
}

@MainActor
final class ByteWardAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private var statusBarController: StatusBarController?
    private var mainWindow: NSWindow?
    private var settingsWindow: NSWindow?
    private let store = AppStore.shared

    func applicationDidFinishLaunching(_ notification: Notification) {
        setupMainMenu()

        // Initialize Menu Bar Tray Controller
        statusBarController = StatusBarController(store: store)

        store.onRequestOpenMainWindow = { [weak self] section in
            self?.showMainWindow(section: section)
        }
        store.onRequestOpenSettings = { [weak self] in
            self?.showSettingsWindow()
        }

        store.runningApplicationsChanged()
        for name in [NSWorkspace.didLaunchApplicationNotification, NSWorkspace.didTerminateApplicationNotification] {
            NSWorkspace.shared.notificationCenter.addObserver(
                self, selector: #selector(applicationsDidChange), name: name, object: nil
            )
        }

        // Keep the volume list current as disks come and go
        for name in [NSWorkspace.didMountNotification, NSWorkspace.didUnmountNotification] {
            NSWorkspace.shared.notificationCenter.addObserver(
                self, selector: #selector(volumesDidChange), name: name, object: nil
            )
        }

        // Open main window on launch unless launched with --tray-only or --capture-screenshots
        let args = ProcessInfo.processInfo.arguments
        if let idx = args.firstIndex(of: "--capture-screenshots"), idx + 1 < args.count {
            let outDir = args[idx + 1]
            NSApp.setActivationPolicy(.regular)
            Task { @MainActor in
                await ScreenshotCapturer.runCaptureSuite(outputDir: outDir, store: self.store)
            }
            return
        }

        if args.contains("--tray-only") {
            if store.hideDockWhenWindowClosed {
                NSApp.setActivationPolicy(.accessory)
            }
        } else {
            showMainWindow(section: .dashboard)
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag {
            showMainWindow(section: store.selectedSection)
        }
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // Keep running smoothly in the macOS Menu Bar Tray when the main window is closed!
        false
    }

    func showMainWindow(section: NavigationSection) {
        store.selectedSection = section
        NSApp.setActivationPolicy(.regular)

        if mainWindow == nil {
            let rootView = MainWindowView(store: store)
            let hosting = NSHostingController(rootView: rootView)
            let window = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 1080, height: 700),
                styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                backing: .buffered,
                defer: false
            )
            window.title = "ByteWard"
            window.applyMainWindowStyle()
            window.minSize = NSSize(width: 860, height: 560)
            window.contentViewController = hosting
            window.setContentSize(NSSize(width: 1080, height: 700)) // the controller shrinks it to fit
            window.delegate = self
            window.isReleasedWhenClosed = false
            window.center()
            window.setFrameAutosaveName("ByteWardMainWindow")
            self.mainWindow = window
        }

        store.isMainWindowVisible = true
        mainWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    func showSettingsWindow() {
        let window = settingsWindow ?? SettingsWindow.make(store: store)
        settingsWindow = window
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func applicationsDidChange() { store.runningApplicationsChanged() }

    @objc private func volumesDidChange() { store.refreshVolumes() }

    func windowWillClose(_ notification: Notification) {
        store.isMainWindowVisible = false
        if store.hideDockWhenWindowClosed {
            NSApp.setActivationPolicy(.accessory)
        }
    }

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        // Application Menu
        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        let appMenu = NSMenu()
        appMenuItem.submenu = appMenu

        appMenu.addItem(withTitle: "关于 ByteWard", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        let prefsItem = NSMenuItem(title: "设置…", action: #selector(openPreferencesAction), keyEquivalent: ",")
        prefsItem.target = self
        appMenu.addItem(prefsItem)
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "隐藏 ByteWard", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(withTitle: "退出 ByteWard", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        // Edit Menu (needed for copy/paste shortcuts in text fields)
        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: "编辑")
        editMenuItem.submenu = editMenu
        editMenu.addItem(withTitle: "撤销", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: "重做", action: Selector(("redo:")), keyEquivalent: "Z")
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "剪切", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "拷贝", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "粘贴", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "全选", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")

        // View Menu
        let viewMenuItem = NSMenuItem()
        mainMenu.addItem(viewMenuItem)
        let viewMenu = NSMenu(title: "视图")
        viewMenuItem.submenu = viewMenu

        let dashItem = NSMenuItem(title: NavigationSection.dashboard.rawValue, action: #selector(openDashboardAction), keyEquivalent: "1")
        dashItem.target = self
        viewMenu.addItem(dashItem)

        let treeItem = NSMenuItem(title: NavigationSection.treemap.rawValue, action: #selector(openTreemapAction), keyEquivalent: "2")
        treeItem.target = self
        viewMenu.addItem(treeItem)

        let cleanItem = NSMenuItem(title: NavigationSection.cleaner.rawValue, action: #selector(openCleanerAction), keyEquivalent: "3")
        cleanItem.target = self
        viewMenu.addItem(cleanItem)

        // Window Menu
        let winMenuItem = NSMenuItem()
        mainMenu.addItem(winMenuItem)
        let winMenu = NSMenu(title: "窗口")
        winMenuItem.submenu = winMenu
        winMenu.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        winMenu.addItem(withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")

        NSApp.mainMenu = mainMenu
    }

    @objc private func openDashboardAction() { showMainWindow(section: .dashboard) }
    @objc private func openTreemapAction() { showMainWindow(section: .treemap) }
    @objc private func openCleanerAction() { showMainWindow(section: .cleaner) }
    @objc private func openPreferencesAction() { showSettingsWindow() }
}
