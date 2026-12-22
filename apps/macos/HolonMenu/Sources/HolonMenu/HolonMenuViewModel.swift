import AppKit
import Foundation
import SwiftUI
import Darwin

protocol MenuURLOpening {
    func open(_ url: URL)
}

struct SystemMenuURLOpener: MenuURLOpening {
    func open(_ url: URL) {
        NSWorkspace.shared.open(url)
    }
}

struct HolonStartupRecoveryPolicy: Equatable, Sendable {
    var retryDelays: [Duration]

    static let `default` = HolonStartupRecoveryPolicy(
        retryDelays: [
            .seconds(1),
            .seconds(2),
            .seconds(4),
            .seconds(8),
            .seconds(15),
        ]
    )
}

@MainActor
final class HolonMenuViewModel: ObservableObject {
    @Published private(set) var status: HolonDaemonStatus?
    @Published private(set) var isPolling = false
    @Published private(set) var activeOperation: String?
    @Published private(set) var tailscaleStatus: HolonTailscaleStatus?
    @Published private(set) var tailscaleProbeError: String?
    @Published private(set) var tailscaleOperationError: String?
    var tailscaleError: String? { tailscaleOperationError ?? tailscaleProbeError }
    @Published private(set) var lanURL: URL?
    @Published private(set) var lanError: String?
    @Published private(set) var pairingURL: URL?
    @Published private(set) var pairingError: String?
    @Published private(set) var statusError: String?
    @Published var customPairingOrigin = "" {
        didSet { if oldValue != customPairingOrigin { hidePairingCode() } }
    }
    @Published var preferLANPairing = false {
        didSet { if oldValue != preferLANPairing { hidePairingCode() } }
    }
    @Published var showTailscaleServeConfirmation = false
    @Published var showLANConfirmation = false
    @Published var launchAtLoginEnabled = false
    @Published var lastError: String?
    @Published var controlTokenFilePath = ""
    @Published private(set) var controlTokenFileMessage: String?
    @Published private(set) var controlTokenFileError: String?
    @Published var commandLineToolMessage: String?

    private let client: any HolonDesiredStateClient
    private let opener: MenuURLOpening
    private let pairingLifetime: Duration
    private let startupRecoveryPolicy: HolonStartupRecoveryPolicy
    private let pollingIntervalNanoseconds: UInt64
    private var bootstrapTask: Task<Void, Never>?
    private var bootstrapGeneration: UInt64 = 0
    private var bootstrapWaiters: Set<UInt64> = []
    private var nextBootstrapWaiterID: UInt64 = 0
    private var hasCompletedBootstrap = false
    private var lifecycleStopped = false
    private var pollingTask: Task<Void, Never>?
    private var pairingExpiryTask: Task<Void, Never>?
    private var pairingRevision: UInt64 = 0
    private var lastErrorSource: LastErrorSource?

    private enum LastErrorSource {
        case start
        case stop
        case restart
        case logs
        case launchAtLogin
        case commandLineTool
    }

    private enum StartupReconciliationOutcome {
        case done
        case retry
    }

    private static let nonRetryableRecoveryCodes: Set<String> = [
        "daemon_socket_occupied",
        "daemon_foreign_runtime",
        "daemon_identity_mismatch",
        "daemon_contract_incompatible",
        "daemon_running",
        "missing_daemon_authentication",
        "invalid_serve_options",
        "invalid_legacy_daemon_metadata",
        "unsupported_platform",
    ]

    init(
        client: some HolonDesiredStateClient,
        opener: some MenuURLOpening = SystemMenuURLOpener(),
        pairingLifetime: Duration = .seconds(120),
        startupRecoveryPolicy: HolonStartupRecoveryPolicy = .default,
        pollingIntervalNanoseconds: UInt64 = 3_000_000_000
    ) {
        self.client = client
        self.opener = opener
        self.pairingLifetime = pairingLifetime
        self.startupRecoveryPolicy = startupRecoveryPolicy
        self.pollingIntervalNanoseconds = pollingIntervalNanoseconds
    }

