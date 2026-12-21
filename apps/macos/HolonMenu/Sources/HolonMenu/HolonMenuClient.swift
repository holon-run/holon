import Foundation
import ServiceManagement
import Security
import Darwin

enum HolonCLIError: LocalizedError {
    case missingHolonBinary
    case missingTailscaleBinary
    case processFailed(command: [String], terminationStatus: Int32, stderr: String)
    case invalidJSON(String)
    case invalidWebAddress(String)
    case invalidLANTokenFile(String)
    case invalidControlTokenPath(String)
    case commandFailed(code: String, message: String, retryable: Bool = false)
    case loginItem(Error)
    case commandLineToolConflict(String)
    case tailscaleServeConflict(String)
    case controlCredentialsRequired
    case pairingFailed(String)

    var errorDescription: String? {
        switch self {
        case .missingHolonBinary:
            return L10n.text("Unable to locate the bundled holon CLI.")
        case .missingTailscaleBinary:
            return L10n.text("Unable to locate the Tailscale command-line tool.")
        case let .processFailed(command, terminationStatus, stderr):
            let renderedCommand = command.joined(separator: " ")
            if stderr.isEmpty {
                return L10n.format("holon command failed with exit status %@: %@", String(terminationStatus), renderedCommand)
            }
            return L10n.format("holon command failed with exit status %@: %@\n%@", String(terminationStatus), renderedCommand, stderr)
        case let .invalidJSON(output):
            return L10n.format("holon returned invalid JSON: %@", output)
        case let .invalidWebAddress(address):
            return L10n.format("holon returned an invalid web address: %@", address)
        case let .invalidLANTokenFile(path):
            return L10n.format("The control token file must be a nonempty, owner-only regular file: %@", path)
        case let .invalidControlTokenPath(path):
            return L10n.format("The control token file path must be absolute: %@", path)
        case let .commandFailed(_, message, _):
            return message
        case let .loginItem(error):
            return L10n.format("Failed to update the login item: %@", error.localizedDescription)
        case let .commandLineToolConflict(path):
            return L10n.format("A different holon command already exists at %@. It was not replaced.", path)
        case let .tailscaleServeConflict(reason):
            return reason
        case .controlCredentialsRequired:
            return L10n.text("This Holon daemon requires an external control token. Set a control token file in Settings, or start it once with `holon daemon start --token-file <path>`.")
        case let .pairingFailed(reason):
            return reason
        }
    }
}

struct HolonProcessResult: Sendable {
    var terminationStatus: Int32
    var stdout: Data
    var stderr: Data
}

protocol HolonProcessLaunching: Sendable {
    func run(executableURL: URL, arguments: [String]) async throws -> HolonProcessResult
}

struct SystemHolonProcessLauncher: HolonProcessLaunching {
    func run(executableURL: URL, arguments: [String]) async throws -> HolonProcessResult {
        try await Task.detached(priority: .utility) {
            let process = Process()
            process.executableURL = executableURL
            process.arguments = arguments

            let stdoutPipe = Pipe()
            let stderrPipe = Pipe()
            process.standardOutput = stdoutPipe
            process.standardError = stderrPipe

            try process.run()
            process.waitUntilExit()

            let stdout = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            let stderr = stderrPipe.fileHandleForReading.readDataToEndOfFile()
            return HolonProcessResult(
                terminationStatus: process.terminationStatus,
                stdout: stdout,
                stderr: stderr
            )
        }.value
    }
}

enum HolonBinaryLocator {
    static func resolve() throws -> URL {
        if let path = ProcessInfo.processInfo.environment["HOLON_BINARY_PATH"], !path.isEmpty {
            return URL(fileURLWithPath: path)
        }

        let bundle = Bundle.main
        if let url = bundle.url(forAuxiliaryExecutable: "holon") {
            return url
        }
        if let url = bundle.url(forResource: "holon", withExtension: nil) {
            return url
        }
        if let resourceURL = bundle.resourceURL {
            let candidate = resourceURL.appendingPathComponent("bin/holon")
            if FileManager.default.isExecutableFile(atPath: candidate.path) {
                return candidate
            }
        }
        if let executable = bundle.executableURL {
            let candidate = executable.deletingLastPathComponent().appendingPathComponent("holon")
            if FileManager.default.fileExists(atPath: candidate.path) {
                return candidate
            }
        }

        throw HolonCLIError.missingHolonBinary
    }
}

