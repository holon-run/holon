import AppKit
import SwiftUI
import XCTest
@testable import HolonMenu

@MainActor
final class HolonMenuAppDelegateTests: XCTestCase {
    func testLaunchInstallsMenuAndStartsUpdaterWithoutCreatingAWindow() async {
        let application = NSApplication.shared
        let previousPolicy = application.activationPolicy()
        defer { application.setActivationPolicy(previousPolicy) }
        let windows = application.windows
        var launchActions: [String] = []
        let delegate = HolonMenuAppDelegate(startUpdater: { launchActions.append("updater") }) {
            launchActions.append("menu")
        }

        delegate.applicationDidFinishLaunching(
            Notification(name: NSApplication.didFinishLaunchingNotification, object: application)
        )

        XCTAssertEqual(launchActions, ["menu", "updater"])
        XCTAssertEqual(application.activationPolicy(), .accessory)
        XCTAssertEqual(application.windows, windows)
    }

    func testReopenDoesNotCreateAWindowOrReinstallMenu() async {
        let application = NSApplication.shared
        let windows = application.windows
        var installations = 0
        let delegate = HolonMenuAppDelegate(startUpdater: { XCTFail("Reopen must not start the updater") }) {
            installations += 1
        }

        XCTAssertFalse(delegate.applicationShouldHandleReopen(application, hasVisibleWindows: false))
        XCTAssertFalse(delegate.applicationShouldHandleReopen(application, hasVisibleWindows: true))
        XCTAssertEqual(installations, 0)
        XCTAssertEqual(application.windows, windows)
    }

    func testClosingLastWindowDoesNotTerminateMenuApp() async {
        let delegate = HolonMenuAppDelegate(startUpdater: {}) {}

        XCTAssertFalse(delegate.applicationShouldTerminateAfterLastWindowClosed(NSApplication.shared))
    }

    func testLaunchRecoversStaleDaemonWithoutOpeningPopoverAndPopoverReusesViewModel() async throws {
        let application = NSApplication.shared
        let previousPolicy = application.activationPolicy()
        defer { application.setActivationPolicy(previousPolicy) }

        let client = FakeHolonClient(
            currentStatus: HolonDaemonStatus(
                ok: true,
                state: .stale,
                healthy: false,
                homeDir: "/Users/holon/.holon",
                socketPath: "/tmp/holon.sock",
                httpAddr: "127.0.0.1:7878",
                webUrl: "http://127.0.0.1:7878",
                productVersion: "test",
                controlProtocolVersion: 1,
                lifecycleOwner: "standalone",
                executablePath: "/Applications/Holon.app/Contents/Resources/bin/holon",
                desiredRunning: true,
                pid: 42,
                controlConnectivity: false,
                runtimeConfigFingerprint: nil,
                configFingerprintMatch: nil,
                message: "stale daemon state detected"
            )
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(retryDelays: [.milliseconds(10)]),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        let statusController = HolonMenuStatusController()
        let updater = HolonUpdater()
        let delegate = HolonMenuAppDelegate(
            startUpdater: {},
            installStatusItem: {},
            startStartupRecovery: { await viewModel.bootstrap() },
            stopStartupRecovery: { viewModel.stopLifecycleTasks() }
        )
        defer {
            delegate.applicationWillTerminate(
                Notification(name: NSApplication.willTerminateNotification, object: application)
            )
        }

        delegate.applicationDidFinishLaunching(
            Notification(name: NSApplication.didFinishLaunchingNotification, object: application)
        )

        for _ in 0..<100 {
            if viewModel.status?.state == .running && viewModel.status?.healthy == true {
                break
            }
            try await Task.sleep(for: .milliseconds(10))
        }

        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertEqual(viewModel.status?.healthy, true)
        XCTAssertNil(viewModel.lastError)
        let commandsBeforePopover = await client.recordedCommands()
        XCTAssertEqual(commandsBeforePopover.filter { $0 == .start }.count, 1)

        // Mounting the popover content later reuses the same view model without
        // triggering a second bootstrap or duplicate start.
        let hosting = statusController.makePopoverContentViewController(
            viewModel: viewModel,
            updater: updater
        )
        XCTAssertTrue(hosting.rootView.viewModel === viewModel)
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 320),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        window.contentViewController = hosting
        defer { window.close() }
        window.orderFront(nil)
        hosting.view.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(30))

        let commandsAfterPopover = await client.recordedCommands()
        XCTAssertEqual(commandsAfterPopover.filter { $0 == .start }.count, 1)
    }

    func testApplicationTerminationCancelsInFlightStartupRecovery() async throws {
        let application = NSApplication.shared
        let previousPolicy = application.activationPolicy()
        defer { application.setActivationPolicy(previousPolicy) }

        let client = FakeHolonClient(
            currentStatus: HolonDaemonStatus(
                ok: true,
                state: .stale,
                healthy: false,
                homeDir: "/Users/holon/.holon",
                socketPath: "/tmp/holon.sock",
                httpAddr: "127.0.0.1:7878",
                webUrl: "http://127.0.0.1:7878",
                productVersion: "test",
                controlProtocolVersion: 1,
                lifecycleOwner: "standalone",
                executablePath: "/Applications/Holon.app/Contents/Resources/bin/holon",
                desiredRunning: true,
                pid: 42,
                controlConnectivity: false,
                runtimeConfigFingerprint: nil,
                configFingerprintMatch: nil,
                message: "stale daemon state detected"
            ),
            startError: HolonCLIError.commandFailed(
                code: "daemon_start_failed",
                message: "transient start failure",
                retryable: true
            )
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(retryDelays: [.seconds(60)]),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        let delegate = HolonMenuAppDelegate(
            startUpdater: {},
            installStatusItem: {},
            startStartupRecovery: { await viewModel.bootstrap() },
            stopStartupRecovery: { viewModel.stopLifecycleTasks() }
        )

        delegate.applicationDidFinishLaunching(
            Notification(name: NSApplication.didFinishLaunchingNotification, object: application)
        )

        for _ in 0..<100 {
            let commands = await client.recordedCommands()
            if commands.contains(.start) && viewModel.isBootstrapping {
                break
            }
            try await Task.sleep(for: .milliseconds(10))
        }

        XCTAssertTrue(delegate.hasActiveStartupRecoveryTask)
        XCTAssertTrue(viewModel.isBootstrapping)

        delegate.applicationWillTerminate(
            Notification(name: NSApplication.willTerminateNotification, object: application)
        )
        try await Task.sleep(for: .milliseconds(20))

        XCTAssertFalse(delegate.hasActiveStartupRecoveryTask)
        XCTAssertFalse(viewModel.isBootstrapping)
        XCTAssertFalse(viewModel.isPolling)
        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
    }
}