    deinit {
        bootstrapTask?.cancel()
        pollingTask?.cancel()
        pairingExpiryTask?.cancel()
    }

    var isBootstrapping: Bool {
        bootstrapTask != nil
    }

    func bootstrap() async {
        guard !Task.isCancelled, !lifecycleStopped else { return }
        if hasCompletedBootstrap { return }

        let task: Task<Void, Never>
        if let existing = bootstrapTask {
            task = existing
        } else {
            bootstrapGeneration &+= 1
            let generation = bootstrapGeneration
            let created: Task<Void, Never> = Task { [weak self] in
                guard let self else { return }
                await self.runStartupReconciliation(generation: generation)
            }
            bootstrapTask = created
            task = created
        }

        nextBootstrapWaiterID &+= 1
        let waiterID = nextBootstrapWaiterID
        bootstrapWaiters.insert(waiterID)
        defer {
            bootstrapWaiters.remove(waiterID)
        }

        await withTaskCancellationHandler {
            await task.value
        } onCancel: {
            Task { @MainActor [weak self] in
                self?.cancelBootstrapWaiter(waiterID)
            }
        }

        guard !Task.isCancelled, !lifecycleStopped, hasCompletedBootstrap, !isPolling else { return }
        startPolling(intervalNanoseconds: pollingIntervalNanoseconds)
    }

    func refresh() async {
        _ = await refreshReturningStatusError()
    }

    private func refreshReturningStatusError() async -> Error? {
        let previousStatus = status
        let previousConnection = connectionURL
        let previousNetwork = tailscaleStatus
        let previousLAN = lanURL
        var probeErrors: [String] = []
        var statusProbeError: Error?
        do {
            status = try await client.status()
        } catch {
            status = nil
            statusProbeError = error
            probeErrors.append(error.localizedDescription)
        }
        if status?.controlConnectivity == true {
            do {
                tailscaleStatus = try await client.tailscaleStatus()
                tailscaleProbeError = nil
            } catch {
                tailscaleStatus = nil
                tailscaleProbeError = error.localizedDescription
            }
        } else {
            // Tailscale Serve control lives behind the daemon control surface.
            // Probing it while the daemon is stopped only reports connection errors.
            tailscaleStatus = nil
            tailscaleProbeError = nil
        }
        if tailscaleStatus?.canEnableServe != true {
            showTailscaleServeConfirmation = false
        }
        if status != nil {
            do {
                lanURL = try await client.lanURL()
            } catch {
                lanURL = nil
                lanError = error.localizedDescription
            }
        } else {
            // The LAN address lookup also needs the daemon status; repeating it
            // after a failed probe only duplicates the connection error, while
            // an unresolved LAN operation error stays visible until retried.
            lanURL = nil
        }
        if previousStatus?.pid != status?.pid || previousStatus?.httpAddr != status?.httpAddr
            || previousStatus?.state != status?.state || previousConnection != connectionURL
            || previousNetwork != tailscaleStatus || previousLAN != lanURL {
            hidePairingCode()
        }
        do {
            launchAtLoginEnabled = try await client.launchAtLoginEnabled()
        } catch {
            probeErrors.append(error.localizedDescription)
        }
        statusError = probeErrors.isEmpty ? nil : probeErrors.joined(separator: "\n")
        return statusProbeError
    }

    func start() async {
        await runOperation(source: .start) { try await self.client.start() }
    }

    func stop() async {
        await runOperation(source: .stop) { try await self.client.stop() }
    }

    func restart() async {
        await runOperation(source: .restart) { try await self.client.restart() }
    }

    func requestTailscaleServe() {
        showTailscaleServeConfirmation = tailscaleStatus?.canEnableServe == true
    }

    func requestLANAccess() {
        showLANConfirmation = true
    }

    func enableLAN() async {
        hidePairingCode()
        showLANConfirmation = false
        lanError = nil
        activeOperation = L10n.text("Enabling LAN access…")
        defer { activeOperation = nil }
        do {
            lanURL = try await client.enableLAN()
            status = try await client.status()
        } catch {
            lanError = error.localizedDescription
        }
    }

