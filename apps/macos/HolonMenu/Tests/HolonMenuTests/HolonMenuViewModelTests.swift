import XCTest
@testable import HolonMenu

@MainActor
final class HolonMenuViewModelTests: XCTestCase {
    func testOpenWebRequestsAnAuthenticatedLocalURL() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.openWeb()
        let commands = await client.recordedCommands()
        XCTAssertEqual(commands, [.authenticatedWebURL])
    }

    func testPairingQRIsRequestedOnlyOnDemandAndCanBeHidden() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()
        XCTAssertNil(viewModel.pairingURL)
        await viewModel.enableLAN()
        await viewModel.showPairingCode()
        XCTAssertTrue(viewModel.pairingURL?.absoluteString.contains("#pair=") == true)
        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.last,
                       .pairingURL(URL(string: "http://192.168.1.20:7878")!))
        viewModel.hidePairingCode()
        XCTAssertNil(viewModel.pairingURL)
    }

    func testLANAddressIsDisplayedInsteadOfLoopback() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.enableLAN()
        XCTAssertEqual(viewModel.webAddressText, "http://192.168.1.20:7878")
        viewModel.stopPolling()
    }

    func testLANFailureRemainsVisibleAfterPollingRefresh() async {
        let client = FakeHolonClient(
            enableLANError: NSError(
                domain: "LAN test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "LAN restart failed"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        viewModel.requestLANAccess()
        XCTAssertTrue(viewModel.showLANConfirmation)
        await viewModel.enableLAN()
        await viewModel.refresh()

        XCTAssertFalse(viewModel.showLANConfirmation)
        XCTAssertEqual(viewModel.lanError, "LAN restart failed")
        XCTAssertNil(viewModel.lanURL)
        viewModel.stopPolling()
    }

    func testTailscaleFailureRemainsVisibleAfterPollingRefresh() async {
        let client = FakeHolonClient(
            enableTailscaleServeError: HolonCLIError.tailscaleServeConflict(
                "Tailscale Serve already exposes another service at /; leave its configuration unchanged."
            )
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()

        viewModel.requestTailscaleServe()
        XCTAssertTrue(viewModel.showTailscaleServeConfirmation)
        await viewModel.enableTailscaleServe()
        await viewModel.refresh()

        XCTAssertFalse(viewModel.showTailscaleServeConfirmation)
        XCTAssertEqual(
            viewModel.tailscaleError,
            L10n.text("Tailscale Serve already exposes another service at /; leave its configuration unchanged.")
        )
        XCTAssertEqual(viewModel.tailscaleStatus?.state, .connected)
        viewModel.stopPolling()
    }

    func testTailscaleProbeErrorClearsAfterSuccessfulRefresh() async {
        let client = FakeHolonClient(
            tailscaleStatusError: HolonCLIError.tailscaleServeConflict("Status probe failed")
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()
        XCTAssertEqual(viewModel.tailscaleError, "Status probe failed")
        XCTAssertNil(viewModel.tailscaleStatus)

        await client.setTailscaleStatusError(nil)
        await viewModel.refresh()
        XCTAssertNil(viewModel.tailscaleProbeError)
        XCTAssertNil(viewModel.tailscaleError)
        XCTAssertEqual(viewModel.tailscaleStatus?.state, .connected)
    }

    func testTailscaleUnavailableDoesNotReportProbeError() async {
        let client = FakeHolonClient(tailscaleStatus: HolonTailscaleStatus(
            state: .unavailable, hostname: nil, serveURL: nil,
            message: "Tailscale CLI not found (optional); install it or configure its path"
        ))
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()

        XCTAssertNil(viewModel.tailscaleError)
        XCTAssertEqual(viewModel.tailscaleStatus?.title, L10n.text("CLI not found (optional)"))
    }

    func testTailscaleServeRequiresConnectedKnownNonconflictingState() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        viewModel.requestTailscaleServe()
        XCTAssertFalse(viewModel.showTailscaleServeConfirmation)
        await viewModel.enableTailscaleServe()

        for state in [HolonTailscaleState.unavailable, .stopped, .loggedOut, .unknown, .serving] {
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: state, hostname: nil, serveURL: nil, message: state.rawValue,
                statusKnown: true, available: true, connected: true
            ))
            await viewModel.refresh()
            viewModel.requestTailscaleServe()
            XCTAssertFalse(viewModel.showTailscaleServeConfirmation, state.rawValue)
            await viewModel.enableTailscaleServe()
        }
        for (available, connected, known, conflict) in [
            (false, true, true, false), (true, false, true, false),
            (true, true, false, false), (true, true, true, true),
        ] {
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: .connected, hostname: nil, serveURL: nil, message: "Connected",
                conflict: conflict, statusKnown: known, available: available, connected: connected
            ))
            await viewModel.refresh()
            viewModel.requestTailscaleServe()
            XCTAssertFalse(viewModel.showTailscaleServeConfirmation)
            await viewModel.enableTailscaleServe()
        }
        let commands = await client.recordedCommands()
        XCTAssertFalse(commands.contains(.enableTailscaleServe))
        XCTAssertNil(viewModel.tailscaleError)
    }

    func testTailscaleRefreshRevokesConfirmationWhenNoLongerExecutable() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        for state in [HolonTailscaleState.unavailable, .stopped, .loggedOut, .unknown, .serving] {
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: .connected, hostname: nil, serveURL: nil, message: "Connected",
                statusKnown: true, available: true, connected: true
            ))
            await viewModel.refresh()
            viewModel.requestTailscaleServe()
            XCTAssertTrue(viewModel.showTailscaleServeConfirmation)
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: state, hostname: nil, serveURL: nil, message: state.rawValue,
                statusKnown: true, available: true, connected: true
            ))
            await viewModel.refresh()
            XCTAssertFalse(viewModel.showTailscaleServeConfirmation, state.rawValue)
        }
    }

    func testTailscaleRefreshRevokesConfirmationWhenBackendBooleanGateChanges() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        for (available, connected) in [(false, true), (true, false)] {
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: .connected, hostname: nil, serveURL: nil, message: "Connected",
                statusKnown: true, available: true, connected: true
            ))
            await viewModel.refresh()
            viewModel.requestTailscaleServe()
            XCTAssertTrue(viewModel.showTailscaleServeConfirmation)
            await client.setTailscaleStatus(HolonTailscaleStatus(
                state: .connected, hostname: nil, serveURL: nil, message: "Connected",
                statusKnown: true, available: available, connected: connected
            ))
            await viewModel.refresh()
            XCTAssertFalse(viewModel.showTailscaleServeConfirmation)
        }
    }

    func testTailscaleProbeFailureRevokesConfirmation() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()
        viewModel.requestTailscaleServe()
        XCTAssertTrue(viewModel.showTailscaleServeConfirmation)

        await client.setTailscaleStatusError(HolonCLIError.tailscaleServeConflict("Probe failed"))
        await viewModel.refresh()
        XCTAssertFalse(viewModel.showTailscaleServeConfirmation)
        await viewModel.enableTailscaleServe()
        let commands = await client.recordedCommands()
        XCTAssertFalse(commands.contains(.enableTailscaleServe))
    }

    func testTailscaleOperationErrorHasPriorityAndClearsOnSuccessfulRetry() async {
        let client = FakeHolonClient(
            enableTailscaleServeError: HolonCLIError.tailscaleServeConflict("Enable failed")
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()
        await viewModel.enableTailscaleServe()
        await client.setTailscaleStatusError(HolonCLIError.tailscaleServeConflict("Probe failed"))
        await viewModel.refresh()
        XCTAssertEqual(viewModel.tailscaleProbeError, "Probe failed")
        XCTAssertEqual(viewModel.tailscaleError, "Enable failed")

        await client.setTailscaleStatusError(nil)
        await viewModel.refresh()
        XCTAssertNil(viewModel.tailscaleProbeError)
        XCTAssertEqual(viewModel.tailscaleError, "Enable failed")

        await client.setEnableTailscaleServeError(nil)
        await viewModel.enableTailscaleServe()
        XCTAssertNil(viewModel.tailscaleOperationError)
        XCTAssertNil(viewModel.tailscaleError)
        XCTAssertEqual(viewModel.tailscaleStatus?.state, .serving)
    }

    func testBootstrapReplacesIncompatibleDesiredRuntime() async {
        let client = FakeHolonClient(
            currentStatus: HolonDaemonStatus(
                ok: true,
                state: .versionMismatch,
                healthy: false,
                homeDir: "/Users/holon/.holon",
                socketPath: "/tmp/holon.sock",
                httpAddr: "127.0.0.1:7878",
                webUrl: "http://127.0.0.1:7878",
                productVersion: nil,
                controlProtocolVersion: 0,
                lifecycleOwner: "standalone",
                executablePath: "/usr/local/bin/holon",
                desiredRunning: true,
                pid: 42,
                controlConnectivity: false,
                runtimeConfigFingerprint: nil,
                configFingerprintMatch: nil,
                message: "Runtime version mismatch."
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(
            Array(commands.prefix(3)),
            [.status, .lanURL, .launchAtLoginEnabled]
        )
        XCTAssertEqual(commands.last, .restart)
        XCTAssertEqual(viewModel.status?.state, .running)
    }

    private func daemonStatus(
        _ state: HolonDaemonLifecycleState,
        controlConnectivity: Bool,
        desiredRunning: Bool = true
    ) -> HolonDaemonStatus {
        HolonDaemonStatus(
            ok: true,
            state: state,
            healthy: state == .running || state == .degraded,
            homeDir: "/Users/holon/.holon",
            socketPath: "/tmp/holon.sock",
            httpAddr: "127.0.0.1:7878",
            webUrl: "http://127.0.0.1:7878",
            productVersion: "test",
            controlProtocolVersion: 1,
            lifecycleOwner: "standalone",
            executablePath: "/Applications/Holon.app/Contents/Resources/bin/holon",
            desiredRunning: desiredRunning,
            pid: 42,
            controlConnectivity: controlConnectivity,
            runtimeConfigFingerprint: nil,
            configFingerprintMatch: nil,
            message: state.title
        )
    }

    func testBootstrapStartsStaleDaemonWhenDesiredRunning() async {
        let client = FakeHolonClient(
            currentStatus: daemonStatus(.stale, controlConnectivity: false)
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertTrue(commands.contains(.start))
        XCTAssertFalse(commands.contains(.restart))
        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertNil(viewModel.lastError)
    }

    func testStaleDaemonWithoutDesiredRunningIsNotAutoStarted() async {
        let client = FakeHolonClient(
            currentStatus: daemonStatus(
                .stale,
                controlConnectivity: false,
                desiredRunning: false
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertFalse(commands.contains(.start))
        XCTAssertFalse(commands.contains(.restart))
    }

    func testDaemonControlUnavailableSkipsTailscaleProbeAndShowsWaitingState() async {
        for state in [HolonDaemonLifecycleState.stopped, .stale] {
            let client = FakeHolonClient(
                currentStatus: daemonStatus(state, controlConnectivity: false)
            )
            let viewModel = HolonMenuViewModel(client: client)

            await viewModel.refresh()

            XCTAssertNil(viewModel.tailscaleStatus, state.rawValue)
            XCTAssertNil(viewModel.tailscaleError, state.rawValue)
            XCTAssertEqual(viewModel.tailscaleTitle, L10n.text("Waiting for Holon to start"))
            XCTAssertEqual(
                viewModel.tailscaleMessage,
                L10n.text("Tailscale status is available after the Holon daemon starts.")
            )
            let commands = await client.recordedCommands()
            XCTAssertFalse(commands.contains(.tailscaleStatus), state.rawValue)
            viewModel.stopPolling()
        }
    }

    func testTailscaleProbeResumesAndReportsFailuresAfterDaemonStarts() async {
        let client = FakeHolonClient(
            currentStatus: daemonStatus(.stopped, controlConnectivity: false)
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.refresh()
        XCTAssertNil(viewModel.tailscaleStatus)

        await client.setCurrentStatus(daemonStatus(.running, controlConnectivity: true))
        await client.setTailscaleStatusError(HolonCLIError.tailscaleServeConflict("Probe failed"))
        await viewModel.refresh()

        XCTAssertEqual(viewModel.tailscaleError, "Probe failed")
        XCTAssertNil(viewModel.tailscaleStatus)
        XCTAssertEqual(viewModel.tailscaleTitle, L10n.text("Checking…"))
        let commands = await client.recordedCommands()
        XCTAssertTrue(commands.contains(.tailscaleStatus))
    }

    func testStartFailurePersistsAcrossRefreshesAndClearsOnSuccessfulRetry() async {
        let client = FakeHolonClient(
            currentStatus: daemonStatus(.stale, controlConnectivity: false),
            startError: NSError(
                domain: "Start test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Missing control token"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.start()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        for _ in 0..<3 {
            await viewModel.refresh()
            XCTAssertEqual(viewModel.lastError, "Missing control token")
            XCTAssertEqual(viewModel.status?.state, .stale)
        }

        await client.setStartError(nil)
        await viewModel.start()
        XCTAssertNil(viewModel.lastError)
        XCTAssertEqual(viewModel.status?.state, .running)
    }

    func testStartFailureCanBeDismissedWithoutAStatusChange() async {
        let client = FakeHolonClient(
            startError: NSError(
                domain: "Start test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Missing control token"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.start()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        await viewModel.refresh()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        viewModel.dismissLastError()
        XCTAssertNil(viewModel.lastError)
    }

    func testSuccessfulStopKeepsUnresolvedStartError() async {
        let client = FakeHolonClient(
            startError: NSError(
                domain: "Start test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Missing control token"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.start()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        await viewModel.stop()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        viewModel.dismissLastError()
        XCTAssertNil(viewModel.lastError)
    }

    func testProbeErrorsStayIndependentFromOperationErrors() async {
        let client = FakeHolonClient(
            startError: NSError(
                domain: "Start test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Start failed"]
            ),
            statusError: NSError(
                domain: "Status test",
                code: 2,
                userInfo: [NSLocalizedDescriptionKey: "Status probe failed"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)
        await viewModel.start()
        XCTAssertEqual(viewModel.lastError, "Start failed")

        await viewModel.refresh()
        XCTAssertEqual(viewModel.statusError, "Status probe failed")
        XCTAssertEqual(viewModel.lastError, "Start failed")
        XCTAssertNil(viewModel.tailscaleStatus)
    }

    func testControlTokenFileCanBeSavedAndReloaded() async {
        let client = FakeHolonClient()
        let viewModel = HolonMenuViewModel(client: client)
        viewModel.controlTokenFilePath = "/tmp/holon-control.token"

        await viewModel.saveControlTokenFilePath()

        XCTAssertNil(viewModel.controlTokenFileError)
        XCTAssertEqual(
            viewModel.controlTokenFileMessage,
            L10n.text("Saved. This daemon will use the token file at the next start or restart.")
        )
        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.last, .setControlTokenFilePath("/tmp/holon-control.token"))

        await viewModel.loadControlTokenFilePath()
        XCTAssertEqual(viewModel.controlTokenFilePath, "/tmp/holon-control.token")
    }

    func testUnrelatedSuccessKeepsUnresolvedDaemonOperationError() async {
        let client = FakeHolonClient(
            startError: NSError(
                domain: "Start test",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Missing control token"]
            )
        )
        let viewModel = HolonMenuViewModel(client: client)

        await viewModel.start()
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        // An unrelated successful operation must not clear the unresolved
        // daemon lifecycle error.
        await viewModel.setLaunchAtLogin(true)
        XCTAssertEqual(viewModel.lastError, "Missing control token")

        viewModel.dismissLastError()
        XCTAssertNil(viewModel.lastError)
    }

    func testConcurrentAndRepeatedBootstrapCallsRunSingleReconciliation() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            statusDelay: .milliseconds(25),
            startDelay: .milliseconds(25)
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(retryDelays: [.milliseconds(10)]),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        let first = Task { await viewModel.bootstrap() }
        let second = Task { await viewModel.bootstrap() }
        await first.value
        await second.value
        viewModel.stopPolling()

        let commandsAfterConcurrent = await client.recordedCommands()
        XCTAssertEqual(commandsAfterConcurrent.filter { $0 == .start }.count, 1)
        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertEqual(viewModel.status?.healthy, true)

        await viewModel.bootstrap()
        let commandsAfterRepeat = await client.recordedCommands()
        XCTAssertEqual(commandsAfterRepeat, commandsAfterConcurrent)
    }

    func testBootstrapRecoversAfterInitialStatusProbeFailure() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            statusResults: [
                .failure(
                    HolonCLIError.processFailed(
                        command: ["holon", "daemon", "status", "--json"],
                        terminationStatus: 1,
                        stderr: "transient boot error"
                    )
                ),
                .success(stale),
            ]
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .status }.count, 2)
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertEqual(viewModel.status?.healthy, true)
        XCTAssertNil(viewModel.statusError)
        XCTAssertNil(viewModel.lastError)
    }

    func testBootstrapStopsRetryingAfterStatusProbeBudgetExhausted() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            fallbackStatusError: HolonCLIError.processFailed(
                command: ["holon", "daemon", "status", "--json"],
                terminationStatus: 1,
                stderr: "daemon unreachable"
            )
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(5), .milliseconds(5)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .status }.count, 3)
        XCTAssertEqual(commands.filter { $0 == .start }.count, 0)
        XCTAssertNil(viewModel.status)
        XCTAssertNotNil(viewModel.statusError)
    }

    func testBootstrapRecoversAfterInitialStartFailure() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            startResults: [
                .failure(
                    HolonCLIError.commandFailed(
                        code: "daemon_start_failed",
                        message: "transient start failure",
                        retryable: true
                    )
                ),
            ]
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .start }.count, 2)
        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertEqual(viewModel.status?.healthy, true)
        XCTAssertNil(viewModel.lastError)
    }

    func testBootstrapRecoversWhenDaemonBecomesRunningAfterTransientStartFailure() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let running = daemonStatus(.running, controlConnectivity: true)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            statusResults: [
                .success(stale),
                .success(running),
            ],
            startResults: [
                .failure(
                    HolonCLIError.commandFailed(
                        code: "daemon_start_failed",
                        message: "timed out waiting for healthy runtime",
                        retryable: true
                    )
                ),
            ]
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .status }.count, 2)
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
        XCTAssertEqual(viewModel.status?.state, .running)
        XCTAssertEqual(viewModel.status?.healthy, true)
        XCTAssertNil(viewModel.lastError)
    }

    func testBootstrapCancellationStopsRetriesAndDoesNotStartPolling() async throws {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            fallbackStartError: HolonCLIError.commandFailed(
                code: "daemon_lease_held",
                message: "another holon process is holding the daemon lifecycle lock; retry shortly",
                retryable: true
            )
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(retryDelays: [.seconds(60)]),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        let task = Task { await viewModel.bootstrap() }
        for _ in 0..<100 {
            let commands = await client.recordedCommands()
            if commands.contains(.start) {
                break
            }
            try await Task.sleep(for: .milliseconds(10))
        }

        task.cancel()
        await task.value

        XCTAssertFalse(viewModel.isBootstrapping)
        XCTAssertFalse(viewModel.isPolling)
        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
    }

    func testBootstrapStopsSafelyOnOccupiedSocketWithoutRetrying() async {
        var occupied = daemonStatus(.stale, controlConnectivity: false)
        occupied.message = "control socket is occupied by a non-Holon process"
        let occupiedMessage =
            "the control socket is occupied by a non-Holon process; inspect the socket path before clearing it"
        let client = ScriptedHolonClient(
            currentStatus: occupied,
            fallbackStartError: HolonCLIError.commandFailed(
                code: "daemon_socket_occupied",
                message: occupiedMessage,
                retryable: false
            )
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
        XCTAssertEqual(commands.filter { $0 == .restart }.count, 0)
        XCTAssertEqual(viewModel.status?.state, .stale)
        XCTAssertEqual(viewModel.lastError, occupiedMessage)
    }

    func testBootstrapStopsSafelyOnDegradedDaemonWithoutCleanupOrRestart() async {
        var degraded = daemonStatus(.degraded, controlConnectivity: false)
        degraded.healthy = false
        degraded.message = "runtime process is alive, but the control surface is unavailable"
        let client = ScriptedHolonClient(currentStatus: degraded)
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .status }.count, 1)
        XCTAssertEqual(commands.filter { $0 == .start }.count, 0)
        XCTAssertEqual(commands.filter { $0 == .restart }.count, 0)
        XCTAssertEqual(viewModel.status?.state, .degraded)
        XCTAssertEqual(viewModel.status?.healthy, false)
        XCTAssertEqual(
            viewModel.status?.message,
            "runtime process is alive, but the control surface is unavailable"
        )
    }

    func testBootstrapStopsSafelyOnControlCredentialsRequiredWithoutRetrying() async {
        let stale = daemonStatus(.stale, controlConnectivity: false)
        let client = ScriptedHolonClient(
            currentStatus: stale,
            fallbackStartError: HolonCLIError.controlCredentialsRequired
        )
        let viewModel = HolonMenuViewModel(
            client: client,
            startupRecoveryPolicy: HolonStartupRecoveryPolicy(
                retryDelays: [.milliseconds(10), .milliseconds(10)]
            ),
            pollingIntervalNanoseconds: 60_000_000_000
        )
        defer { viewModel.stopLifecycleTasks() }

        await viewModel.bootstrap()
        viewModel.stopPolling()

        let commands = await client.recordedCommands()
        XCTAssertEqual(commands.filter { $0 == .start }.count, 1)
        XCTAssertEqual(
            viewModel.lastError,
            HolonCLIError.controlCredentialsRequired.localizedDescription
        )
    }
}

