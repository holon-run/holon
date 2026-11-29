import Foundation
import Sparkle

private final class InstallHandler: @unchecked Sendable {
    private let handler: () -> Void

    init(_ handler: @escaping () -> Void) {
        self.handler = handler
    }

    func invoke() {
        handler()
    }
}

@MainActor
final class HolonUpdater: NSObject, SPUUpdaterDelegate {
    let isConfigured: Bool
    private var controller: SPUStandardUpdaterController?

    init(info: [String: Any] = Bundle.main.infoDictionary ?? [:]) {
        let feed = (info["SUFeedURL"] as? String).flatMap { URLComponents(string: $0) }
        let key = (info["SUPublicEDKey"] as? String).flatMap { Data(base64Encoded: $0) }
        isConfigured = feed?.scheme == "https" && feed?.host?.isEmpty == false && key?.count == 32
        super.init()
    }

    func start() {
        guard isConfigured, controller == nil else { return }
        let controller = SPUStandardUpdaterController(
            startingUpdater: false,
            updaterDelegate: self,
            userDriverDelegate: nil
        )
        self.controller = controller
        controller.startUpdater()
    }

    func checkForUpdates() {
        controller?.checkForUpdates(nil)
    }

    nonisolated func updater(
        _ updater: SPUUpdater,
        shouldPostponeRelaunchForUpdate item: SUAppcastItem,
        untilInvokingBlock installHandler: @escaping () -> Void
    ) -> Bool {
        let continuation = InstallHandler(installHandler)
        DispatchQueue.global(qos: .userInitiated).async {
            if let executable = try? HolonBinaryLocator.resolve() {
                let process = Process()
                process.executableURL = executable
                process.arguments = ["daemon", "prepare-update"]
                process.standardOutput = FileHandle.nullDevice
                process.standardError = FileHandle.nullDevice
                try? process.run()
                process.waitUntilExit()
            }
            continuation.invoke()
        }
        return true
    }
}