enum TailscaleBinaryLocator {
    static func resolve() throws -> URL {
        if let path = ProcessInfo.processInfo.environment["TAILSCALE_BINARY_PATH"], !path.isEmpty {
            let url = URL(fileURLWithPath: path)
            if FileManager.default.isExecutableFile(atPath: url.path) {
                return url
            }
        }

        let candidates = [
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/bin/tailscale",
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ]
        if let path = candidates.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) {
            return URL(fileURLWithPath: path)
        }
        throw HolonCLIError.missingTailscaleBinary
    }
}

// UserDefaults supports concurrent access. Store only non-secret approval paths.
private final class HolonAuthenticationPreferences: @unchecked Sendable {
    private let defaults: UserDefaults
    init(_ defaults: UserDefaults) { self.defaults = defaults }
    func string(forKey key: String) -> String? { defaults.string(forKey: key) }
    func set(_ value: String, forKey key: String) { defaults.set(value, forKey: key) }
    func remove(forKey key: String) { defaults.removeObject(forKey: key) }
}

private final class HolonCreatedDaemonProvenance: @unchecked Sendable {
    private let lock = NSLock()
    private var value: HolonDaemonStatus?
    func get() -> HolonDaemonStatus? {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
    func set(_ daemon: HolonDaemonStatus?) {
        lock.lock()
        defer { lock.unlock() }
        value = daemon
    }
}

final class HolonCLIClient: HolonDesiredStateClient {
    private let executableURL: URL?
    private let tailscaleExecutableURL: URL?
    private let launcher: HolonProcessLaunching
    private let launchOptions: HolonDaemonLaunchOptions
    private let decoder: JSONDecoder
    private let networkSession: URLSession
    private let preferences: HolonAuthenticationPreferences
    private let environment: [String: String]
    // Session-local provenance; persisted PIDs never authorize authentication changes.
    private let createdDaemon = HolonCreatedDaemonProvenance()

    init(
        executableURL: URL? = nil,
        launcher: HolonProcessLaunching = SystemHolonProcessLauncher(),
        launchOptions: HolonDaemonLaunchOptions = .default,
        tailscaleExecutableURL: URL? = nil,
        networkSession: URLSession = .shared,
        preferences: UserDefaults = .standard,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) {
        self.executableURL = executableURL
        self.tailscaleExecutableURL = tailscaleExecutableURL
        self.launcher = launcher
        self.launchOptions = launchOptions
        self.networkSession = networkSession
        self.preferences = HolonAuthenticationPreferences(preferences)
        self.environment = environment

        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        self.decoder = decoder
    }

    func status() async throws -> HolonDaemonStatus {
        try await run(["daemon", "status", "--json"], as: HolonDaemonStatus.self)
    }

    func start() async throws -> HolonDaemonStatus {
        createdDaemon.set(nil)
        let started = try await run(
            ["daemon", "start", "--json"] + launchArguments(), as: HolonDaemonStatus.self
        )
        // Older CLIs and reused processes do not grant ownership.
        if started.processCreated == true {
            recordManagedDaemon(started)
        }
        return started
    }

    func stop() async throws -> HolonDaemonStatus {
        createdDaemon.set(nil)
        return try await run(["daemon", "stop", "--json"], as: HolonDaemonStatus.self)
    }

    func restart() async throws -> HolonDaemonStatus {
        createdDaemon.set(nil)
        let restarted = try await run(
            ["daemon", "restart", "--json"] + launchArguments(), as: HolonDaemonStatus.self
        )
        recordManagedDaemon(restarted)
        return restarted
    }

    private func launchArguments() async throws -> [String] {
        var options = launchOptions
        var arguments: [String] = []
        let daemon = try await status()
        // The daemon rechecks configuration under its lifecycle lock.
        // Missing fields on older CLIs do not prove support for this hint.
        if options.desktopIntegration == nil, daemon.desiredServe?.source == "defaults" {
            arguments.append("--desktop-integration-if-unconfigured")
        }
        // Only a persisted external-authentication requirement justifies
        // replaying a previously approved token file. Other profiles keep
        // their stored or configured credentials untouched.
        // The menu sends HTTP control requests with `HOLON_CONTROL_TOKEN` when
        // it is set, so the daemon must use that same credential. An explicit
        // --token-file would override the environment inside the CLI and split
        // daemon and menu authentication.
        if options.token == nil, options.tokenFilePath == nil,
           daemon.desiredServe?.requiresExternalAuthentication == true {
            if hasEnvironmentControlToken {
                // The CLI inherits the environment credential.
            } else if try loadApprovedAuthentication(&options, homeDir: daemon.homeDir) {
                // options.arguments() now carries --token-file.
            } else {
                throw HolonCLIError.controlCredentialsRequired
            }
        }
        return options.arguments() + arguments
    }