    func disableLAN() async {
        hidePairingCode()
        lanError = nil
        activeOperation = L10n.text("Disabling LAN access…")
        defer { activeOperation = nil }
        do {
            status = try await client.disableLAN()
            lanURL = nil
        } catch {
            lanError = error.localizedDescription
        }
    }

    func enableTailscaleServe() async {
        showTailscaleServeConfirmation = false
        guard tailscaleStatus?.canEnableServe == true, activeOperation == nil else { return }
        hidePairingCode()
        tailscaleOperationError = nil
        activeOperation = L10n.text("Updating Tailscale…")
        defer { activeOperation = nil }
        do {
            tailscaleStatus = try await client.enableTailscaleServe()
        } catch {
            tailscaleOperationError = error.localizedDescription
        }
    }

    func disableTailscaleServe() async {
        hidePairingCode()
        tailscaleOperationError = nil
        activeOperation = L10n.text("Updating Tailscale…")
        defer { activeOperation = nil }
        do {
            tailscaleStatus = try await client.disableTailscaleServe()
        } catch {
            tailscaleOperationError = error.localizedDescription
        }
    }

    func openWeb() async {
        pairingError = nil
        do {
            let url = try await client.authenticatedWebURL()
            opener.open(url)
        } catch {
            pairingError = error.localizedDescription
        }
    }

    func showPairingCode() async {
        await refresh()
        guard let destination = connectionURL else { return }
        let revision = pairingRevision
        pairingError = nil
        do {
            let url = try await client.pairingURL(for: destination)
            guard destination == connectionURL, revision == pairingRevision else { return }
            pairingExpiryTask?.cancel()
            pairingURL = url
            let lifetime = pairingLifetime
            pairingExpiryTask = Task { [weak self] in
                try? await Task.sleep(for: lifetime)
                guard !Task.isCancelled else { return }
                self?.pairingURL = nil
            }
        } catch {
            pairingError = error.localizedDescription
        }
    }

    func hidePairingCode() {
        pairingRevision &+= 1
        pairingExpiryTask?.cancel()
        pairingURL = nil
    }

    func openLogs() async {
        do {
            let url = try await client.logsURL()
            opener.open(url)
        } catch {
            setLastError(error.localizedDescription, source: .logs)
        }
    }

    func setLaunchAtLogin(_ enabled: Bool) async {
        do {
            try await client.setLaunchAtLoginEnabled(enabled)
            launchAtLoginEnabled = try await client.launchAtLoginEnabled()
            clearLastError(source: .launchAtLogin)
        } catch {
            setLastError(error.localizedDescription, source: .launchAtLogin)
        }
    }

    func installCommandLineTool() async {
        do {
            let destination = try await client.installCommandLineTool()
            commandLineToolMessage =
                L10n.format("Installed at %@. Add ~/.local/bin to PATH if needed.", destination.path)
            clearLastError(source: .commandLineTool)
        } catch {
            setLastError(error.localizedDescription, source: .commandLineTool)
        }
    }

    func saveControlTokenFilePath() async {
        controlTokenFileMessage = nil
        controlTokenFileError = nil
        do {
            try await client.setControlTokenFilePath(controlTokenFilePath)
            let cleared = controlTokenFilePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            controlTokenFileMessage = cleared
                ? L10n.text("Cleared the saved control token file approval.")
                : L10n.text("Saved. This daemon will use the token file at the next start or restart.")
        } catch {
            controlTokenFileError = error.localizedDescription
        }
    }

    func loadControlTokenFilePath() async {
        do {
            controlTokenFilePath = try await client.controlTokenFilePath() ?? ""
            controlTokenFileError = nil
        } catch {
            controlTokenFileError = error.localizedDescription
        }
    }

    func startPolling(intervalNanoseconds: UInt64 = 3_000_000_000) {
        pollingTask?.cancel()
        isPolling = true
        pollingTask = Task { [weak self] in
            guard let self else { return }
            while !Task.isCancelled {
                await self.refresh()
                try? await Task.sleep(nanoseconds: intervalNanoseconds)
            }
        }
    }

