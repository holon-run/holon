import AppKit

@MainActor
final class HolonMenuAppDelegate: NSObject, NSApplicationDelegate {
    private let startUpdater: () -> Void
    private let installStatusItem: () -> Void
    private let startStartupRecovery: (@MainActor () async -> Void)?
    private let stopStartupRecovery: () -> Void
    private var startupRecoveryTask: Task<Void, Never>?
    private var hasStartedStartupRecovery = false

    init(
        startUpdater: @escaping () -> Void,
        installStatusItem: @escaping () -> Void,
        startStartupRecovery: (@MainActor () async -> Void)? = nil,
        stopStartupRecovery: @escaping () -> Void = {}
    ) {
        self.startUpdater = startUpdater
        self.installStatusItem = installStatusItem
        self.startStartupRecovery = startStartupRecovery
        self.stopStartupRecovery = stopStartupRecovery
        super.init()
    }

    deinit {
        startupRecoveryTask?.cancel()
    }

    var hasActiveStartupRecoveryTask: Bool {
        startupRecoveryTask != nil
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        installStatusItem()
        startUpdater()
        guard !hasStartedStartupRecovery, startStartupRecovery != nil else { return }
        hasStartedStartupRecovery = true
        startupRecoveryTask = Task { [weak self] in
            await self?.runStartupRecovery()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        startupRecoveryTask?.cancel()
        startupRecoveryTask = nil
        stopStartupRecovery()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        // Reopening a menu-only app must not create a default window.
        false
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    private func runStartupRecovery() async {
        defer { startupRecoveryTask = nil }
        await startStartupRecovery?()
    }
}