    private var hasEnvironmentControlToken: Bool {
        environment["HOLON_CONTROL_TOKEN"]?
            .trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
    }

    func webURL() async throws -> URL {
        let status = try await status()
        if status.httpAddr.hasPrefix("0.0.0.0:") {
            guard let url = try await lanURL(for: status) else {
                throw HolonCLIError.invalidWebAddress(status.httpAddr)
            }
            return url
        }
        guard let url = status.webURL else {
            throw HolonCLIError.invalidWebAddress(status.httpAddr)
        }
        return url
    }

    func authenticatedWebURL() async throws -> URL {
        let current = try await status()
        let local = loopbackURL(for: current.httpAddr)
        return try await pairingURL(for: local, status: current)
    }

    func pairingURL(for destination: URL) async throws -> URL {
        try await pairingURL(for: destination, status: try await status())
    }

    private func pairingURL(for destination: URL, status: HolonDaemonStatus) async throws -> URL {
        guard status.healthy, status.state == .running || status.state == .degraded else {
            throw HolonCLIError.pairingFailed(L10n.text("Start the Holon daemon before pairing."))
        }
        let local = loopbackURL(for: status.httpAddr)
        let (methodData, methodResponse) = try await networkSession.data(
            from: local.appendingPathComponent("api/auth/method")
        )
        guard (methodResponse as? HTTPURLResponse)?.statusCode == 200 else {
            throw HolonCLIError.pairingFailed(L10n.text("Unable to determine the daemon authentication mode."))
        }
        struct AuthMethod: Decodable { let mode: String }
        let mode = try JSONDecoder().decode(AuthMethod.self, from: methodData).mode
        if mode == "oidc" {
            var components = URLComponents(url: destination, resolvingAgainstBaseURL: false)
            components?.path = "/login"
            components?.query = nil
            components?.fragment = nil
            guard let url = components?.url else {
                throw HolonCLIError.invalidWebAddress(destination.absoluteString)
            }
            return url
        }
        guard mode == "local" else {
            throw HolonCLIError.pairingFailed(L10n.text("Unsupported daemon authentication mode."))
        }
        // Local issuance uses the trusted Unix listener, regardless of token files.
        // A file on disk does not imply the running daemon loaded that credential.
        let result = try await launcher.run(
            executableURL: URL(fileURLWithPath: "/usr/bin/curl"),
            arguments: ["--silent", "--show-error", "--fail", "--unix-socket",
                        status.socketPath, "--request", "POST",
                        "http://localhost/api/auth/pairing/issue"]
        )
        guard result.terminationStatus == 0 else {
            throw HolonCLIError.pairingFailed(
                L10n.text("Unable to issue a pairing code. Check daemon version and local control socket.")
            )
        }
        struct Ticket: Decodable { let ticket: String }
        let ticket = try JSONDecoder().decode(Ticket.self, from: result.stdout).ticket
        guard !ticket.isEmpty else { throw HolonCLIError.pairingFailed(L10n.text("Empty pairing code.")) }
        var components = URLComponents(url: destination, resolvingAgainstBaseURL: false)
        components?.path = "/login"
        components?.query = nil
        components?.fragment = "pair=\(ticket)"
        guard let url = components?.url else {
            throw HolonCLIError.invalidWebAddress(destination.absoluteString)
        }
        return url
    }

    func logsURL() async throws -> URL {
        let logs = try await run(["daemon", "logs", "--json", "--tail", "1"], as: HolonDaemonLogs.self)
        return logs.fileURL
    }

    func launchAtLoginEnabled() async throws -> Bool {
        SMAppService.mainApp.status == .enabled
    }