    func stopPolling() {
        pollingTask?.cancel()
        pollingTask = nil
        isPolling = false
    }

    func stopLifecycleTasks() {
        lifecycleStopped = true
        bootstrapWaiters.removeAll()
        bootstrapTask?.cancel()
        bootstrapTask = nil
        stopPolling()
        pairingExpiryTask?.cancel()
        pairingExpiryTask = nil
    }

    var stateTitle: String {
        status?.state.title ?? L10n.text("Unknown")
    }

    var statusMessage: String {
        status.map { L10n.text($0.message) } ?? L10n.text("Waiting for Holon status.")
    }

    var isDaemonControlAvailable: Bool {
        status?.controlConnectivity == true
    }

    var tailscaleTitle: String {
        if let tailscaleStatus { return tailscaleStatus.title }
        return isDaemonControlAvailable
            ? L10n.text("Checking…")
            : L10n.text("Waiting for Holon to start")
    }

    var tailscaleMessage: String {
        if let tailscaleStatus { return L10n.text(tailscaleStatus.message) }
        return isDaemonControlAvailable
            ? L10n.text("Checking Tailscale status.")
            : L10n.text("Tailscale status is available after the Holon daemon starts.")
    }

    var webAddressText: String {
        lanURL?.absoluteString ?? status?.webUrl ?? status?.httpAddr ?? L10n.text("No web endpoint yet.")
    }

    var lanStateTitle: String {
        if lanURL != nil { return L10n.text("LAN access is on") }
        guard let address = status?.httpAddr else { return L10n.text("LAN state unknown") }
        if address.hasPrefix("127.0.0.1:") || address.hasPrefix("[::1]:") {
            return L10n.text("LAN access is off")
        }
        return L10n.format("Listener: %@ — LAN access unknown", address)
    }

    var connectionURL: URL? {
        if !customPairingOrigin.isEmpty {
            guard let url = URL(string: customPairingOrigin),
                  ["http", "https"].contains(url.scheme ?? ""),
                  let host = url.host?.lowercased(),
                  !["localhost", "localhost.", "0.0.0.0", "::1", "[::1]", "[::]", "::"].contains(host),
                  !host.trimmingCharacters(in: CharacterSet(charactersIn: ".")).hasSuffix(".localhost"),
                  !Self.isMappedLoopbackOrUnspecified(host),
                  !host.hasPrefix("127."),
                  url.user == nil, url.password == nil, url.path.isEmpty,
                  url.query == nil, url.fragment == nil else { return nil }
            return url
        }
        return preferLANPairing ? lanURL : tailscaleStatus?.pairingOrigin ?? lanURL
    }

    private static func isMappedLoopbackOrUnspecified(_ host: String) -> Bool {
        let address = host.trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        var ipv6 = in6_addr()
        guard inet_pton(AF_INET6, address, &ipv6) == 1 else { return false }
        return withUnsafeBytes(of: ipv6) { bytes in
            guard bytes.prefix(10).allSatisfy({ $0 == 0 }),
                  bytes[10] == 255, bytes[11] == 255 else { return false }
            return bytes[12] == 127 || bytes.suffix(4).allSatisfy({ $0 == 0 })
        }
    }

    var isRunning: Bool {
        status?.state == .running || status?.state == .degraded
    }

    var isOperating: Bool {
        activeOperation != nil
    }

    func dismissLastError() {
        lastError = nil
        lastErrorSource = nil
    }

    private func cancelBootstrapWaiter(_ waiterID: UInt64) {
        guard bootstrapWaiters.remove(waiterID) != nil else { return }
        if bootstrapWaiters.isEmpty {
            bootstrapTask?.cancel()
        }
    }

