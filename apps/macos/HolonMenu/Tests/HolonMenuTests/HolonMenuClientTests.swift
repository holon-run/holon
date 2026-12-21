import Foundation
import XCTest
@testable import HolonMenu

actor RecordingProcessLauncher: HolonProcessLaunching {
    struct Invocation: Equatable, Sendable {
        let executableURL: URL
        let arguments: [String]
    }

    private var recordedInvocations: [Invocation] = []
    private var result: Result<HolonProcessResult, Error>
    private let address: String?
    private let responses: [String: String]

    init(
        result: Result<HolonProcessResult, Error>,
        address: String? = nil,
        responses: [String: String] = [:]
    ) {
        self.result = result
        self.address = address
        self.responses = responses
    }

    func run(executableURL: URL, arguments: [String]) async throws -> HolonProcessResult {
        recordedInvocations.append(Invocation(executableURL: executableURL, arguments: arguments))
        if arguments.first == "getifaddr", let address {
            return HolonProcessResult(
                terminationStatus: 0, stdout: Data(address.utf8), stderr: Data()
            )
        }
        if let response = responses[arguments.joined(separator: " ")] {
            return HolonProcessResult(
                terminationStatus: 0, stdout: Data(response.utf8), stderr: Data()
            )
        }
        return try result.get()
    }

    func invocations() -> [Invocation] {
        recordedInvocations
    }

    func replaceResult(_ result: HolonProcessResult) {
        self.result = .success(result)
    }
}

final class HolonMenuClientTests: XCTestCase {
    func testTokenlessPairingUsesTrustedUnixControlSocket() async throws {
        let curlArguments = ["--silent", "--show-error", "--fail", "--unix-socket",
                             "/tmp/holon.sock", "--request", "POST",
                             "http://localhost/api/auth/pairing/issue"]
        let launcher = RecordingProcessLauncher(
            result: .success(daemonResult("""
                    {"ok":true,"state":"running","healthy":true,"home_dir":"/tmp/holon",
                    "socket_path":"/tmp/holon.sock","http_addr":"127.0.0.1:7878",
                    "web_url":"http://127.0.0.1:7878","desired_running":true,
                    "control_connectivity":true,"message":"Running"}
                    """)),
            responses: [curlArguments.joined(separator: " "): #"{"ticket":"one-time-code"}"#]
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            launchOptions: HolonDaemonLaunchOptions(tokenFilePath: "/tmp/nonexistent-holon-menu-token"),
            networkSession: serveSession()
        )

        let url = try await client.authenticatedWebURL()
        XCTAssertEqual(url.absoluteString, "http://127.0.0.1:7878/login#pair=one-time-code")
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.executableURL.path, "/usr/bin/curl")
        XCTAssertEqual(invocations.last?.arguments, curlArguments)
    }

    private final class ServeURLProtocol: URLProtocol {
        static let lock = NSLock()
        nonisolated(unsafe) static var requests: [(String, String, String?, URL?)] = []
        nonisolated(unsafe) static var responseCode = 200
        nonisolated(unsafe) static var authenticationAvailable: Bool? = true
        nonisolated(unsafe) static var authenticateBearer = false
        nonisolated(unsafe) static var authMode = "local"
        nonisolated(unsafe) static var responseBody: String?

        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func startLoading() {
            Self.lock.lock()
            Self.requests.append((
                request.httpMethod ?? "",
                request.url?.path ?? "",
                request.value(forHTTPHeaderField: "Authorization"),
                request.url
            ))
            let code = Self.responseCode
            let authMode = Self.authMode
            let responseBody = Self.responseBody
            let authenticated = Self.authenticationAvailable.map {
                $0 || Self.authenticateBearer && request.value(forHTTPHeaderField: "Authorization") != nil
            }
            Self.lock.unlock()
            client?.urlProtocol(self, didReceive: HTTPURLResponse(
                url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil
            )!, cacheStoragePolicy: .notAllowed)
            if request.url?.path == "/api/auth/method" {
                client?.urlProtocol(self, didLoad: Data("{\"mode\":\"\(authMode)\"}".utf8))
                client?.urlProtocolDidFinishLoading(self)
                return
            }
            client?.urlProtocol(self, didLoad: Data((responseBody ?? """
                {"desired_enabled":true,"available":true,"connected":true,"status_known":true,
                 "serving":false,"conflict":false,"hostname":"holon.example.ts.net",
                 "serve_url":"https://holon.example.ts.net","message":"Not serving",
                 "control_authentication_available":\(authenticated.map(String.init) ?? "null")}
                """).utf8))
            client?.urlProtocolDidFinishLoading(self)
        }
        override func stopLoading() {}
    }