private actor ScriptedHolonClient: HolonDesiredStateClient {
    enum Command: Equatable, Sendable {
        case status
        case start
        case stop
        case restart
        case launchAtLoginEnabled
        case tailscaleStatus
        case lanURL
    }

    private(set) var commands: [Command] = []
    private var currentStatus: HolonDaemonStatus
    private var statusQueue: [Result<HolonDaemonStatus, Error>]
    private var startQueue: [Result<HolonDaemonStatus, Error>]
    private var restartQueue: [Result<HolonDaemonStatus, Error>]
    private let fallbackStatusError: Error?
    private let fallbackStartError: Error?
    private let statusDelay: Duration?
    private let startDelay: Duration?

    init(
        currentStatus: HolonDaemonStatus,
        statusResults: [Result<HolonDaemonStatus, Error>] = [],
        startResults: [Result<HolonDaemonStatus, Error>] = [],
        restartResults: [Result<HolonDaemonStatus, Error>] = [],
        fallbackStatusError: Error? = nil,
        fallbackStartError: Error? = nil,
        statusDelay: Duration? = nil,
        startDelay: Duration? = nil
    ) {
        self.currentStatus = currentStatus
        self.statusQueue = statusResults
        self.startQueue = startResults
        self.restartQueue = restartResults
        self.fallbackStatusError = fallbackStatusError
        self.fallbackStartError = fallbackStartError
        self.statusDelay = statusDelay
        self.startDelay = startDelay
    }

    func status() async throws -> HolonDaemonStatus {
        commands.append(.status)
        if let statusDelay {
            try await Task.sleep(for: statusDelay)
        }
        if !statusQueue.isEmpty {
            let value = try statusQueue.removeFirst().get()
            currentStatus = value
            return value
        }
        if let fallbackStatusError {
            throw fallbackStatusError
        }
        return currentStatus
    }

    func start() async throws -> HolonDaemonStatus {
        commands.append(.start)
        if let startDelay {
            try await Task.sleep(for: startDelay)
        }
        if !startQueue.isEmpty {
            let value = try startQueue.removeFirst().get()
            currentStatus = value
            return value
        }
        if let fallbackStartError {
            throw fallbackStartError
        }
        currentStatus.state = .running
        currentStatus.healthy = true
        currentStatus.ok = true
        currentStatus.desiredRunning = true
        currentStatus.controlConnectivity = true
        currentStatus.pid = currentStatus.pid ?? 42
        currentStatus.message = "Holon runtime is running."
        return currentStatus
    }

    func stop() async throws -> HolonDaemonStatus {
        commands.append(.stop)
        currentStatus.state = .stopped
        currentStatus.healthy = false
        currentStatus.ok = true
        currentStatus.desiredRunning = false
        currentStatus.controlConnectivity = false
        currentStatus.message = "Holon runtime is stopped."
        return currentStatus
    }

    func restart() async throws -> HolonDaemonStatus {
        commands.append(.restart)
        if !restartQueue.isEmpty {
            let value = try restartQueue.removeFirst().get()
            currentStatus = value
            return value
        }
        currentStatus.state = .running
        currentStatus.healthy = true
        currentStatus.ok = true
        currentStatus.desiredRunning = true
        currentStatus.controlConnectivity = true
        currentStatus.pid = currentStatus.pid ?? 42
        currentStatus.message = "Holon runtime restarted."
        return currentStatus
    }

    func webURL() async throws -> URL {
        guard let url = currentStatus.webURL else {
            throw HolonCLIError.invalidWebAddress(currentStatus.httpAddr)
        }
        return url
    }

    func authenticatedWebURL() async throws -> URL {
        URL(string: "http://127.0.0.1:7878/login#pair=test-ticket")!
    }

    func pairingURL(for destination: URL) async throws -> URL {
        URL(string: "\(destination.absoluteString)/login#pair=test-ticket")!
    }

    func logsURL() async throws -> URL {
        currentStatus.logURL
    }

    func launchAtLoginEnabled() async throws -> Bool {
        commands.append(.launchAtLoginEnabled)
        return false
    }

    func setLaunchAtLoginEnabled(_ enabled: Bool) async throws {}

    func installCommandLineTool() async throws -> URL {
        URL(fileURLWithPath: "/Users/holon/.local/bin/holon")
    }

    func controlTokenFilePath() async throws -> String? {
        nil
    }

    func setControlTokenFilePath(_ path: String) async throws {}

    func tailscaleStatus() async throws -> HolonTailscaleStatus {
        commands.append(.tailscaleStatus)
        return HolonTailscaleStatus(
            state: .connected,
            hostname: "holon.example.ts.net",
            serveURL: nil,
            message: "Tailscale is connected; Serve is not enabled.",
            statusKnown: true,
            available: true,
            connected: true
        )
    }

    func enableTailscaleServe() async throws -> HolonTailscaleStatus {
        try await tailscaleStatus()
    }

    func disableTailscaleServe() async throws -> HolonTailscaleStatus {
        try await tailscaleStatus()
    }

    func lanURL() async throws -> URL? {
        commands.append(.lanURL)
        return nil
    }

    func enableLAN() async throws -> URL {
        URL(string: "http://192.168.1.20:7878")!
    }

    func disableLAN() async throws -> HolonDaemonStatus {
        currentStatus
    }

    func recordedCommands() -> [Command] {
        commands
    }
}