    func setLaunchAtLoginEnabled(_ enabled: Bool) async throws {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try await SMAppService.mainApp.unregister()
            }
        } catch {
            throw HolonCLIError.loginItem(error)
        }
    }

    func installCommandLineTool() async throws -> URL {
        let executable = try executableURL ?? HolonBinaryLocator.resolve()
        let destination = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".local/bin/holon")
        try FileManager.default.createDirectory(
            at: destination.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )

        if FileManager.default.fileExists(atPath: destination.path) {
            let existing = try? FileManager.default.destinationOfSymbolicLink(
                atPath: destination.path
            )
            if existing == executable.path {
                return destination
            }
            throw HolonCLIError.commandLineToolConflict(destination.path)
        }

        try FileManager.default.createSymbolicLink(
            at: destination,
            withDestinationURL: executable
        )
        return destination
    }

    func tailscaleStatus() async throws -> HolonTailscaleStatus {
        try await tailscaleServeRequest(method: "GET", action: nil)
    }

    func enableTailscaleServe() async throws -> HolonTailscaleStatus {
        let network = try await tailscaleStatus()
        guard network.canEnableServe else {
            throw HolonCLIError.tailscaleServeConflict(network.message)
        }
        if network.controlAuthenticationAvailable == false {
            let daemon = try await status()
            guard let created = createdDaemon.get(), daemon.healthy,
                  daemon.controlConnectivity, daemon.pid != nil,
                  daemon.configFingerprintMatch != false,
                  launchOptions.token == nil, launchOptions.tokenFilePath == nil,
                  daemon.pid == created.pid, daemon.homeDir == created.homeDir,
                  daemon.socketPath == created.socketPath,
                  daemon.executablePath == created.executablePath,
                  daemon.httpAddr == created.httpAddr,
                  daemon.runtimeConfigFingerprint == created.runtimeConfigFingerprint,
                  try controlToken(homeDir: daemon.homeDir) == nil else {
                throw HolonCLIError.tailscaleServeConflict(
                    L10n.text("This daemon is externally managed or its ownership is unknown, or existing credentials conflict with disabled control authentication; an explicit daemon configuration change is required.")
                )
            }
            var options = HolonDaemonLaunchOptions()
            // Authentication-only restart inherits all non-authentication configuration.
            try prepareRemoteAuthentication(&options, homeDir: daemon.homeDir)
            recordAuthenticationApproval(options, homeDir: daemon.homeDir)
            createdDaemon.set(nil)
            let restarted = try await run(
                ["daemon", "restart", "--json"] + options.arguments(), as: HolonDaemonStatus.self
            )
            recordManagedDaemon(restarted)
            guard restarted.processCreated == true,
                  restarted.httpAddr == daemon.httpAddr,
                  restarted.homeDir == daemon.homeDir,
                  restarted.healthy, restarted.controlConnectivity else {
                throw HolonCLIError.tailscaleServeConflict(L10n.text("Unable to verify restarted daemon authentication before enabling Serve."))
            }
            let restartedNetwork = try await tailscaleStatus()
            guard restartedNetwork.controlAuthenticationAvailable == true,
                  restartedNetwork.canEnableServe else {
                throw HolonCLIError.tailscaleServeConflict(L10n.text("Unable to verify restarted daemon authentication before enabling Serve."))
            }
        } else if network.controlAuthenticationAvailable == nil {
            throw HolonCLIError.tailscaleServeConflict(L10n.text("Daemon authentication status is unknown. Configure or update the daemon before enabling Serve."))
        }
        return try await tailscaleServeRequest(method: "POST", action: "enable")
    }

    func disableTailscaleServe() async throws -> HolonTailscaleStatus {
        try await tailscaleServeRequest(method: "POST", action: "disable")
    }

    private func tailscaleServeRequest(method: String, action: String?) async throws -> HolonTailscaleStatus {
        let daemon = try await status()
        let base = loopbackURL(for: daemon.httpAddr)
        var url = base.appendingPathComponent("api/control/network/tailscale/serve")
        if let action { url.appendPathComponent(action) }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        let token = try controlToken(homeDir: daemon.homeDir)
        if let token, !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let (data, response) = try await networkSession.data(for: request)
        guard let response = response as? HTTPURLResponse, (200..<300).contains(response.statusCode) else {
            throw HolonCLIError.tailscaleServeConflict(
                (try? JSONDecoder().decode(HolonServeErrorResponse.self, from: data).error)
                    ?? L10n.text("Unable to access daemon Tailscale Serve control. Check daemon version and local token configuration.")
            )
        }
        let payload = try decoder.decode(HolonTailscaleServeResponse.self, from: data)
        return HolonTailscaleStatus(
            state: payload.resolvedState,
            hostname: payload.hostname,
            serveURL: payload.serving ? payload.serveUrl.flatMap(URL.init(string:)) : nil,
            message: payload.message,
            desiredEnabled: payload.desiredEnabled,
            serving: payload.serving,
            conflict: payload.conflict,
            statusKnown: payload.statusKnown,
            controlAuthenticationAvailable: payload.controlAuthenticationAvailable,
            details: payload.details,
            available: payload.available,
            connected: payload.connected
        )
    }

    private func resolveTailscaleBinary() throws -> URL {
        try tailscaleExecutableURL ?? TailscaleBinaryLocator.resolve()
    }

    private func serveConfiguration(executable: URL) async throws -> HolonTailscaleServeConfiguration {
        let arguments = ["serve", "status", "--json"]
        let result = try await launcher.run(executableURL: executable, arguments: arguments)
        guard result.terminationStatus == 0 else {
            throw HolonCLIError.processFailed(
                command: [executable.path] + arguments,
                terminationStatus: result.terminationStatus,
                stderr: String(data: result.stderr, encoding: .utf8) ?? ""
            )
        }
        guard let configuration = try? JSONDecoder().decode(
            HolonTailscaleServeConfiguration.self, from: result.stdout
        ) else {
            throw HolonCLIError.invalidJSON("Tailscale Serve status")
        }
        return configuration
    }

    func lanURL() async throws -> URL? {
        try await lanURL(for: status())
    }

    private func lanURL(for currentStatus: HolonDaemonStatus) async throws -> URL? {
        guard currentStatus.httpAddr.hasPrefix("0.0.0.0:") else {
            return nil
        }
        let host = try await localNetworkHost()
        return URL(string: "http://\(host):\(port(from: currentStatus.httpAddr))")
    }

    func enableLAN() async throws -> URL {
        let currentStatus = try await status()
        let host = try await localNetworkHost()
        let port = port(from: currentStatus.httpAddr)
        var options = launchOptions
        options.access = "lan"
        options.host = host
        options.listen = "0.0.0.0:\(port)"
        options.port = nil
        options.advertise = nil
        let network: HolonTailscaleStatus
        do {
            network = try await tailscaleStatus()
        } catch {
            throw HolonCLIError.tailscaleServeConflict(
                L10n.format("Unable to verify daemon authentication. Configure credentials in its launch settings before enabling LAN: %@", error.localizedDescription)
            )
        }
        guard let authenticated = network.controlAuthenticationAvailable else {
            throw HolonCLIError.tailscaleServeConflict(L10n.text("Daemon authentication status is unknown. Configure or update the daemon before enabling LAN."))
        }
        if !authenticated {
            try prepareRemoteAuthentication(&options, homeDir: currentStatus.homeDir)
            recordAuthenticationApproval(options, homeDir: currentStatus.homeDir)
        } else if canReuseApprovedAuthentication(currentStatus) {
            try loadApprovedAuthentication(&options, homeDir: currentStatus.homeDir)
        }
        let restarted = try await run(
            ["daemon", "restart", "--json"] + options.arguments(),
            as: HolonDaemonStatus.self
        )
        recordManagedDaemon(restarted)
        guard let url = URL(string: "http://\(host):\(port)") else {
            throw HolonCLIError.invalidWebAddress("\(host):\(port)")
        }
        return url
    }

    private func prepareRemoteAuthentication(_ options: inout HolonDaemonLaunchOptions, homeDir: String) throws {
        // The daemon inherits `HOLON_CONTROL_TOKEN` on restart and the menu
        // sends HTTP control requests with that same credential. An explicit
        // --token-file would override the environment inside the CLI and split
        // daemon and menu authentication.
        if hasEnvironmentControlToken {
            return
        }
        if let token = options.token {
            guard !token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw HolonCLIError.invalidLANTokenFile("configured token is empty")
            }
            return
        }
        if let path = options.tokenFilePath {
            try validateRemoteTokenFile(path)
            return
        }
        let path = URL(fileURLWithPath: homeDir, isDirectory: true)
            .appendingPathComponent("control.token").path
        let fd = Darwin.open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode_t(0o600))
        if fd >= 0 {
            defer { Darwin.close(fd) }
            do {
                var bytes = [UInt8](repeating: 0, count: 32)
                guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else {
                    throw HolonCLIError.invalidLANTokenFile(path)
                }
                let token = bytes.map { String(format: "%02x", $0) }.joined()
                try FileHandle(fileDescriptor: fd, closeOnDealloc: false)
                    .write(contentsOf: Data(token.utf8))
            } catch {
                Darwin.unlink(path)
                throw error
            }
        } else if errno != EEXIST {
            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
        }

        try validateRemoteTokenFile(path)
        options.tokenFilePath = path
    }

    private func validateRemoteTokenFile(_ path: String) throws {
        _ = try readRemoteTokenFile(path)
    }

    private func readRemoteTokenFile(_ path: String) throws -> String {
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
        guard fd >= 0 else { throw HolonCLIError.invalidLANTokenFile(path) }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0,
              (info.st_mode & mode_t(S_IFMT)) == mode_t(S_IFREG),
              info.st_uid == getuid(),
              (info.st_mode & 0o400) != 0,
              (info.st_mode & 0o077) == 0,
              let data = try? FileHandle(fileDescriptor: fd, closeOnDealloc: false).readToEnd(),
              let token = String(data: data, encoding: .utf8),
              !token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw HolonCLIError.invalidLANTokenFile(path)
        }
        return token.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func controlToken(homeDir: String) throws -> String? {
        if let token = launchOptions.token {
            return token.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        if let token = environment["HOLON_CONTROL_TOKEN"]?
            .trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            return token
        }
        let path = launchOptions.tokenFilePath
            ?? preferences.string(forKey: authenticationApprovalKey(homeDir))
            ?? URL(fileURLWithPath: homeDir).appendingPathComponent("control.token").path
        var info = stat()
        if lstat(path, &info) != 0, errno == ENOENT { return nil }
        return try readRemoteTokenFile(path)
    }

    func disableLAN() async throws -> HolonDaemonStatus {
        var options = launchOptions
        options.access = "local"
        options.host = nil
        options.port = nil
        let currentStatus = try await status()
        options.listen = "127.0.0.1:\(port(from: currentStatus.httpAddr))"
        options.advertise = nil
        if canReuseApprovedAuthentication(currentStatus) {
            try loadApprovedAuthentication(&options, homeDir: currentStatus.homeDir)
        }
        let restarted = try await run(
            ["daemon", "restart", "--json"] + options.arguments(),
            as: HolonDaemonStatus.self
        )
        recordManagedDaemon(restarted)
        return restarted
    }

    private func managedDaemonKey(_ homeDir: String) -> String {
        "HolonMenu.managedDaemonPID.\(homeDir)"
    }

    private func canReuseApprovedAuthentication(_ daemon: HolonDaemonStatus) -> Bool {
        guard let pid = daemon.pid else { return true }
        return preferences.string(forKey: managedDaemonKey(daemon.homeDir)) == String(pid)
    }

    private func recordManagedDaemon(_ daemon: HolonDaemonStatus) {
        createdDaemon.set(daemon.processCreated == true ? daemon : nil)
        guard let pid = daemon.pid else { return }
        preferences.set(String(pid), forKey: managedDaemonKey(daemon.homeDir))
    }

    private func authenticationApprovalKey(_ homeDir: String) -> String {
        "HolonMenu.remoteAuthenticationApproved.\(homeDir)"
    }

    func controlTokenFilePath() async throws -> String? {
        let daemon = try await status()
        return preferences.string(forKey: authenticationApprovalKey(daemon.homeDir))
    }

    func setControlTokenFilePath(_ path: String) async throws {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        let daemon = try await status()
        let key = authenticationApprovalKey(daemon.homeDir)
        if trimmed.isEmpty {
            // Clearing the field removes the approval for this daemon home.
            preferences.remove(forKey: key)
            return
        }
        let expanded = (trimmed as NSString).expandingTildeInPath
        guard (expanded as NSString).isAbsolutePath else {
            throw HolonCLIError.invalidControlTokenPath(trimmed)
        }
        // Validate before recording approval; only the path is persisted.
        try validateRemoteTokenFile(expanded)
        preferences.set(expanded, forKey: key)
    }

    private func recordAuthenticationApproval(_ options: HolonDaemonLaunchOptions, homeDir: String) {
        guard let path = options.tokenFilePath else { return }
        preferences.set(path, forKey: authenticationApprovalKey(homeDir))
    }

    @discardableResult
    private func loadApprovedAuthentication(_ options: inout HolonDaemonLaunchOptions, homeDir: String) throws -> Bool {
        guard options.token == nil, options.tokenFilePath == nil else { return false }
        // A stored approval must not override the credential the menu already
        // uses for HTTP control requests.
        guard !hasEnvironmentControlToken else { return false }
        guard let path = preferences.string(forKey: authenticationApprovalKey(homeDir)) else {
            return false
        }
        try validateRemoteTokenFile(path)
        options.tokenFilePath = path
        return true
    }

    private func localNetworkHost() async throws -> String {
        for interface in ["en0", "en1"] {
            let result = try? await launcher.run(
                executableURL: URL(fileURLWithPath: "/usr/sbin/ipconfig"),
                arguments: ["getifaddr", interface]
            )
            if let host = result
                .flatMap({ String(data: $0.stdout, encoding: .utf8) })?
                .trimmingCharacters(in: .whitespacesAndNewlines),
               isIPv4Address(host) {
                return host
            }
        }
        throw HolonCLIError.invalidWebAddress(
            L10n.text("Unable to determine the Mac's local network address.")
        )
    }

    private func port(from address: String) -> UInt16 {
        UInt16(address.split(separator: ":").last ?? "7878") ?? 7878
    }

    private func loopbackURL(for address: String) -> URL {
        let host = address.hasPrefix("[::1]:") || address.hasPrefix("[::]:")
            ? "[::1]" : "127.0.0.1"
        return URL(string: "http://\(host):\(port(from: address))")!
    }

    private func isIPv4Address(_ value: String) -> Bool {
        let octets = value.split(separator: ".")
        return octets.count == 4 && octets.allSatisfy {
            guard let number = Int($0) else { return false }
            return (0...255).contains(number)
        }
    }

    private func run<T: Decodable>(_ arguments: [String], as type: T.Type) async throws -> T {
        let executable = try executableURL ?? HolonBinaryLocator.resolve()
        let result = try await launcher.run(executableURL: executable, arguments: arguments)

        let envelope: HolonDaemonEnvelope<T>
        do {
            envelope = try decoder.decode(HolonDaemonEnvelope<T>.self, from: result.stdout)
        } catch {
            if result.terminationStatus != 0 {
                throw HolonCLIError.processFailed(
                    command: [executable.path] + arguments,
                    terminationStatus: result.terminationStatus,
                    stderr: String(data: result.stderr, encoding: .utf8) ?? ""
                )
            }
            throw HolonCLIError.invalidJSON(
                String(data: result.stdout, encoding: .utf8) ?? "<non-utf8 output>"
            )
        }

        // `daemon status` can be blocked while still carrying the lifecycle
        // view. The exit code still marks the blocked outcome for scripts, but
        // the menu needs the view to decide whether to recover the daemon.
        if let data = envelope.data {
            return data
        }
        if let error = envelope.error {
            throw HolonCLIError.commandFailed(
                code: error.code,
                message: error.message,
                retryable: error.retryable
            )
        }
        throw HolonCLIError.invalidJSON(
            String(data: result.stdout, encoding: .utf8) ?? "<non-utf8 output>"
        )
    }
}

private struct HolonDaemonEnvelope<Payload: Decodable>: Decodable {
    let schemaVersion: UInt32
    let command: String
    let status: String
    let data: Payload?
    let error: HolonDaemonEnvelopeError?
}

private struct HolonDaemonEnvelopeError: Decodable {
    let kind: String
    let code: String
    let message: String
    let retryable: Bool
}

private struct HolonTailscaleServeResponse: Decodable {
    let state: String?
    let desiredEnabled: Bool
    let available: Bool
    let connected: Bool
    let statusKnown: Bool
    let serving: Bool
    let conflict: Bool
    let hostname: String?
    let serveUrl: String?
    let message: String
    let controlAuthenticationAvailable: Bool?
    let details: String?

    var resolvedState: HolonTailscaleState {
        if let state { return HolonTailscaleState(rawValue: state) ?? .unknown }
        if !available { return statusKnown ? .unavailable : .unknown }
        if !connected { return .stopped }
        guard statusKnown else { return .unknown }
        return serving ? .serving : .connected
    }
}

private struct HolonServeErrorResponse: Decodable {
    let error: String
}