    private func serveSession() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ServeURLProtocol.self]
        return URLSession(configuration: configuration)
    }

    private func daemonEnvelope(
        _ data: String,
        command: String = "daemon.status",
        status: String = "ok",
        error: String? = nil
    ) -> String {
        let errorJSON = error.map {
            ",\"error\":{\"kind\":\"precondition\",\"code\":\"daemon_stale_state\",\"message\":\"\($0)\",\"retryable\":false}"
        } ?? ",\"error\":null"
        return "{\"schema_version\":1,\"command\":\"\(command)\",\"status\":\"\(status)\",\"data\":\(data)\(errorJSON)}"
    }

    private func daemonResult(
        _ data: String,
        command: String = "daemon.status",
        status: String = "ok",
        error: String? = nil,
        terminationStatus: Int32 = 0
    ) -> HolonProcessResult {
        HolonProcessResult(
            terminationStatus: terminationStatus,
            stdout: Data(daemonEnvelope(data, command: command, status: status, error: error).utf8),
            stderr: Data()
        )
    }

    func testOIDCConnectionUsesNormalLoginWithoutIssuingTicket() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.authMode = "oidc"
            ServeURLProtocol.responseCode = 200
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authMode = "local" } }
        let launcher = RecordingProcessLauncher(result: .success(daemonResult("""
                {"ok":true,"state":"running","healthy":true,"home_dir":"/tmp/holon",
                 "socket_path":"/tmp/holon.sock","http_addr":"127.0.0.1:7878",
                 "web_url":"http://127.0.0.1:7878","desired_running":true,
                 "control_connectivity":true,"message":"Running"}
                """)))
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher, networkSession: serveSession()
        )
        let url = try await client.pairingURL(for: URL(string: "https://holon.example.com")!)
        XCTAssertEqual(url.absoluteString, "https://holon.example.com/login")
        let localURL = try await client.authenticatedWebURL()
        XCTAssertEqual(localURL.absoluteString, "http://127.0.0.1:7878/login")
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.executableURL.path == "/usr/bin/curl" })
    }

    private func serveClient(
        address: String = "127.0.0.1:7878",
        home: String = "/tmp/holon",
        token: String? = "test-token",
        daemonExecutable: String = "/opt/holon",
        lanAddress: String? = nil,
        desktopIntegration: Bool? = nil,
        processCreated: Bool? = nil,
        preferences: UserDefaults = .standard,
        environment: [String: String] = [:]
    ) -> (HolonCLIClient, RecordingProcessLauncher) {
        let launcher = RecordingProcessLauncher(result: .success(daemonResult("""
                {"ok":true,"state":"running","healthy":true,"home_dir":"\(home)",
                "socket_path":"/tmp/holon.sock","http_addr":"\(address)",
                "web_url":"http://127.0.0.1:7878","desired_running":true,
                "control_connectivity":true,"executable_path":"\(daemonExecutable)","pid":99,"message":"Running"
                \(processCreated.map { ",\"process_created\":\($0)" } ?? "")}
                """)), address: lanAddress)
        return (HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            launchOptions: HolonDaemonLaunchOptions(token: token, desktopIntegration: desktopIntegration),
            networkSession: serveSession(),
            preferences: preferences,
            environment: environment
        ), launcher)
    }
    func testParsesConnectedAndServingTailscaleStatus() {
        let status = HolonTailscaleStatus.parse(
            statusOutput: #"{"BackendState":"Running","Self":{"DNSName":"holon.example.ts.net."}}"#,
            serveOutput: #"{"Web":{"holon.example.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7878"},"/other":{"Proxy":"http://127.0.0.1:9000"}}}}}"#,
            holonURL: URL(string: "http://127.0.0.1:7878")
        )

        XCTAssertEqual(status.state, .serving)
        XCTAssertEqual(status.hostname, "holon.example.ts.net")
        XCTAssertEqual(status.serveURL?.absoluteString, "https://holon.example.ts.net")
    }

    func testIgnoresServeForAnotherService() {
        let status = HolonTailscaleStatus.parse(
            statusOutput: #"{"BackendState":"Running","Self":{"DNSName":"holon.example.ts.net."}}"#,
            serveOutput: #"{"Web":{"holon.example.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9000"}}}}}"#,
            holonURL: URL(string: "http://127.0.0.1:7878")
        )
        XCTAssertEqual(status.state, .connected)
        XCTAssertNil(status.serveURL)
    }

    func testExistingNonProxyRootHandlerIsNotHolon() throws {
        let configuration = try JSONDecoder().decode(
            HolonTailscaleServeConfiguration.self,
            from: Data(#"{"Web":{"holon.example.ts.net:443":{"Handlers":{"/":{"Text":"Other service"}}}}}"#.utf8)
        )
        XCTAssertTrue(configuration.hasRootHandler(for: "holon.example.ts.net"))
        XCTAssertNil(configuration.rootProxy(for: "holon.example.ts.net"))
    }

    func testParsesTailscaleLoginRequirement() {
        let status = HolonTailscaleStatus.parse(
            statusOutput: #"{"BackendState":"NeedsLogin"}"#
        )

        XCTAssertEqual(status.state, .loggedOut)
    }

    func testTailscaleProbeDecodesOnlyLocalHostnameAndBackendState() {
        let status = HolonTailscaleStatus.parse(
            statusOutput: #"{"Peer":{"other":{"DNSName":"peer.example.ts.net.","Note":"Stopped and NeedsLogin"}},"Self":{"DNSName":"holon.example.ts.net."},"BackendState":"Running"}"#,
            serveOutput: "{}"
        )
        XCTAssertEqual(status.state, .connected)
        XCTAssertEqual(status.hostname, "holon.example.ts.net")
        XCTAssertTrue(status.canEnableServe)
    }

    func testMalformedOrUnrecognizedTailscaleProbeIsUnknown() {
        for output in ["not JSON", "{}", #"{"BackendState":"FutureState"}"#,
                       #"{"BackendState":"Running","Self":{"DNSName":42}}"#] {
            let status = HolonTailscaleStatus.parse(statusOutput: output)
            XCTAssertEqual(status.state, .unknown, output)
            XCTAssertEqual(status.title, L10n.text("Status unknown"))
            XCTAssertFalse(status.canEnableServe)
        }
    }

    func testTailscaleProbeRequiresKnownServeConfigurationToEnable() {
        let status = HolonTailscaleStatus.parse(
            statusOutput: #"{"BackendState":"Running","Self":{"DNSName":"holon.example.ts.net."}}"#,
            serveOutput: "not JSON"
        )
        XCTAssertFalse(status.statusKnown)
        XCTAssertFalse(status.canEnableServe)
    }

    func testInactiveTailscaleProbeDoesNotReportStaleServeConfigurationAsServing() {
        for (backend, state) in [("NeedsLogin", HolonTailscaleState.loggedOut),
                                 ("NeedsMachineAuth", .loggedOut), ("Stopped", .stopped),
                                 ("NoState", .stopped), ("Starting", .stopped)] {
            let status = HolonTailscaleStatus.parse(
                statusOutput: "{\"BackendState\":\"\(backend)\",\"Self\":{\"DNSName\":\"holon.example.ts.net.\"}}",
                serveOutput: #"{"Web":{"holon.example.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7878"}}}}}"#,
                holonURL: URL(string: "http://127.0.0.1:7878")
            )
            XCTAssertEqual(status.state, state)
            XCTAssertTrue(status.available)
            XCTAssertFalse(status.connected)
            XCTAssertNil(status.serveURL)
            XCTAssertFalse(status.canEnableServe)
        }
    }

    private func tailscaleResponse(
        state: String? = nil,
        available: Bool = true,
        connected: Bool = true,
        known: Bool = true,
        serving: Bool = false,
        conflict: Bool = false,
        details: String? = nil
    ) -> String {
        """
        {"desired_enabled":false,"available":\(available),"connected":\(connected),
         "status_known":\(known),"serving":\(serving),"conflict":\(conflict),
         "hostname":"holon.example.ts.net","serve_url":"https://holon.example.ts.net",
         "message":"Network status","control_authentication_available":true
         \(state.map { ",\"state\":\"\($0)\"" } ?? "")
         \(details.map { ",\"details\":\"\($0)\"" } ?? "")}
        """
    }

    func testTailscaleControlDecodesExplicitStatesAndOptionalDetails() async throws {
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.responseBody = nil } }
        let (client, _) = serveClient()
        for (rawState, state) in [("unavailable", HolonTailscaleState.unavailable),
                                  ("stopped", .stopped), ("logged_out", .loggedOut),
                                  ("connected", .connected), ("serving", .serving),
                                  ("unknown", .unknown), ("future_state", .unknown)] {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.responseCode = 200
                ServeURLProtocol.responseBody = tailscaleResponse(
                    state: rawState, serving: state == .serving, details: "Probe diagnostic"
                )
            }
            let status = try await client.tailscaleStatus()
            XCTAssertEqual(status.state, state, rawState)
            XCTAssertTrue(status.available)
            XCTAssertTrue(status.connected)
            XCTAssertEqual(status.details, "Probe diagnostic")
            XCTAssertEqual(status.canEnableServe, state == .connected)
            if state == .unavailable {
                XCTAssertEqual(status.title, L10n.text("CLI not found (optional)"))
            }
        }
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.responseBody = tailscaleResponse(state: "connected")
        }
        let status = try await client.tailscaleStatus()
        XCTAssertNil(status.details)
    }

    func testTailscaleControlRemainsCompatibleWithLegacyBooleanStates() async throws {
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.responseBody = nil } }
        let (client, _) = serveClient()
        let cases: [(String, HolonTailscaleState)] = [
            (tailscaleResponse(), .connected),
            (tailscaleResponse(serving: true), .serving),
            (tailscaleResponse(connected: false), .stopped),
            (tailscaleResponse(available: false, connected: false), .unavailable),
            (tailscaleResponse(available: false, connected: false, known: false), .unknown),
            (tailscaleResponse(known: false), .unknown)
        ]
        for (response, expectedState) in cases {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.responseCode = 200
                ServeURLProtocol.responseBody = response
            }
            let status = try await client.tailscaleStatus()
            XCTAssertEqual(status.state, expectedState, response)
            XCTAssertNil(status.details)
        }
    }

    func testTailscaleControlRejectsEnableWhenCurrentStateIsNotExecutable() async throws {
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.responseBody = nil } }
        let (client, launcher) = serveClient()
        let responses = ["unavailable", "stopped", "logged_out", "unknown", "serving"].map {
            tailscaleResponse(state: $0)
        } + [tailscaleResponse(state: "connected", available: false),
             tailscaleResponse(state: "connected", connected: false),
             tailscaleResponse(state: "connected", known: false),
             tailscaleResponse(state: "connected", conflict: true)]
        for response in responses {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.responseCode = 200
                ServeURLProtocol.requests = []
                ServeURLProtocol.responseBody = response
            }
            do {
                _ = try await client.enableTailscaleServe()
                XCTFail("Serve must not be enabled for a nonexecutable status")
            } catch HolonCLIError.tailscaleServeConflict {
                // Preflight rejects the request before any mutation.
            }
            let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
            XCTAssertFalse(requests.contains { $0.0 == "POST" })
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("restart") })
    }

    func testClientBuildsDaemonArgumentsAndDecodesJSON() async throws {
        let statusJSON = """
        {
          "ok": true,
          "state": "running",
          "healthy": true,
          "home_dir": "/Users/jane/.holon",
          "socket_path": "/tmp/holon.sock",
          "http_addr": "127.0.0.1:7878",
          "web_url": "http://127.0.0.1:7878",
          "product_version": "0.60.0 (abcdef0)",
          "control_protocol_version": 1,
          "lifecycle_owner": "standalone",
          "executable_path": "/Applications/Holon.app/Contents/Resources/bin/holon",
          "desired_running": true,
          "pid": 123,
          "control_connectivity": true,
          "runtime_config_fingerprint": "abc123",
          "config_fingerprint_match": true,
          "message": "Holon runtime is running."
        }
        """

        let launcher = RecordingProcessLauncher(
            result: .success(daemonResult(statusJSON))
        )

        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            launchOptions: HolonDaemonLaunchOptions(access: "local", port: 7878)
        )

        let status = try await client.status()
        XCTAssertEqual(status.state, .running)
        XCTAssertEqual(status.httpAddr, "127.0.0.1:7878")
        XCTAssertEqual(status.webUrl, "http://127.0.0.1:7878")
        XCTAssertEqual(status.webURL?.absoluteString, "http://127.0.0.1:7878")
        let statusInvocations = await launcher.invocations()
        XCTAssertEqual(statusInvocations.first?.arguments, ["daemon", "status", "--json"])

        _ = try await client.start()
        let startInvocations = await launcher.invocations()
        XCTAssertEqual(
            startInvocations.last?.arguments,
            ["daemon", "start", "--json", "--access", "local", "--port", "7878"]
        )

        _ = try await client.restart()
        let restartInvocations = await launcher.invocations()
        XCTAssertEqual(
            restartInvocations.last?.arguments,
            ["daemon", "restart", "--json", "--access", "local", "--port", "7878"]
        )
    }

    func testLANUsesWildcardListenerAndOrdinaryRestartInheritsConfiguration() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.authenticationAvailable = false
            ServeURLProtocol.authenticateBearer = true
        }
        defer {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.authenticationAvailable = true
                ServeURLProtocol.authenticateBearer = false
            }
        }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: home) }
        let statusJSON = """
        {"ok":true,"state":"running","healthy":true,"home_dir":"\(home.path)",
        "socket_path":"/tmp/holon.sock","http_addr":"0.0.0.0:7878",
        "web_url":"http://127.0.0.1:7878","desired_running":true,
        "control_connectivity":true,"message":"Running"}
        """
        let launcher = RecordingProcessLauncher(
            result: .success(daemonResult(statusJSON)),
            address: "192.168.1.20\n"
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            networkSession: serveSession(),
            environment: [:]
        )
        let webURL = try await client.webURL()
        XCTAssertEqual(webURL.absoluteString, "http://192.168.1.20:7878")
        let addressLookup = await launcher.invocations().first {
            $0.arguments.first == "getifaddr"
        }
        XCTAssertEqual(addressLookup?.executableURL.path, "/usr/sbin/ipconfig")
        XCTAssertEqual(addressLookup?.arguments, ["getifaddr", "en0"])
        _ = try await client.enableLAN()
        var invocations = await launcher.invocations()
        let tokenPath = home.appendingPathComponent("control.token").path
        let token = try String(contentsOfFile: tokenPath, encoding: .utf8)
        XCTAssertEqual(token.count, 64)
        XCTAssertEqual(
            try FileManager.default.attributesOfItem(atPath: tokenPath)[.posixPermissions] as? Int,
            0o600
        )
        XCTAssertEqual(
            invocations.last?.arguments,
            ["daemon", "restart", "--json", "--access", "lan", "--host", "192.168.1.20", "--listen", "0.0.0.0:7878",
             "--token-file", tokenPath]
        )
        _ = try await client.restart()
        invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, ["daemon", "restart", "--json"])
        _ = try await client.disableLAN()
        invocations = await launcher.invocations()
        XCTAssertEqual(
            invocations.last?.arguments,
            ["daemon", "restart", "--json", "--access", "local", "--listen", "127.0.0.1:7878",
             "--token-file", tokenPath]
        )
        _ = try await client.enableLAN()
        invocations = await launcher.invocations()
        XCTAssertEqual(
            invocations.last?.arguments,
            ["daemon", "restart", "--json", "--access", "lan", "--host", "192.168.1.20", "--listen", "0.0.0.0:7878",
             "--token-file", tokenPath]
        )
        XCTAssertEqual(try String(contentsOfFile: tokenPath, encoding: .utf8), token)
    }

    func testLANRejectsInsecureTokenFileBeforeRestart() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenPath = home.appendingPathComponent("control.token").path
        XCTAssertTrue(FileManager.default.createFile(
            atPath: tokenPath, contents: Data("secret".utf8),
            attributes: [.posixPermissions: 0o644]
        ))
        let statusJSON = """
        {"ok":true,"state":"running","healthy":true,"home_dir":"\(home.path)",
        "socket_path":"/tmp/holon.sock","http_addr":"127.0.0.1:7878",
        "desired_running":true,"control_connectivity":true,"message":"Running"}
        """
        let launcher = RecordingProcessLauncher(
            result: .success(daemonResult(statusJSON)),
            address: "192.168.1.20\n"
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            environment: [:]
        )
        do {
            _ = try await client.enableLAN()
            XCTFail("Expected insecure token file to be rejected")
        } catch let error as HolonCLIError {
            XCTAssertTrue(error.localizedDescription.contains(
                L10n.format("The control token file must be a nonempty, owner-only regular file: %@", tokenPath)
            ))
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.starts(with: ["daemon", "restart"]) })
    }

    func testLANWithExistingAuthenticationDoesNotReplaceUnknownCredentials() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let (client, launcher) = serveClient(
            home: home.path, token: nil, lanAddress: "192.168.1.20",
            desktopIntegration: false
        )
        _ = try await client.enableLAN()
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "restart", "--json", "--access", "lan", "--host", "192.168.1.20",
            "--listen", "0.0.0.0:7878", "--desktop-integration=false",
        ])
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
    }

    func testOrdinaryRestartDoesNotDeriveListenerOrCreateCredentials() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let (client, launcher) = serveClient(
            address: "0.0.0.0:9000", home: home.path, token: nil,
            lanAddress: "192.168.1.20", desktopIntegration: false
        )
        _ = try await client.restart()
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "restart", "--json", "--desktop-integration=false",
        ])
        XCTAssertFalse(invocations.contains { $0.arguments.first == "getifaddr" })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
    }

    func testLocalStartupDoesNotLoadUnapprovedExistingTokenFile() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: home) }
        let path = home.appendingPathComponent("control.token").path
        XCTAssertTrue(FileManager.default.createFile(
            atPath: path, contents: Data("unapproved".utf8), attributes: [.posixPermissions: 0o600]
        ))
        let (client, launcher) = serveClient(home: home.path, token: nil)
        _ = try await client.start()
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.last?.arguments.contains("--token-file") == true)
        XCTAssertEqual(try String(contentsOfFile: path, encoding: .utf8), "unapproved")
    }

    func testOrdinaryLifecycleDoesNotReplayApprovedAuthentication() async throws {
        for address in ["127.0.0.1:7878", "0.0.0.0:9000", "[::]:9001"] {
            let suite = UUID().uuidString
            let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { preferences.removePersistentDomain(forName: suite) }
            let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            let approvedPath = home.appendingPathComponent("missing-approved.token").path
            let approvalKey = "HolonMenu.remoteAuthenticationApproved.\(home.path)"
            preferences.set(approvedPath, forKey: approvalKey)
            preferences.set("99", forKey: "HolonMenu.managedDaemonPID.\(home.path)")
            let (client, launcher) = serveClient(
                address: address, home: home.path, token: nil, preferences: preferences
            )

            _ = try await client.start()
            _ = try await client.restart()

            let calls = await launcher.invocations()
            let lifecycle = calls.map(\.arguments).filter {
                $0.starts(with: ["daemon", "start"]) || $0.starts(with: ["daemon", "restart"])
            }
            XCTAssertEqual(lifecycle, [["daemon", "start", "--json"], ["daemon", "restart", "--json"]])
            XCTAssertFalse(calls.contains { $0.arguments.first == "getifaddr" })
            XCTAssertEqual(preferences.string(forKey: approvalKey), approvedPath)
            XCTAssertFalse(FileManager.default.fileExists(atPath: home.path))
        }
    }

    func testStartRecordsOwnershipOnlyForExplicitlyCreatedProcess() async throws {
        for created in [true, false, nil] as [Bool?] {
            let suite = UUID().uuidString
            let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { preferences.removePersistentDomain(forName: suite) }
            let home = "/tmp/holon-\(UUID().uuidString)"
            let (client, _) = serveClient(home: home, processCreated: created, preferences: preferences)
            let status = try await client.start()
            XCTAssertEqual(status.processCreated, created)
            XCTAssertEqual(
                preferences.string(forKey: "HolonMenu.managedDaemonPID.\(home)"),
                created == true ? "99" : nil
            )
        }
    }

    func testServeRejectsPersistedOwnershipReusedAndUnknownAuthentication() async throws {
        for (created, authenticated) in [(false, false), (nil, false), (true, nil)] as [(Bool?, Bool?)] {
            let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            let suite = UUID().uuidString
            let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { preferences.removePersistentDomain(forName: suite) }
            preferences.set("99", forKey: "HolonMenu.managedDaemonPID.\(home.path)")
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.requests = []
                ServeURLProtocol.authenticationAvailable = authenticated
            }
            defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
            let (client, launcher) = serveClient(
                home: home.path, token: nil, processCreated: created, preferences: preferences
            )
            _ = try await client.start()
            do {
                _ = try await client.enableTailscaleServe()
                XCTFail("Uncertain provenance or authentication must fail closed")
            } catch {}
            let calls = await launcher.invocations()
            XCTAssertFalse(calls.contains { $0.arguments.contains("restart") })
            XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
            XCTAssertFalse(ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }.contains { $0.0 == "POST" })
        }
    }

    func testServePreparesAuthenticationOnlyForSessionCreatedDaemon() async throws {
        for address in ["127.0.0.1:7878", "0.0.0.0:9000", "[::]:9001"] {
            let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
            defer { try? FileManager.default.removeItem(at: home) }
            let suite = UUID().uuidString
            let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { preferences.removePersistentDomain(forName: suite) }
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.requests = []
                ServeURLProtocol.authenticationAvailable = false
                ServeURLProtocol.authenticateBearer = true
            }
            defer {
                ServeURLProtocol.lock.withLock {
                    ServeURLProtocol.authenticationAvailable = true
                    ServeURLProtocol.authenticateBearer = false
                }
            }
            let (client, launcher) = serveClient(
                address: address, home: home.path, token: nil,
                lanAddress: "192.168.1.10", desktopIntegration: false,
                processCreated: true, preferences: preferences
            )
            _ = try await client.start()
            _ = try await client.enableTailscaleServe()
            let calls = await launcher.invocations()
            XCTAssertEqual(calls.first { $0.arguments.contains("restart") }?.arguments, [
                "daemon", "restart", "--json",
                "--token-file", home.appendingPathComponent("control.token").path,
            ])
            let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
            XCTAssertEqual(requests.map { $0.0 }, ["GET", "GET", "POST"])
            XCTAssertNil(requests[0].2)
            XCTAssertNotNil(requests[1].2)
            XCTAssertNotNil(requests[2].2)
            let attributes = try FileManager.default.attributesOfItem(
                atPath: home.appendingPathComponent("control.token").path
            )
            XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, 0o600)
        }
    }

    func testServeRejectsExpiredSessionProcessProvenance() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, launcher) = serveClient(home: home.path, token: nil, processCreated: true)
        _ = try await client.start()
        await launcher.replaceResult(daemonResult("""
                {"ok":true,"state":"running","healthy":true,"home_dir":"\(home.path)",
                "socket_path":"/tmp/holon.sock","http_addr":"127.0.0.1:7878",
                "desired_running":true,"control_connectivity":true,
                "executable_path":"/opt/holon","pid":100,"message":"Replaced"}
                """))
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("Expired process provenance must fail closed")
        } catch {}
        let calls = await launcher.invocations()
        XCTAssertFalse(calls.contains { $0.arguments.contains("restart") })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
        XCTAssertFalse(ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }.contains { $0.0 == "POST" })
    }

    func testServeRejectsAuthenticationStillDisabledAfterManagedRestart() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: home) }
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, _) = serveClient(home: home.path, token: nil, processCreated: true)
        _ = try await client.start()
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("Authentication must be verified before POST")
        } catch {}
        XCTAssertFalse(ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }.contains { $0.0 == "POST" })
    }

    func testServeDoesNotClaimExternalDaemonReturnedByMenuStart() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, launcher) = serveClient(home: home.path, token: nil, processCreated: false, preferences: preferences)
        // daemon start can return the already-running same-binary process.
        _ = try await client.start()
        XCTAssertNil(preferences.string(forKey: "HolonMenu.managedDaemonPID.\(home.path)"))
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("A start result must not grant ownership or authorize auth preparation")
        } catch {
            XCTAssertEqual(error.localizedDescription, L10n.text("This daemon is externally managed or its ownership is unknown, or existing credentials conflict with disabled control authentication; an explicit daemon configuration change is required."))
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("restart") })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertFalse(requests.contains { $0.0 == "POST" })
    }

    func testServeDisabledControlAuthenticationDoesNotReplaceConfiguredCredential() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, launcher) = serveClient(home: home.path, token: "existing-token", processCreated: true)
        _ = try await client.start()
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("Disabled control authentication must not be silently overridden")
        } catch {
            XCTAssertEqual(error.localizedDescription, L10n.text("This daemon is externally managed or its ownership is unknown, or existing credentials conflict with disabled control authentication; an explicit daemon configuration change is required."))
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("restart") })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
    }

    func testServeMissingAuthenticationDoesNotRestartUnknownSameBinaryDaemon() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, launcher) = serveClient(home: home.path, token: nil)
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("Unknown ownership must not be inferred from executable path")
        } catch {
            XCTAssertEqual(error.localizedDescription, L10n.text("This daemon is externally managed or its ownership is unknown, or existing credentials conflict with disabled control authentication; an explicit daemon configuration change is required."))
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("restart") })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("control.token").path))
    }

    func testServeMissingAuthenticationDoesNotRestartExternalDaemon() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
        }
        defer { ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true } }
        let (client, launcher) = serveClient(token: nil, daemonExecutable: "/external/holon")
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("External daemon must not be restarted")
        } catch {
            XCTAssertEqual(error.localizedDescription, L10n.text("This daemon is externally managed or its ownership is unknown, or existing credentials conflict with disabled control authentication; an explicit daemon configuration change is required."))
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("restart") })
        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertFalse(requests.contains { $0.0 == "POST" })
    }

    func testDisableServeOnlyRemovesHolonRootRule() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.responseCode = 200
        }
        let (client, launcher) = serveClient()
        let status = try await client.tailscaleStatus()
        XCTAssertTrue(status.desiredEnabled)
        XCTAssertFalse(status.serving)
        _ = try await client.enableTailscaleServe()
        _ = try await client.disableTailscaleServe()
        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertEqual(requests.map { "\($0.0) \($0.1)" }, [
            "GET /api/control/network/tailscale/serve",
            "GET /api/control/network/tailscale/serve",
            "POST /api/control/network/tailscale/serve/enable",
            "POST /api/control/network/tailscale/serve/disable"
        ])
        XCTAssertTrue(requests.allSatisfy { $0.2 == "Bearer test-token" })
        let invocations = await launcher.invocations()
        XCTAssertTrue(invocations.allSatisfy { $0.arguments == ["daemon", "status", "--json"] })
    }

    func testServeControlUsesLoopbackWhenDaemonReportsStaleLANAddress() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.responseCode = 200
        }
        let (client, _) = serveClient(address: "192.168.11.2:7878")
        _ = try await client.tailscaleStatus()
        _ = try await client.enableTailscaleServe()
        _ = try await client.disableTailscaleServe()

        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertEqual(requests.map { $0.3?.absoluteString }, [
            "http://127.0.0.1:7878/api/control/network/tailscale/serve",
            "http://127.0.0.1:7878/api/control/network/tailscale/serve",
            "http://127.0.0.1:7878/api/control/network/tailscale/serve/enable",
            "http://127.0.0.1:7878/api/control/network/tailscale/serve/disable"
        ])
    }

    func testServeControlUsesIPv6LoopbackWhenDaemonOnlyListensOnIPv6() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.responseCode = 200
        }
        let (client, _) = serveClient(address: "[::]:7878")
        _ = try await client.tailscaleStatus()
        _ = try await client.enableTailscaleServe()
        _ = try await client.disableTailscaleServe()

        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertEqual(requests.map { $0.3?.absoluteString }, [
            "http://[::1]:7878/api/control/network/tailscale/serve",
            "http://[::1]:7878/api/control/network/tailscale/serve",
            "http://[::1]:7878/api/control/network/tailscale/serve/enable",
            "http://[::1]:7878/api/control/network/tailscale/serve/disable"
        ])
    }

    func testDisableServeRefusesUnrelatedRule() async throws {
        ServeURLProtocol.lock.withLock { ServeURLProtocol.responseCode = 409 }
        defer {
            ServeURLProtocol.lock.withLock { ServeURLProtocol.responseCode = 200 }
        }
        let (client, launcher) = serveClient()
        do {
            _ = try await client.disableTailscaleServe()
            XCTFail("Disabling an unrelated Serve rule must fail")
        } catch HolonCLIError.tailscaleServeConflict {
            // The other service is not managed by Holon.
        }
        do {
            _ = try await client.enableTailscaleServe()
            XCTFail("Enabling Holon Serve must not replace an unrelated rule")
        } catch HolonCLIError.tailscaleServeConflict {
            // The existing root rule belongs to another service.
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("off") })
        XCTAssertFalse(invocations.contains { $0.arguments.contains("--bg") })
    }

    private func externalRequiredStatus(home: String) -> HolonProcessResult {
        daemonResult(
            """
                {"ok":true,"state":"stale","healthy":false,"home_dir":"\(home)",
                 "socket_path":"/tmp/holon.sock","http_addr":"127.0.0.1:7878",
                 "web_url":"http://127.0.0.1:7878","desired_running":true,"pid":42,
                 "control_connectivity":false,"message":"stale daemon state detected",
                 "desired_serve":{"source":"profile","schema_version":1,"access":"local",
                   "listen":"127.0.0.1:7878","desktop_integration":true,
                   "authentication":{"mode":"external_required"},
                   "control_auth_mode":"auto"}}
                """,
            status: "blocked",
            error: "the daemon left stale state files behind; inspect them before clearing",
            terminationStatus: 21
        )
    }

    private func approvedTokenFile(in home: URL) throws -> URL {
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        let path = home.appendingPathComponent("approved.token")
        XCTAssertTrue(FileManager.default.createFile(
            atPath: path.path, contents: Data("approved-control-token".utf8),
            attributes: [.posixPermissions: 0o600]
        ))
        return path
    }

    func testExternalRequiredStartUsesHistoricApprovedTokenFile() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        preferences.set(
            tokenFile.path,
            forKey: "HolonMenu.remoteAuthenticationApproved.\(home.path)"
        )
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: [:]
        )

        let status = try await client.start()

        XCTAssertEqual(status.desiredServe?.requiresExternalAuthentication, true)
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "start", "--json", "--token-file", tokenFile.path,
        ])
        XCTAssertEqual(
            preferences.string(forKey: "HolonMenu.remoteAuthenticationApproved.\(home.path)"),
            tokenFile.path
        )
    }

    func testEnvironmentControlTokenWinsOverApprovedTokenFileForStart() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        preferences.set(
            tokenFile.path,
            forKey: "HolonMenu.remoteAuthenticationApproved.\(home.path)"
        )
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: ["HOLON_CONTROL_TOKEN": "env-token"]
        )

        let status = try await client.start()

        XCTAssertEqual(status.desiredServe?.requiresExternalAuthentication, true)
        let invocations = await launcher.invocations()
        // The menu's HTTP control requests use the environment token, so the
        // daemon must not be started with a competing --token-file.
        XCTAssertEqual(invocations.last?.arguments, ["daemon", "start", "--json"])
    }

    func testEnvironmentControlTokenWinsOverApprovedTokenFileForLAN() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        preferences.set(
            tokenFile.path,
            forKey: "HolonMenu.remoteAuthenticationApproved.\(home.path)"
        )
        preferences.set("99", forKey: "HolonMenu.managedDaemonPID.\(home.path)")
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
            ServeURLProtocol.authenticateBearer = true
        }
        defer {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.authenticationAvailable = true
                ServeURLProtocol.authenticateBearer = false
            }
        }
        let (client, launcher) = serveClient(
            home: home.path, token: nil, lanAddress: "192.168.1.20",
            desktopIntegration: false, preferences: preferences,
            environment: ["HOLON_CONTROL_TOKEN": "env-token"]
        )

        _ = try await client.enableLAN()
        var invocations = await launcher.invocations()
        // The restarted daemon inherits the environment token, so replaying the
        // approved file would split daemon and menu authentication.
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "restart", "--json", "--access", "lan", "--host", "192.168.1.20",
            "--listen", "0.0.0.0:7878", "--desktop-integration=false",
        ])
        XCTAssertFalse(FileManager.default.fileExists(
            atPath: home.appendingPathComponent("control.token").path
        ))

        // A stored approval for a daemon this menu owns must not override the
        // environment credential either.
        ServeURLProtocol.lock.withLock { ServeURLProtocol.authenticationAvailable = true }
        _ = try await client.disableLAN()
        invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "restart", "--json", "--access", "local",
            "--listen", "127.0.0.1:7878", "--desktop-integration=false",
        ])
        XCTAssertFalse(invocations.contains { $0.arguments.contains("--token-file") })
    }

    func testStartRejectsInsecureApprovedTokenFile() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o644], ofItemAtPath: tokenFile.path
        )
        preferences.set(
            tokenFile.path,
            forKey: "HolonMenu.remoteAuthenticationApproved.\(home.path)"
        )
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: [:]
        )

        do {
            _ = try await client.start()
            XCTFail("An approved token file readable by other users must not be replayed")
        } catch HolonCLIError.invalidLANTokenFile {
            // Expected: the approval is revalidated before every use.
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("--token-file") })
    }

    func testExternalRequiredStartWithoutApprovedCredentialFailsClearly() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: [:]
        )

        do {
            _ = try await client.start()
            XCTFail("A daemon that requires external credentials must not start implicitly")
        } catch HolonCLIError.controlCredentialsRequired {
            // Expected: the operator must supply a token file.
        }
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.map(\.arguments), [["daemon", "status", "--json"]])
    }

    func testSavedControlTokenFileDrivesExternalRequiredStart() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: [:]
        )

        try await client.setControlTokenFilePath(tokenFile.path)
        let saved = try await client.controlTokenFilePath()
        XCTAssertEqual(saved, tokenFile.path)

        _ = try await client.start()
        let invocations = await launcher.invocations()
        XCTAssertEqual(invocations.last?.arguments, [
            "daemon", "start", "--json", "--token-file", tokenFile.path,
        ])
    }

    func testBlockedStatusEnvelopeStillDecodesLifecycleView() async throws {
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: "/tmp/holon-stale"))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher
        )

        let status = try await client.status()

        XCTAssertEqual(status.state, .stale)
        XCTAssertEqual(status.desiredRunning, true)
        XCTAssertEqual(status.desiredServe?.requiresExternalAuthentication, true)
    }

    func testBlockedStatusWithoutDataSurfacesEnvelopeError() async throws {
        let launcher = RecordingProcessLauncher(result: .success(HolonProcessResult(
            terminationStatus: 21,
            stdout: Data("""
                {"schema_version":1,"command":"daemon.status","status":"blocked","data":null,
                 "error":{"kind":"daemon_unavailable","code":"daemon_unresponsive",
                   "message":"the daemon is running but its control surface is unresponsive",
                   "retryable":true}}
                """.utf8),
            stderr: Data()
        )))
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher
        )

        do {
            _ = try await client.status()
            XCTFail("A blocked status without a view must fail")
        } catch HolonCLIError.commandFailed(let code, let message, let retryable) {
            XCTAssertEqual(code, "daemon_unresponsive")
            XCTAssertEqual(message, "the daemon is running but its control surface is unresponsive")
            XCTAssertTrue(retryable)
        }
    }

    func testNonRetryableOccupiedSocketEnvelopePreservesRetryableFalse() async throws {
        let launcher = RecordingProcessLauncher(result: .success(HolonProcessResult(
            terminationStatus: 21,
            stdout: Data("""
                {"schema_version":1,"command":"daemon.start","status":"blocked","data":null,
                 "error":{"kind":"precondition","code":"daemon_socket_occupied",
                   "message":"the control socket is occupied by a non-Holon process; inspect the socket path before clearing it",
                   "retryable":false}}
                """.utf8),
            stderr: Data()
        )))
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher
        )

        do {
            _ = try await client.status()
            XCTFail("A non-retryable occupied socket envelope must fail")
        } catch HolonCLIError.commandFailed(let code, let message, let retryable) {
            XCTAssertEqual(code, "daemon_socket_occupied")
            XCTAssertEqual(
                message,
                "the control socket is occupied by a non-Holon process; inspect the socket path before clearing it"
            )
            XCTAssertFalse(retryable)
        }
    }

    func testApprovalFromAnotherDaemonHomeIsNotReplayed() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let otherHome = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer {
            try? FileManager.default.removeItem(at: home)
            try? FileManager.default.removeItem(at: otherHome)
        }
        let tokenFile = try approvedTokenFile(in: otherHome)
        preferences.set(
            tokenFile.path,
            forKey: "HolonMenu.remoteAuthenticationApproved.\(otherHome.path)"
        )
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences,
            environment: [:]
        )

        do {
            _ = try await client.start()
            XCTFail("An approval for another daemon home must not be replayed")
        } catch HolonCLIError.controlCredentialsRequired {
            // Expected: the approval is scoped to the reporting daemon home.
        }
        let invocations = await launcher.invocations()
        XCTAssertFalse(invocations.contains { $0.arguments.contains("--token-file") })
    }

    func testControlTokenFilePathRequiresAbsolutePathAndClearsApproval() async throws {
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let tokenFile = try approvedTokenFile(in: home)
        let launcher = RecordingProcessLauncher(
            result: .success(externalRequiredStatus(home: home.path))
        )
        let client = HolonCLIClient(
            executableURL: URL(fileURLWithPath: "/opt/holon"),
            launcher: launcher,
            preferences: preferences
        )
        let approvalKey = "HolonMenu.remoteAuthenticationApproved.\(home.path)"

        do {
            try await client.setControlTokenFilePath("relative.token")
            XCTFail("A relative token file path must be rejected")
        } catch HolonCLIError.invalidControlTokenPath {
            // Expected: the CLI resolves paths from its own working directory.
        }

        try await client.setControlTokenFilePath(tokenFile.path)
        XCTAssertEqual(preferences.string(forKey: approvalKey), tokenFile.path)

        try await client.setControlTokenFilePath("")
        XCTAssertNil(preferences.string(forKey: approvalKey))
    }

    func testEnvironmentControlTokenAuthenticatesServeControl() async throws {
        ServeURLProtocol.lock.withLock {
            ServeURLProtocol.requests = []
            ServeURLProtocol.authenticationAvailable = false
            ServeURLProtocol.authenticateBearer = true
        }
        defer {
            ServeURLProtocol.lock.withLock {
                ServeURLProtocol.requests = []
                ServeURLProtocol.authenticationAvailable = true
                ServeURLProtocol.authenticateBearer = false
            }
        }
        let (client, _) = serveClient(
            token: nil, environment: ["HOLON_CONTROL_TOKEN": "env-token"]
        )

        _ = try await client.tailscaleStatus()

        let requests = ServeURLProtocol.lock.withLock { ServeURLProtocol.requests }
        XCTAssertEqual(requests.last?.2, "Bearer env-token")
    }
}