    private func runStartupReconciliation(generation: UInt64) async {
        defer {
            if bootstrapGeneration == generation {
                bootstrapTask = nil
            }
        }

        let retryDelays = startupRecoveryPolicy.retryDelays
        var attemptedRecoverySource: LastErrorSource?

        for attempt in 0...retryDelays.count {
            guard !Task.isCancelled, !lifecycleStopped else { return }

            let outcome = await performStartupReconciliationAttempt(
                attemptedRecoverySource: &attemptedRecoverySource
            )
            guard !Task.isCancelled, !lifecycleStopped else { return }

            switch outcome {
            case .done:
                hasCompletedBootstrap = true
                return
            case .retry:
                guard attempt < retryDelays.count else {
                    hasCompletedBootstrap = true
                    return
                }
                do {
                    try await Task.sleep(for: retryDelays[attempt])
                } catch {
                    return
                }
            }
        }
    }

    private func performStartupReconciliationAttempt(
        attemptedRecoverySource: inout LastErrorSource?
    ) async -> StartupReconciliationOutcome {
        let statusProbeError = await refreshReturningStatusError()
        guard !Task.isCancelled, !lifecycleStopped else { return .done }

        guard let currentStatus = status else {
            guard let statusProbeError else { return .done }
            return Self.isRetryableStartupRecoveryError(statusProbeError) ? .retry : .done
        }

        guard currentStatus.desiredRunning else {
            return .done
        }

        switch currentStatus.state {
        case .running:
            if currentStatus.healthy, let source = attemptedRecoverySource {
                clearLastError(source: source)
            }
            return .done
        case .degraded, .unresponsive:
            // Fail closed: do not clean up or replace a process whose identity
            // or health cannot be confirmed safely.
            return .done
        case .stopped, .stale:
            guard activeOperation == nil else {
                return .retry
            }
            attemptedRecoverySource = .start
            return await performStartupRecoveryMutation(source: .start) {
                try await self.client.start()
            }
        case .versionMismatch:
            guard activeOperation == nil else {
                return .retry
            }
            attemptedRecoverySource = .restart
            return await performStartupRecoveryMutation(source: .restart) {
                try await self.client.restart()
            }
        }
    }

    private func performStartupRecoveryMutation(
        source: LastErrorSource,
        _ operation: @escaping () async throws -> HolonDaemonStatus
    ) async -> StartupReconciliationOutcome {
        if let error = await runOperationReturningError(source: source, operation) {
            return Self.isRetryableStartupRecoveryError(error) ? .retry : .done
        }
        guard let updated = status else {
            return .retry
        }
        guard updated.desiredRunning else {
            return .done
        }
        switch updated.state {
        case .running, .degraded, .unresponsive:
            // Running completes recovery; degraded/unresponsive fail closed.
            return .done
        case .stopped, .stale, .versionMismatch:
            return .retry
        }
    }

    private static func isRetryableStartupRecoveryError(_ error: Error) -> Bool {
        guard let cliError = error as? HolonCLIError else {
            return true
        }
        switch cliError {
        case let .commandFailed(code, _, retryable):
            guard retryable else { return false }
            return !nonRetryableRecoveryCodes.contains(code)
        case .processFailed, .invalidJSON:
            return true
        case .missingHolonBinary,
             .missingTailscaleBinary,
             .invalidWebAddress,
             .invalidLANTokenFile,
             .invalidControlTokenPath,
             .loginItem,
             .commandLineToolConflict,
             .tailscaleServeConflict,
             .controlCredentialsRequired,
             .pairingFailed:
            return false
        }
    }

    private func runOperation(
        source: LastErrorSource,
        _ operation: @escaping () async throws -> HolonDaemonStatus
    ) async {
        _ = await runOperationReturningError(source: source, operation)
    }

    private func runOperationReturningError(
        source: LastErrorSource,
        _ operation: @escaping () async throws -> HolonDaemonStatus
    ) async -> Error? {
        hidePairingCode()
        activeOperation = L10n.text("Updating Holon…")
        defer { activeOperation = nil }
        do {
            let updated = try await operation()
            status = updated
            clearLastError(source: source)
            return nil
        } catch {
            setLastError(error.localizedDescription, source: source)
            return error
        }
    }

    private func setLastError(_ message: String, source: LastErrorSource) {
        lastError = message
        lastErrorSource = source
    }

    private func clearLastError(source: LastErrorSource) {
        guard lastErrorSource == source else { return }
        lastError = nil
        lastErrorSource = nil
    }
}
