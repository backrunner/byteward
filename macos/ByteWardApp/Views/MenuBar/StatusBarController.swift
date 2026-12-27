import AppKit
import SwiftUI

/// Manages ByteWard's native macOS status bar item (`NSStatusItem`) and vibrancy popover (`NSPopover`).
@MainActor
final class StatusBarController: NSObject, NSPopoverDelegate {
    private let statusItem: NSStatusItem
    private let popover: NSPopover
    private let store: AppStore

    init(store: AppStore) {
        self.store = store
        self.statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.popover = NSPopover()
        super.init()

        popover.behavior = .transient
        popover.animates = true
        popover.delegate = self
        let hosting = NSHostingController(
            rootView: MenuBarPopoverView(
                store: store,
                closePopover: { [weak self] in self?.closePopover() }
            )
        )
        hosting.sizingOptions = [.preferredContentSize]
        popover.contentViewController = hosting

        if let button = statusItem.button {
            let icon = NSImage(
                systemSymbolName: "internaldrive.fill",
                accessibilityDescription: "ByteWard"
            )
            icon?.isTemplate = true
            button.image = icon
            button.imagePosition = .imageLeading
            button.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
            button.target = self
            button.action = #selector(togglePopover(_:))
        }

        store.onMenuBarNeedsUpdate = { [weak self] in
            self?.refreshButtonTitle()
        }
        refreshButtonTitle()
    }

    func refreshButtonTitle() {
        guard let button = statusItem.button else { return }
        let inline = store.menuBarInlineText
        if inline.isEmpty {
            button.title = ""
            button.imagePosition = .imageOnly
        } else {
            button.title = " " + inline
            button.imagePosition = .imageLeading
        }
    }

    @objc private func togglePopover(_ sender: AnyObject?) {
        if popover.isShown {
            closePopover()
        } else {
            showPopover()
        }
    }

    func showPopover() {
        guard let button = statusItem.button else { return }
        store.isPopoverVisible = true
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        popover.contentViewController?.view.window?.makeKey()
    }

    func closePopover() {
        if popover.isShown {
            popover.performClose(nil)
        }
        store.isPopoverVisible = false
    }

    nonisolated func popoverDidClose(_ notification: Notification) {
        Task { @MainActor in
            self.store.isPopoverVisible = false
        }
    }
}
