import AppKit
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
}
