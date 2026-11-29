import Foundation
import XCTest
@testable import HolonMenu

@MainActor
final class HolonUpdaterTests: XCTestCase {
    func testOnlyConfiguredBundlesEnableUpdateChecks() async {
        let key = Data(repeating: 0x42, count: 32).base64EncodedString()
        XCTAssertTrue(HolonUpdater(info: [
            "SUFeedURL": "https://example.invalid/appcast.xml",
            "SUPublicEDKey": key,
        ]).isConfigured)

        for info: [String: Any] in [
            [:],
            ["SUFeedURL": "https://example.invalid/appcast.xml"],
            ["SUPublicEDKey": key],
            ["SUFeedURL": "https://example.invalid/appcast.xml", "SUPublicEDKey": "UNCONFIGURED"],
            ["SUFeedURL": "http://example.invalid/appcast.xml", "SUPublicEDKey": key],
        ] {
            let updater = HolonUpdater(info: info)
            XCTAssertFalse(updater.isConfigured)
            updater.start()
            updater.checkForUpdates()
        }
    }
}
