import XCTest

/// Drives only the shipped UI. Fixture credentials never enter app launch arguments.
@MainActor
final class HolonUITests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    private func launch(language: String, dark: Bool, large: Bool) -> XCUIApplication {
        launch(language: language, dark: dark, large: large, resettingState: false)
    }

    /// Launches the app after asking it to clear its own state.
    ///
    /// The sweep shares one simulator, so a case that expects a clean
    /// install must say so instead of assuming it. The app owns the reset,
    /// so the case does not have to know where the state lives.
    private func launchClean(language: String, dark: Bool, large: Bool) -> XCUIApplication {
        launch(language: language, dark: dark, large: large, resettingState: true)
    }

    private func launch(language: String, dark: Bool, large: Bool,
                        resettingState: Bool) -> XCUIApplication {
        let app = XCUIApplication()
        var arguments = ["-AppleLanguages", "(\(language))", "-AppleLocale", language,
                         "-AppleInterfaceStyle", dark ? "Dark" : "Light"]
        if resettingState {
            arguments.append(TestingStateResetArgument.value)
        }
        app.launchArguments = arguments
        // The runner verifies the real simulator preference, not an app-only override.
        XCTAssertEqual(ProcessInfo.processInfo.environment["HOLON_UI_CONTENT_SIZE"],
                       large ? "accessibility-extra-extra-extra-large" : "large",
                       "The UI runner must configure and verify the system text size")
        XCTAssertEqual(ProcessInfo.processInfo.environment["HOLON_UI_APPEARANCE"], dark ? "dark" : "light",
                       "The UI runner must configure and verify the system appearance")
        app.launch()
        return app
    }

    /// Backspace bursts are unreliable; only clear fields that hold text.
    private func clearTextField(_ field: XCUIElement) {
        let existing = (field.value as? String) ?? ""
        if !existing.isEmpty {
            field.typeText(String(repeating: "\u{8}", count: existing.count + 8))
        }
    }

    /// Toggle and draft-edit state settles into the accessibility snapshot
    /// asynchronously; synchronous reads race on slow CI runners. Assert the
    /// settled state with a bounded wait, forwarding the caller's position.
    private func waitForEnabled(_ element: XCUIElement, timeout: TimeInterval = 10,
                                message: String = "Element must become enabled",
                                file: StaticString = #filePath, line: UInt = #line) {
        let enabled = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "isEnabled == true"), object: element)
        XCTAssertEqual(XCTWaiter.wait(for: [enabled], timeout: UIWaitScale.scaled(timeout)), .completed,
                       message, file: file, line: line)
    }

    private func waitForHittable(_ element: XCUIElement, timeout: TimeInterval = 10,
                                 file: StaticString = #filePath, line: UInt = #line) {
        let ready = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            element.exists && element.isEnabled && element.isHittable
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [ready], timeout: UIWaitScale.scaled(timeout)), .completed,
                       "The navigation control must be interactable, not merely in the hierarchy",
                       file: file, line: line)
    }

    private func waitForDisabled(_ element: XCUIElement, timeout: TimeInterval = 10,
                                 message: String = "Element must become disabled",
                                 file: StaticString = #filePath, line: UInt = #line) {
        // exists guard: an absent element reports isEnabled == false and would pass vacuously.
        let disabled = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "exists == true AND isEnabled == false"), object: element)
        XCTAssertEqual(XCTWaiter.wait(for: [disabled], timeout: UIWaitScale.scaled(timeout)), .completed,
                       message, file: file, line: line)
    }

    private func waitForValue(_ element: XCUIElement, _ value: String,
                              timeout: TimeInterval = 10,
                              file: StaticString = #filePath, line: UInt = #line) {
        let matched = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "value == %@", value), object: element)
        XCTAssertEqual(XCTWaiter.wait(for: [matched], timeout: UIWaitScale.scaled(timeout)), .completed,
                       file: file, line: line)
    }

    /// Types a pairing link into the address field and advances; the preview
    /// stays offline until the confirmation button is pressed.
    private func enterPairingPayload(_ app: XCUIApplication, payload: String) throws {
        let address = app.textFields["onboarding.address"]
        XCTAssertTrue(address.waitForExistence(timeout: UIWaitScale.scaled(10)))
        reveal(address, in: app)
        address.tap()
        address.typeText(payload)
        guard address.value as? String == payload else {
            XCTFail("Address field must hold the exact pairing payload")
            throw FixtureError.invalidEndpoint
        }
        let next = app.buttons["onboarding.checkAddress"]
        reveal(next, in: app)
        next.tap()
    }

    private func connectThroughPairing(_ app: XCUIApplication, endpoint: String) async throws {
        // Build/install can outlive the real ticket's two-minute lifetime.
        // Issue only at login; the app still redeems through shipped UI.
        let control = try XCTUnwrap(URL(string: required("NODE_CONTROL_URL")))
        let api = try XCTUnwrap(URL(string: endpoint))
        guard control.scheme == "http", control.host == "127.0.0.1",
              api.scheme == control.scheme, api.host == control.host, control.port == api.port,
              control.path == "/fixture/node-availability",
              api.path.hasSuffix("/api"), var components = URLComponents(url: api, resolvingAgainstBaseURL: false) else {
            throw FixtureError.invalidEndpoint
        }
        var request = URLRequest(url: control.deletingLastPathComponent().appendingPathComponent("pairing-ticket"))
        request.httpMethod = "POST"
        request.timeoutInterval = 10
        request.setValue("Bearer " + (try required("NODE_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
        let (data, response) = try await URLSession.shared.data(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else {
            XCTFail("The isolated fixture must issue a fresh pairing ticket")
            throw FixtureError.missingInput
        }
        struct PairingTicket: Decodable { let ticket: String }
        let code = try JSONDecoder().decode(PairingTicket.self, from: data).ticket
        guard code.count == 64, code.allSatisfy(\.isHexDigit) else {
            throw FixtureError.missingInput
        }
        components.path = String(components.path.dropLast(4)) + "/login"
        components.fragment = "pair=" + code
        try enterPairingPayload(app, payload: try XCTUnwrap(components.string))
        let target = app.staticTexts["onboarding.pairingTarget"]
        XCTAssertTrue(target.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(target.label, endpoint + "/")
        let permission = app.switches["onboarding.pairingHTTP"]
        reveal(permission, in: app)
        permission.switches.firstMatch.tap()
        let confirm = app.buttons["onboarding.confirmPairing"]
        reveal(confirm, in: app)
        waitForEnabled(confirm, message: "Only HTTP confirmation may gate pairing")
        confirm.tap()
    }

    /// Login stops at the data-sharing prompt before any connection activity;
    /// restored sessions re-review the same consent at the in-app gate.
    private func approveSharingConsent(_ app: XCUIApplication) {
        let consent = app.switches["privacy.accept"]
        XCTAssertTrue(consent.waitForExistence(timeout: UIWaitScale.scaled(30)), "Login must stop at the sharing prompt before data")
        agreeToSharingConsent(app)
        let sheetProceed = app.buttons["privacy.continueLogin"]
        let proceed = sheetProceed.exists ? sheetProceed : app.buttons["privacy.continue"]
        reveal(proceed, in: app)
        waitForEnabled(proceed, message: "Consent must enable the continue action")
        proceed.tap()
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(30)),
                      "Agent home appears only after consent")
    }

    private func agreeToSharingConsent(_ app: XCUIApplication) {
        let consent = app.switches["privacy.accept"]
        let toggle = consent.switches.firstMatch
        // The identified row and its native switch have different hit regions.
        // Reveal and wait for the control that will actually receive the tap.
        reveal(toggle, in: app, fullyVisible: true)
        waitForHittable(toggle)
        XCTAssertEqual(consent.value as? String, "0", "Consent must never be preselected")
        recordConsentControls(consent, in: app, name: "consent-before-tap")
        defer {
            recordConsentControls(consent, in: app, name: "consent-after-tap")
        }
        toggle.tap()
        waitForValue(consent, "1")
    }

    /// Whitelist control metadata; never attach raw hierarchies or field values.
    private func controlState(_ element: XCUIElement) -> String {
        guard element.exists else { return "exists=false" }
        return "id=\(element.identifier) enabled=\(element.isEnabled) "
            + "hittable=\(element.isHittable) frame=\(element.frame)"
    }

    private func recordConsentControls(_ consent: XCUIElement, in app: XCUIApplication, name: String) {
        let child = consent.switches.firstMatch
        func state(_ element: XCUIElement) -> String {
            guard element.exists else { return "exists=false" }
            return "enabled=\(element.isEnabled) hittable=\(element.isHittable) frame=\(element.frame)"
        }
        func value(_ element: XCUIElement) -> String {
            guard element.exists, let value = element.value as? String,
                  value == "0" || value == "1" else { return "unavailable" }
            return value
        }
        let summary = "parent: \(state(consent)) value=\(value(consent)); "
            + "child: \(state(child)) value=\(value(child)); "
            + "continueLogin: \(state(app.buttons["privacy.continueLogin"])); "
            + "continue: \(state(app.buttons["privacy.continue"]))"
        // CI deliberately keeps authenticated UI bundles private. Emit only this
        // allowlisted state, never identifiers, labels, hierarchies or field values.
        print("Holon consent [\(name)]: \(summary)")
        let attachment = XCTAttachment(string: summary)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testPrivacyConsentCanBeWithdrawnAndExplicitlyRestored() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        try openSettings(app)
        let revoke = app.buttons["privacy.revoke"]
        reveal(revoke, in: app)
        XCTAssertTrue(app.links["privacy.policy"].exists || app.buttons["privacy.policy"].exists)
        revoke.tap()
        let review = app.buttons["privacy.review"]
        XCTAssertTrue(review.waitForExistence(timeout: UIWaitScale.scaled(5)))
        review.tap()
        let alert = app.alerts.firstMatch
        XCTAssertTrue(alert.waitForExistence(timeout: UIWaitScale.scaled(5)))
        XCTAssertTrue(alert.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "third-party AI")).firstMatch.exists)
        alert.buttons["privacy.agree"].firstMatch.tap()
        XCTAssertTrue(app.buttons["privacy.revoke"].waitForExistence(timeout: UIWaitScale.scaled(5)))
    }

    private func capture(_ app: XCUIApplication, _ name: String) {
        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private func assertConversationIdentity(_ app: XCUIApplication, chinese: Bool) throws {
        let name = try required("AGENT_NAME")
        let identity = app.descendants(matching: .any)["conversation.identity"].firstMatch
        XCTAssertTrue(identity.waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertTrue(identity.label.contains(name), "VoiceOver retains the full display name")
        let statuses = chinese ? ["运行中", "可运行", "等待中", "就绪", "需要输入", "已阻塞", "已停止"]
            : ["Running", "Runnable", "Waiting", "Ready", "Needs input", "Blocked", "Stopped"]
        let statusVisible = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in statuses.contains { identity.label.contains($0) } },
            object: identity)
        XCTAssertEqual(XCTWaiter.wait(for: [statusVisible], timeout: UIWaitScale.scaled(15)), .completed,
                       "Identity exposes an authoritative text status, not only an avatar expression")
        let more = app.buttons["conversation.more"]
        XCTAssertTrue(more.isHittable)
        XCTAssertFalse(more.label.isEmpty)
        XCTAssertGreaterThan(identity.frame.width, 0)
        XCTAssertLessThanOrEqual(identity.frame.maxX, more.frame.minX + 2,
                                 "A long title must not overlap the toolbar actions")
        more.tap()
        let work = app.buttons["conversation.work"], files = app.buttons["conversation.files"]
        XCTAssertTrue(work.waitForExistence(timeout: UIWaitScale.scaled(5)))
        XCTAssertTrue(files.waitForExistence(timeout: UIWaitScale.scaled(5)))
        XCTAssertFalse(work.label.isEmpty); XCTAssertFalse(files.label.isEmpty)
        let privacyInfo = app.buttons["conversation.privacyInfo"]
        XCTAssertTrue(privacyInfo.waitForExistence(timeout: UIWaitScale.scaled(5)))
        privacyInfo.tap()
        let closePrivacy = app.buttons["privacy.aiInfo.close"]
        XCTAssertTrue(closePrivacy.waitForExistence(timeout: UIWaitScale.scaled(5)))
        closePrivacy.tap()
        let options = app.buttons["sending.options"]
        XCTAssertTrue(options.isHittable)
        XCTAssertGreaterThanOrEqual(options.frame.minY, app.navigationBars.firstMatch.frame.maxY,
                                    "Composer options belong to the composer, not the title")
        options.tap()
        let model = app.buttons["sending.model"]
        XCTAssertTrue(model.waitForExistence(timeout: UIWaitScale.scaled(5)))
        model.tap()
        let closeModels = app.buttons["sending.model.close"]
        XCTAssertTrue(closeModels.waitForExistence(timeout: UIWaitScale.scaled(5)))
        closeModels.tap()
    }

    private func openModelSettings(_ app: XCUIApplication) {
        let options = app.buttons["sending.options"]
        XCTAssertTrue(options.waitForExistence(timeout: UIWaitScale.scaled(10)))
        options.tap()
        let model = app.buttons["sending.model"]
        XCTAssertTrue(model.waitForExistence(timeout: UIWaitScale.scaled(5)))
        model.tap()
    }

    private func openConversationWork(_ app: XCUIApplication) {
        let more = app.buttons["conversation.more"]
        XCTAssertTrue(more.waitForExistence(timeout: UIWaitScale.scaled(15)))
        more.tap()
        let work = app.buttons["conversation.work"]
        XCTAssertTrue(work.waitForExistence(timeout: UIWaitScale.scaled(5)))
        waitForEnabled(work)
        work.tap()
    }

    private func openConversationFiles(_ app: XCUIApplication) {
        let more = app.buttons["conversation.more"]
        XCTAssertTrue(more.waitForExistence(timeout: UIWaitScale.scaled(30)))
        more.tap()
        let files = app.buttons["conversation.files"]
        XCTAssertTrue(files.waitForExistence(timeout: UIWaitScale.scaled(5)))
        waitForEnabled(files)
        files.tap()
    }

    private func assertAgentModelRoundTrip(_ app: XCUIApplication) throws {
        let close = app.buttons["sending.model.close"]
        let effective = app.staticTexts["sending.model.effective"]
        let apply = app.buttons["sending.model.apply"]
        func waitForModel(_ suffix: String) {
            let predicate = NSPredicate { _, _ in effective.exists && effective.label.hasSuffix(suffix) }
            XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: predicate, object: nil)],
                                         timeout: UIWaitScale.scaled(15)), .completed)
        }
        func choose(_ label: String) {
            let picker = app.descendants(matching: .any)["sending.model.options"].firstMatch
            XCTAssertTrue(picker.waitForExistence(timeout: UIWaitScale.scaled(8)))
            reveal(picker, in: app)
            picker.tap()
            let choice = app.buttons[label].firstMatch
            XCTAssertTrue(choice.waitForExistence(timeout: UIWaitScale.scaled(5)))
            choice.tap()
        }
        openModelSettings(app)
        waitForModel("/fixture-model")
        choose("Fixture alternate model")
        waitForModel("/fixture-model")
        reveal(apply, in: app); apply.tap()
        waitForModel("/fixture-alternate")
        close.tap(); openModelSettings(app)
        waitForModel("/fixture-alternate")
        choose("Auto (runtime default)")
        reveal(apply, in: app); apply.tap()
        waitForModel("/fixture-model")
        close.tap(); openModelSettings(app)
        waitForModel("/fixture-model")
        close.tap()
    }

    /// The unobscured area a control must reach before it is interacted with.
    private func viewport(for element: XCUIElement, in app: XCUIApplication) -> CGRect {
        let window = app.windows.firstMatch.frame
        let navigation = app.navigationBars.firstMatch
        let tabs = app.tabBars.firstMatch
        let keyboard = app.keyboards.firstMatch
        let top = navigation.exists ? max(window.minY, navigation.frame.maxY) : window.minY
        var bottom = tabs.exists ? min(window.maxY, tabs.frame.minY) : window.maxY
        // Docked search bars are handled by the static reserve below:
        // iOS 26 drops the floating bar's AX node between snapshots, and
        // asking for its frame — directly or through a query predicate —
        // has both aborted tests and crashed the runner outright.
        let composer = app.otherElements["sending.composer"].firstMatch
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        // Conversation content scrolls UNDER the floating composer, so
        // the bottom clamp must apply to every target that is not a
        // composer child. Membership is decided by identifier equality,
        // never frame geometry: r9 proved a frame comparison misreads
        // content scrolled beneath the composer (link top below composer
        // top) as a child, skips the clamp, and taps the composer's text
        // field instead of the link.
        let targetID = element.exists ? element.identifier : ""
        let insideComposer = !targetID.isEmpty && composer.exists
            && composer.descendants(matching: .any).matching(
                NSPredicate(format: "identifier == %@", targetID)
            ).count > 0
        if !insideComposer && composer.exists && !composer.frame.isEmpty && editor.exists && editor.isHittable {
            bottom = min(bottom, composer.frame.minY)
        }
        if keyboard.exists {
            bottom = min(bottom, keyboard.frame.minY)
            // The keyboard's AX frame excludes its input assistant overlay.
            let assistant = app.otherElements["SystemInputAssistantView"].firstMatch
            if assistant.exists && !assistant.frame.isEmpty {
                bottom = min(bottom, assistant.frame.minY)
            }
        }
        // A docked search bar floats over rows near the bottom, and a row
        // behind it can still report as hittable. Plain existence is a
        // single snapshot read that stays safe when the node transiently
        // drops; reserve the bar's resting zone instead of probing its
        // live frame.
        if app.searchFields.firstMatch.exists {
            bottom -= 96
        }
        return CGRect(x: window.minX, y: top, width: window.width, height: max(0, bottom - top))
    }

    private func contained(_ frame: CGRect, in viewport: CGRect, fullyVisible: Bool) -> Bool {
        !frame.isEmpty && (fullyVisible ? viewport.contains(frame)
            : viewport.contains(CGPoint(x: frame.midX, y: frame.midY)))
    }

    /// Scroll a control into the viewport without asserting anything.
    ///
    /// Seeking and asserting are separate on purpose: content that is still
    /// rendering (an image the Agent has not materialized yet) never reached
    /// the viewport, and reporting that as "present but offscreen" mislabels
    /// a missing element as an obscured one. Callers that legitimately wait
    /// for content seek first, assert existence, then reveal.
    @discardableResult
    private func seek(_ element: XCUIElement, in app: XCUIApplication,
                      fullyVisible: Bool = false) -> Bool {
        for _ in 0..<40 {
            let viewport = viewport(for: element, in: app)
            guard viewport.height > 0 else { break }
            if element.exists && element.isHittable
                && contained(element.frame, in: viewport, fullyVisible: fullyVisible) {
                return true
            }
            // Form rows are lazy; small drags load them without skipping the target.
            var distance = viewport.height * 0.3
            if element.exists {
                let frame = element.frame
                // Lazy rows may exist before their frame is laid out.
                if frame.isEmpty {
                    distance = viewport.height * 0.3
                } else if frame.maxY > viewport.maxY {
                    distance = frame.maxY - viewport.maxY + 8
                } else if frame.minY < viewport.minY {
                    distance = frame.minY - viewport.minY - 8
                }
            }
            let magnitude = min(viewport.height * 0.3, max(96, abs(distance)))
            let delta = distance < 0 ? -magnitude : magnitude
            let start = app.coordinate(withNormalizedOffset: .zero)
                .withOffset(CGVector(dx: viewport.midX, dy: viewport.midY))
            // XCUI coordinates replace their offset rather than adding to it.
            // Keep x fixed so revealing a row is a genuinely vertical gesture.
            let end = app.coordinate(withNormalizedOffset: .zero)
                .withOffset(CGVector(dx: viewport.midX, dy: viewport.midY - delta))
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow,
                        thenHoldForDuration: 0.1)
        }
        // Existence is the caller's assertion. A control that has not
        // rendered yet must not read as one that is present but offscreen.
        return element.exists && element.isHittable
            && contained(element.frame, in: viewport(for: element, in: app),
                         fullyVisible: fullyVisible)
    }

    private func reveal(_ element: XCUIElement, in app: XCUIApplication,
                        fullyVisible: Bool = false,
                        file: StaticString = #filePath, line: UInt = #line) {
        if seek(element, in: app, fullyVisible: fullyVisible) { return }
        // Content the Agent materializes after the fact may still be
        // rendering, so keep a bounded grace window before judging geometry.
        guard element.waitForExistence(timeout: UIWaitScale.scaled(10)) else {
            capture(app, "unreachable-control")
            XCTFail("Tap target never appeared: existence never became true while seeking it into view",
                    file: file, line: line)
            return
        }
        guard element.isHittable,
              contained(element.frame, in: viewport(for: element, in: app),
                        fullyVisible: fullyVisible) else {
            capture(app, "unreachable-control")
            XCTFail("Tap target exists but did not settle inside the unobscured viewport",
                    file: file, line: line)
            return
        }
    }

    private func required(_ key: String) throws -> String {
        let value = ProcessInfo.processInfo.environment["HOLON_UI_" + key] ?? ""
        guard !value.isEmpty, !value.hasPrefix("$(") else {
            XCTFail("Missing fixture input HOLON_UI_\(key); authenticated coverage cannot skip.")
            throw FixtureError.missingInput
        }
        return value
    }

    private enum FixtureError: Error { case missingInput, invalidEndpoint, settingsNotReady }

    private func openSettings(_ app: XCUIApplication) throws {
        // Cache restoration can replace a transient Home with a conversation.
        // Keep following the current route until Settings itself is ready.
        let home = app.buttons["settings.open"]
        let conversation = app.buttons["conversation.more"]
        let destination = app.buttons["settings.connection"]
        let route = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            if destination.exists && destination.isHittable { return true }
            // The menu identifies the route; only the Back button needs to be hittable.
            if conversation.exists {
                let back = app.navigationBars.buttons.matching(
                    NSPredicate(format: "identifier != %@", "conversation.more"))
                    .allElementsBoundByIndex.first { $0.exists && $0.isEnabled && $0.isHittable }
                back?.tap()
            } else if home.exists && home.isEnabled && home.isHittable {
                home.tap()
            }
            return false
        }, object: nil)
        guard XCTWaiter.wait(for: [route], timeout: UIWaitScale.scaled(30)) == .completed else {
            let controls = app.navigationBars.buttons.allElementsBoundByIndex.map { controlState($0) }
            let attachment = XCTAttachment(string: controls.joined(separator: "\n"))
            attachment.name = "settings-navigation-controls"
            attachment.lifetime = .keepAlways
            add(attachment)
            XCTFail("Settings must finish opening before revealing its controls")
            // Async tests can continue after an assertion; do not operate on the wrong page.
            throw FixtureError.settingsNotReady
        }
    }

    private func openDiagnostics(_ app: XCUIApplication) {
        let open = app.buttons["diagnostics.open"]
        reveal(open, in: app, fullyVisible: true)
        open.tap()
        XCTAssertTrue(app.buttons["diagnostics.prepare"].waitForExistence(timeout: UIWaitScale.scaled(10)))
    }

    func testDisconnectedEnglishLight() throws {
        try disconnected(language: "en", dark: false, large: false)
    }

    func testDisconnectedChineseDarkAccessibilitySize() throws {
        try disconnected(language: "zh-Hans", dark: true, large: true)
    }

    func testChineseDiagnosticsDarkAccessibilitySize() throws {
        let app = launch(language: "zh-Hans", dark: true, large: true)
        defer { app.terminate() }
        try openSettings(app)
        openDiagnostics(app)
        let allowlist = app.staticTexts[
            "仅包含连接状态与数量，不包含凭据、身份、地址、消息内容或原始错误。"]
        let prepare = app.buttons["diagnostics.prepare"]
        for element in [allowlist, prepare] {
            reveal(element, in: app, fullyVisible: true)
            XCTAssertTrue(element.exists)
            XCTAssertGreaterThan(element.frame.height, 0)
        }
        XCTAssertEqual(prepare.label, "生成诊断")
        capture(app, "zh-Hans-maximum-diagnostics-controls")
        try audit(app, name: "zh-Hans-maximum-diagnostics-controls")
    }

    func testPreparedDiagnosticsViewportCoverage() throws {
        let app = launch(language: "en", dark: false, large: true)
        defer { app.terminate() }
        try openSettings(app)
        openDiagnostics(app)
        app.buttons["diagnostics.prepare"].tap()
        XCTAssertTrue(app.staticTexts["diagnostics.report"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        continueAfterFailure = true
        defer { continueAfterFailure = false }

        recordDiagnosticsViewport(app, name: "large-diagnostics-top")
        try audit(app, name: "large-diagnostics-top")
        for element in [app.staticTexts["diagnostics.report"],
                        app.buttons["diagnostics.export"],
                        app.staticTexts["diagnostics.chooseAgent"]] {
            XCTAssertTrue(element.waitForExistence(timeout: UIWaitScale.scaled(10)))
            for _ in 0..<20 {
                let viewport = diagnosticsViewport(app)
                let frame = element.frame
                let fullRowFits = frame.height <= viewport.height
                let topIsVisible = !fullRowFits || frame.minY >= viewport.minY
                if element.isHittable && topIsVisible && frame.maxY <= viewport.maxY
                    && frame.maxY >= viewport.minY { break }
                // Bound each drag by the remaining distance; full swipes overshoot short rows.
                let distance = frame.maxY > viewport.maxY
                    ? frame.maxY - viewport.maxY + 8
                    : frame.minY - viewport.minY - 8
                // Near-edge 10pt drags can leave the scroll position unchanged.
                let magnitude = min(viewport.height * 0.4, max(32, abs(distance)))
                let delta = distance < 0 ? -magnitude : magnitude
                let start = app.coordinate(withNormalizedOffset: .zero)
                    .withOffset(CGVector(dx: viewport.midX, dy: viewport.midY))
                let end = start.withOffset(CGVector(dx: 0, dy: -delta))
                start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow,
                            thenHoldForDuration: 0.1)
            }
            guard element.exists else {
                XCTFail("Diagnostic row must remain reachable")
                continue
            }
            let viewport = diagnosticsViewport(app)
            XCTAssertTrue(element.isHittable)
            XCTAssertLessThanOrEqual(element.frame.maxY, viewport.maxY)
            XCTAssertGreaterThanOrEqual(element.frame.maxY, viewport.minY)
            // A long report may exceed one screen; its end must remain reachable.
            if element.frame.height <= viewport.height {
                XCTAssertGreaterThanOrEqual(element.frame.minY, viewport.minY)
            }
            recordDiagnosticsViewport(app, name: "large-revealed-\(element.identifier)")
        }
        try audit(app, name: "large-diagnostics-revealed")
    }

    private func diagnosticsViewport(_ app: XCUIApplication) -> CGRect {
        let content = app.scrollViews["diagnostics.content"]
        XCTAssertTrue(content.exists)
        let bounds = content.frame.intersection(app.windows.firstMatch.frame)
        let top = max(bounds.minY, app.navigationBars.firstMatch.frame.maxY)
        let bottom = app.tabBars.firstMatch.exists ? min(bounds.maxY, app.tabBars.firstMatch.frame.minY) : bounds.maxY
        XCTAssertGreaterThan(bottom, top)
        return CGRect(x: bounds.minX, y: top, width: bounds.width, height: bottom - top)
    }

    private func recordDiagnosticsViewport(_ app: XCUIApplication, name: String) {
        let elements = [("diagnostics.report", app.staticTexts["diagnostics.report"]),
                        ("diagnostics.export", app.buttons["diagnostics.export"]),
                        ("diagnostics.chooseAgent", app.staticTexts["diagnostics.chooseAgent"])]
        let detail = "content: \(app.scrollViews["diagnostics.content"].frame)\n"
            + "navigation: \(app.navigationBars.firstMatch.frame)\n"
            + "tab: \(app.tabBars.firstMatch.exists ? app.tabBars.firstMatch.frame : .zero)\nviewport: \(diagnosticsViewport(app))\n"
            + elements.map { identifier, element in
                element.exists
                    ? "\(identifier): \(element.frame), hittable: \(element.isHittable)"
                    : "\(identifier): offscreen row not loaded"
            }
                .joined(separator: "\n")
        let attachment = XCTAttachment(string: detail)
        attachment.name = name + "-viewport"
        attachment.lifetime = .keepAlways
        add(attachment)
        print("Diagnostics viewport \(name):\n\(detail)")
        capture(app, name)
    }

    func testPreparedDiagnosticsRespondToRuntimeTextSize() async throws {
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        try openSettings(app)
        openDiagnostics(app)
        app.buttons["diagnostics.prepare"].tap()
        let report = app.staticTexts["diagnostics.report"]
        let export = app.buttons["diagnostics.export"]
        let chooseAgent = app.staticTexts["diagnostics.chooseAgent"]
        XCTAssertTrue(report.waitForExistence(timeout: UIWaitScale.scaled(10)))
        let elements = [report, export, chooseAgent]
        let originalHeights = elements.map { element in
            reveal(element, in: app)
            XCTAssertTrue(element.exists)
            XCTAssertGreaterThan(element.frame.height, 0, "Runtime size requires a real baseline")
            return element.frame.height
        }
        let originalReport = report.label
        capture(app, "prepared-diagnostics-runtime-ordinary-size")

        // The fixture changes and reads back the system preference, not an app override.
        XCTAssertEqual(app.state, .runningForeground)
        try await changeSystemTextSize("accessibility-extra-extra-extra-large")
        XCTAssertEqual(app.state, .runningForeground)
        XCTAssertEqual(report.label, originalReport)
        for (element, originalHeight) in zip(elements, originalHeights) {
            reveal(element, in: app)
            let changed = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                element.exists && element.frame.height > originalHeight
            }, object: nil)
            let result = await XCTWaiter.fulfillment(of: [changed], timeout: UIWaitScale.scaled(10))
            XCTAssertEqual(result, .completed)
            XCTAssertGreaterThan(element.frame.height, originalHeight,
                                 "\(element.identifier) must respond without regenerating the report")
        }
        XCTAssertEqual(report.label, originalReport)
        XCTAssertEqual(app.state, .runningForeground)
        capture(app, "prepared-diagnostics-runtime-accessibility-size")
    }

    func testDiagnosticsControlsRespondToRuntimeTextSize() async throws {
        let app = launch(language: "en", dark: false, large: true)
        defer { app.terminate() }
        try openSettings(app)
        openDiagnostics(app)
        let allowlist = app.staticTexts[
            "Only connection states and counts are included. Credentials, identities, addresses, message content and raw errors are excluded."]
        let prepare = app.buttons["diagnostics.prepare"]
        XCTAssertTrue(allowlist.waitForExistence(timeout: UIWaitScale.scaled(10)))
        let elements = [allowlist, prepare]
        let maximumHeights = elements.map { element in
            reveal(element, in: app)
            XCTAssertTrue(element.exists)
            XCTAssertGreaterThan(element.frame.height, 0, "Runtime size requires a real baseline")
            return element.frame.height
        }
        capture(app, "diagnostics-controls-maximum-size")

        XCTAssertEqual(app.state, .runningForeground)
        try await changeSystemTextSize("large")
        XCTAssertEqual(app.state, .runningForeground)
        for (element, maximumHeight) in zip(elements, maximumHeights) {
            XCTAssertTrue(element.exists)
            let changed = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                element.exists && element.frame.height > 0 && element.frame.height < maximumHeight
            }, object: nil)
            let result = await XCTWaiter.fulfillment(of: [changed], timeout: UIWaitScale.scaled(10))
            XCTAssertEqual(result, .completed)
            XCTAssertLessThan(element.frame.height, maximumHeight,
                              "\(element.label) must respond to the real system text size")
        }
        XCTAssertEqual(app.state, .runningForeground)
        capture(app, "diagnostics-controls-ordinary-size")
    }

    private func changeSystemTextSize(_ category: String) async throws {
        let url = try XCTUnwrap(URL(string: required("TEXT_SIZE_URL")))
        XCTAssertEqual(url.scheme, "http")
        XCTAssertEqual(url.host, "127.0.0.1")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.timeoutInterval = 40
        request.setValue("Bearer " + (try required("TEXT_SIZE_TOKEN")), forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["category": category])
        let (data, response) = try await URLSession.shared.data(for: request)
        let http = try XCTUnwrap(response as? HTTPURLResponse)
        XCTAssertEqual(http.statusCode, 200, "Real system text-size setter and readback must succeed")
        struct VerifiedSize: Decodable { let category: String }
        let verified = try JSONDecoder().decode(VerifiedSize.self, from: data)
        XCTAssertEqual(verified.category, category, "Acknowledgement must contain the actual system category")
        let attachment = XCTAttachment(string: "Verified system content size: \(verified.category)")
        attachment.name = "system-content-size-readback"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private func changeFixtureNodeAvailability(_ available: Bool) async throws {
        let url = try XCTUnwrap(URL(string: required("NODE_CONTROL_URL")))
        let endpoint = try XCTUnwrap(URL(string: required("ENDPOINT")))
        XCTAssertEqual(url.scheme, "http")
        XCTAssertEqual(url.host, "127.0.0.1")
        XCTAssertEqual(url.port, endpoint.port, "Only the isolated fixture proxy may be controlled")
        XCTAssertEqual(url.path, "/fixture/node-availability")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.timeoutInterval = 10
        request.setValue("Bearer " + (try required("NODE_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["available": available])
        let (data, response) = try await URLSession.shared.data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        struct NodeAvailability: Decodable { let available: Bool }
        XCTAssertEqual(try JSONDecoder().decode(NodeAvailability.self, from: data).available, available)
    }

    private func assertNoCachedSessionUI(_ app: XCUIApplication) throws {
        XCTAssertFalse(app.buttons["agent." + (try required("AGENT_ID"))].exists)
        XCTAssertFalse(app.buttons["conversation.more"].exists)
        XCTAssertFalse(app.descendants(matching: .any)["sending.text"].firstMatch.exists)
        XCTAssertFalse(app.descendants(matching: .any)["conversation.connectionStatus"].firstMatch.exists)
        XCTAssertFalse(app.staticTexts["conversation.readOnly"].exists)
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(
            format: "label CONTAINS %@", try required("READ_MARKER"))).firstMatch.exists)
    }

    private func disconnected(language: String, dark: Bool, large: Bool) throws {
        let app = launch(language: language, dark: dark, large: large)
        defer { app.terminate() }
        let chinese = language == "zh-Hans"
        let scan = app.buttons["onboarding.scan"]
        XCTAssertTrue(scan.waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertEqual(scan.label, chinese ? "扫码连接" : "Scan to connect")
        XCTAssertFalse(app.tabBars.firstMatch.exists, "No empty content tabs before authentication")
        capture(app, "\(language)-welcome")
        try audit(app, name: language)
        let address = app.textFields["onboarding.address"]
        XCTAssertTrue(address.waitForExistence(timeout: UIWaitScale.scaled(10)), "The address field is the single entry point")
        let checkAddress = app.buttons["onboarding.checkAddress"]
        reveal(checkAddress, in: app)
        XCTAssertFalse(checkAddress.isEnabled, "An empty address cannot proceed")
        address.tap()
        address.typeText("http://host.example.test:8787")
        let permission = app.switches["onboarding.allowHTTP"]
        reveal(permission, in: app)
        XCTAssertEqual(permission.value as? String, "0")
        XCTAssertFalse(checkAddress.isEnabled, "Unconfirmed HTTP cannot proceed")
        permission.switches.firstMatch.tap()
        waitForEnabled(checkAddress, message: "Only HTTP confirmation gates the next step")
        XCTAssertFalse(app.tabBars.firstMatch.exists)
    }

    func testPairingPreviewStaysOfflineAndCanCancel() throws {
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        try enterPairingPayload(app, payload: "http://pair.example.test/login#pair=" + String(repeating: "a", count: 64))
        let target = app.staticTexts["onboarding.pairingTarget"]
        XCTAssertTrue(target.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(target.label, "http://pair.example.test/api/")
        XCTAssertFalse(app.tabBars.firstMatch.exists)
        let permission = app.switches["onboarding.pairingHTTP"]
        reveal(permission, in: app); permission.switches.firstMatch.tap()
        waitForEnabled(app.buttons["onboarding.confirmPairing"],
                       message: "No data-sharing agreement may disable pairing confirmation")
        XCTAssertFalse(app.switches["privacy.accept"].exists,
                       "The offline pairing preview shows no consent prompt; confirm asks first")
        app.buttons["onboarding.back"].tap()
        XCTAssertTrue(app.textFields["onboarding.address"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertFalse(target.exists)
        try enterPairingPayload(app, payload: "https://other.example.test/login#pair=" + String(repeating: "b", count: 64))
        XCTAssertEqual(app.staticTexts["onboarding.pairingTarget"].label, "https://other.example.test/api/")
        XCTAssertFalse(app.switches["privacy.accept"].exists)
    }

    func testLoginConsentPrecedesAnyConnectionForHTTPSAndBareHost() {
        // Each sweep attempt must start without approvals from an earlier attempt.
        let app = launchClean(language: "en", dark: false, large: false)
        defer { app.terminate() }
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))

        assertLoginConsentFlow(app, input: "host.test", host: "host.test")

        // Keep the approved first profile in the same launch when trying the next host.
        app.buttons["onboarding.back"].tap()
        XCTAssertTrue(savedProfile(app, for: "host.test").waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "The approved first host must appear in the saved networks list")
        assertLoginConsentFlow(app, input: "https://unreachable.example.test",
                               host: "unreachable.example.test", replacingAddress: true)
    }

    private func savedProfile(_ app: XCUIApplication, for host: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH %@ AND label CONTAINS %@",
                                         "profiles.select.", host)).firstMatch
    }

    private func assertLoginConsentFlow(_ app: XCUIApplication, input: String, host: String,
                                        replacingAddress: Bool = false) {
        let address = app.textFields["onboarding.address"]
        XCTAssertTrue(address.waitForExistence(timeout: UIWaitScale.scaled(10)))
        reveal(address, in: app)
        address.tap()
        if replacingAddress { clearTextField(address) }
        address.typeText(input)
        let next = app.buttons["onboarding.checkAddress"]
        reveal(next, in: app)
        next.tap()
        let consent = app.switches["privacy.accept"]
        XCTAssertTrue(consent.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "\(input) must stop at the sharing prompt before signing in")
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", host)).firstMatch.exists,
                      "The prompt must name the host receiving the data: \(host)")
        XCTAssertEqual(consent.value as? String, "0", "Consent for \(host) must never be preselected")
        let cancel = app.buttons["privacy.cancelLogin"]
        XCTAssertTrue(cancel.waitForExistence(timeout: UIWaitScale.scaled(5)))
        cancel.tap()
        XCTAssertTrue(address.waitForExistence(timeout: UIWaitScale.scaled(10)), "Declining consent returns to the address screen")
        XCTAssertEqual(address.value as? String, input, "Retry must use the same address")
        XCTAssertFalse(savedProfile(app, for: host).exists, "Declining consent must not add \(host) to saved networks")
        reveal(next, in: app)
        next.tap()
        XCTAssertTrue(consent.waitForExistence(timeout: UIWaitScale.scaled(10)), "Declined consent for \(host) is not persisted")
        agreeToSharingConsent(app)
        let proceed = app.buttons["privacy.continueLogin"]
        reveal(proceed, in: app)
        waitForEnabled(proceed, message: "Consent must enable the continue action")
        proceed.tap()
        XCTAssertTrue(app.buttons["onboarding.back"].waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "Approved consent continues into the sign-in step")
    }

    func testSavedProfileLaunchOffersChangeAddress() throws {
        // Save a selected profile whose host never answers, so the next launch
        // blocks on the restore screen instead of signing in.
        let app = launch(language: "en", dark: false, large: false)
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        let address = app.textFields["onboarding.address"]
        reveal(address, in: app)
        address.tap()
        address.typeText("http://10.255.255.1")
        let permission = app.switches["onboarding.allowHTTP"]
        reveal(permission, in: app)
        permission.switches.firstMatch.tap()
        let next = app.buttons["onboarding.checkAddress"]
        reveal(next, in: app)
        next.tap()
        let consent = app.switches["privacy.accept"]
        XCTAssertTrue(consent.waitForExistence(timeout: UIWaitScale.scaled(10)))
        consent.switches.firstMatch.tap()
        let proceed = app.buttons["privacy.continueLogin"]
        reveal(proceed, in: app)
        waitForEnabled(proceed)
        proceed.tap()
        // The sign-in step appears immediately; the host probe stays in flight.
        XCTAssertTrue(app.buttons["onboarding.back"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        app.terminate()

        // Relaunch: the saved profile holds the first screen on restoring. The
        // change-address entry must stay reachable while the probe hangs.
        app.launch()
        let change = app.buttons["onboarding.changeAddress"]
        XCTAssertTrue(change.waitForExistence(timeout: UIWaitScale.scaled(20)),
                      "A first launch with a saved profile must offer changing the address")
        change.tap()
        XCTAssertTrue(app.textFields["onboarding.address"].waitForExistence(timeout: UIWaitScale.scaled(15)),
                      "Changing the address must return to the address entry screen")
        // Clean up saved profiles for the tests that follow. Earlier sweep
        // cases may leave their own unreachable profile behind, so remove
        // every row instead of assuming a fresh install.
        let rows = app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH %@", "profiles.select."))
        while rows.count > 0 {
            let identifier = try XCTUnwrap(rows.allElementsBoundByIndex.first?.identifier,
                                           "A listed profile row must expose its identifier")
            let actions = app.buttons[identifier.replacingOccurrences(of: "profiles.select.", with: "profiles.actions.")]
            reveal(actions, in: app)
            actions.tap()
            app.buttons["Delete network"].tap()
            XCTAssertTrue(app.alerts.firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
            try confirmNetworkDeletion(app)
            let removed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"),
                                                    object: app.buttons[identifier])
            XCTAssertEqual(XCTWaiter.wait(for: [removed], timeout: UIWaitScale.scaled(10)), .completed,
                           "Deleting must remove the profile row")
        }
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.terminate()
    }

    private func audit(_ app: XCUIApplication, name: String) throws {
        // Collect every finding without suppressing or downgrading any audit failure.
        let previousContinueAfterFailure = continueAfterFailure
        continueAfterFailure = true
        defer { continueAfterFailure = previousContinueAfterFailure }
        try app.performAccessibilityAudit(for: [.elementDetection, .sufficientElementDescription,
                                                 .hitRegion, .dynamicType, .textClipped]) { issue in
            let detail = "\(issue.compactDescription)\n\(issue.detailedDescription)\n"
                + (issue.element?.debugDescription ?? "No associated element")
            let attachment = XCTAttachment(string: detail)
            attachment.name = "\(name)-accessibility-issue"
            attachment.lifetime = .keepAlways
            self.add(attachment)
            print("Accessibility audit finding: \(detail)")
            return false
        }
    }

    private func settlePreparedDiagnostics(_ app: XCUIApplication, prepare: XCUIElement) throws {
        let report = app.staticTexts["diagnostics.report"]
        let export = app.buttons["diagnostics.export"]
        let chooseAgent = app.staticTexts["diagnostics.chooseAgent"]
        let elements = [prepare, report, export, chooseAgent]
        for element in elements {
            XCTAssertTrue(element.waitForExistence(timeout: UIWaitScale.scaled(10)))
        }
        let startingFrames = elements.map(\.frame)
        let viewportBottom = app.tabBars.firstMatch.frame.minY
        for element in [export, chooseAgent] {
            for _ in 0..<12 {
                if element.isHittable && element.frame.maxY <= viewportBottom { break }
                app.swipeUp()
            }
            XCTAssertTrue(element.isHittable)
            XCTAssertLessThanOrEqual(element.frame.maxY, viewportBottom)
        }
        let revealedFrames = elements.map(\.frame)
        for _ in 0..<12 {
            if abs(prepare.frame.minY - startingFrames[0].minY) < 1 { break }
            app.swipeDown()
        }
        var previousFrames: [CGRect] = []
        var previousLabels: [String] = []
        var stableSamples = 0
        let stable = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            let frames = elements.map(\.frame)
            let labels = elements.map(\.label)
            if frames == previousFrames && labels == previousLabels {
                stableSamples += 1
            } else {
                stableSamples = 0
            }
            previousFrames = frames
            previousLabels = labels
            return stableSamples >= 2 && elements.allSatisfy { $0.exists && !$0.frame.isEmpty }
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [stable], timeout: UIWaitScale.scaled(15)), .completed)
        let restoredFrames = elements.map(\.frame)
        for (starting, restored) in zip(startingFrames, restoredFrames) {
            XCTAssertEqual(starting.minY, restored.minY, accuracy: 1)
            XCTAssertEqual(starting.height, restored.height, accuracy: 1)
        }
        let attachment = XCTAttachment(string: "start: \(startingFrames)\n"
            + "revealed: \(revealedFrames)\nrestored: \(restoredFrames)\n"
            + "labels: \(previousLabels)")
        attachment.name = "prepared-diagnostics-layout-control"
        attachment.lifetime = .keepAlways
        add(attachment)
        print("Prepared diagnostics layout control: \(attachment.name)")
    }

    func testAuthenticatedNativeWorkflow() async throws {
        let endpoint = try required("ENDPOINT")
        let agent = try required("AGENT_ID")
        let work = try required("WORK_ID")
        let task = try required("TASK_ID")
        let readMarker = try required("READ_MARKER")
        let planMarker = try required("PLAN_MARKER")
        let taskMarker = try required("TASK_MARKER")
        let fileReference = try required("FILE_REFERENCE")
        let fileMarker = try required("FILE_MARKER")
        // This case asserts that the app stops at the sharing prompt, so it
        // must start without an earlier approval. The app clears its own
        // state; the case only states the precondition.
        let app = launchClean(language: "en", dark: false, large: false)
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertFalse(app.tabBars.firstMatch.exists, "Identity must be confirmed before showing tabs")
        try await connectThroughPairing(app, endpoint: endpoint)
        approveSharingConsent(app)
        XCTAssertFalse(app.tabBars.firstMatch.exists, "Agent home has no global bottom tabs")
        let manage = app.buttons["connection.manage"]
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(10)))
        let originalHost = manage.label.components(separatedBy: ",").first ?? manage.label
        manage.tap()
        let add = app.buttons["connection.add"]
        reveal(add, in: app)
        add.tap()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        let cancel = app.buttons["onboarding.cancel"]
        XCTAssertTrue(cancel.waitForExistence(timeout: UIWaitScale.scaled(10)))
        cancel.tap()
        reveal(add, in: app)
        XCTAssertTrue(add.waitForExistence(timeout: UIWaitScale.scaled(10)), "Cancel returns to existing connection management")
        XCTAssertFalse(app.buttons["onboarding.scan"].exists)
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(10)), "One back returns to Agent home")
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(manage.label.components(separatedBy: ",").first, originalHost,
                       "Cancelled onboarding preserves the original host independently of live/offline status")
        let agentButton = app.buttons["agent." + agent]
        XCTAssertTrue(agentButton.waitForExistence(timeout: UIWaitScale.scaled(30)))
        XCTAssertTrue(agentButton.label.contains(try required("AGENT_NAME")),
                      "Agent home exposes the full long display name")
        let statuses = ["Running", "Runnable", "Waiting", "Ready", "Needs input", "Blocked", "Stopped"]
        let rosterStatus = try XCTUnwrap(statuses.first { agentButton.label.contains($0) },
                                        "The roster exposes its primary status to VoiceOver")
        capture(app, "english-light-long-name-agent-home")
        agentButton.tap()
        let read = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", readMarker)).firstMatch
        XCTAssertTrue(read.waitForExistence(timeout: UIWaitScale.scaled(30)))
        reveal(read, in: app)
        try assertConversationIdentity(app, chinese: false)
        try assertAgentModelRoundTrip(app)
        XCTAssertTrue(app.descendants(matching: .any)["conversation.identity"].firstMatch.label.contains(rosterStatus),
                      "The selected header and roster use the same primary status")
        capture(app, "authenticated-reading")
        XCTAssertFalse(app.staticTexts["Loading messages…"].exists,
                       "Synchronization must be chrome, not a timeline message")
        let pathLink = app.links["Open fixture file"].firstMatch
        reveal(pathLink, in: app)
        XCTAssertTrue(pathLink.isHittable)
        capture(app, "conversation-absolute-markdown-path")
        pathLink.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", fileMarker))
            .firstMatch.waitForExistence(timeout: UIWaitScale.scaled(30)))
        capture(app, "conversation-path-opened-file")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertFalse(read.frame.isEmpty, "Assert margins only on a laid-out, visible element")
        XCTAssertTrue(read.isHittable)
        XCTAssertGreaterThanOrEqual(read.frame.minX, 12, "Conversation text must retain native horizontal margins")
        XCTAssertLessThanOrEqual(read.frame.maxX, app.windows.firstMatch.frame.maxX - 12)
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(10)))
        editor.tap()
        editor.typeText("P6 native UI explicit operator message")
        // The native Outbox action clears composer focus without relying on
        // a scroll gesture whose origin can fall outside the conversation.
        let queue = app.buttons["sending.queue"]
        app.buttons["sending.options"].tap()
        XCTAssertTrue(queue.waitForExistence(timeout: UIWaitScale.scaled(10)))
        queue.tap()
        let closeQueue = app.buttons["Close"]
        XCTAssertTrue(closeQueue.waitForExistence(timeout: UIWaitScale.scaled(10)))
        closeQueue.tap()
        let composerKeyboardDismissed = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "exists == false"), object: app.keyboards.firstMatch)
        XCTAssertEqual(XCTWaiter.wait(for: [composerKeyboardDismissed], timeout: UIWaitScale.scaled(5)), .completed)
        XCTAssertEqual(editor.value as? String, "P6 native UI explicit operator message")
        let enqueue = app.buttons["sending.enqueue"]
        reveal(enqueue, in: app)
        waitForEnabled(enqueue)
        enqueue.tap()
        // Returning from the native editor is not evidence of server acceptance.
        // Outbox must expose a concrete accepted state.
        app.buttons["sending.options"].tap()
        XCTAssertTrue(queue.waitForExistence(timeout: UIWaitScale.scaled(10)))
        queue.tap()
        // Server acceptance includes a real daemon round trip; slow runners
        // need a wider window than presentation waits.
        XCTAssertTrue(app.descendants(matching: .any)["sending.state.received"]
            .waitForExistence(timeout: UIWaitScale.scaled(60)))
        capture(app, "authenticated-outbox")
        app.buttons["Close"].tap()
        openConversationWork(app)
        let item = app.buttons["work.item." + work]
        if ProcessInfo.processInfo.environment["HOLON_UI_RICH_TURN_ID"]?.isEmpty == false {
            let more = app.buttons["work.moreItems"]
            reveal(more, in: app); more.tap()
        }
        reveal(item, in: app)
        XCTAssertTrue(item.waitForExistence(timeout: UIWaitScale.scaled(10)))
        item.tap()
        let openPlan = app.buttons["work.openPlan"]
        reveal(openPlan, in: app)
        openPlan.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", planMarker))
            .firstMatch.waitForExistence(timeout: UIWaitScale.scaled(30)))
        capture(app, "full-plan")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(openPlan.waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let taskRow = app.buttons["work.task." + task]
        reveal(taskRow, in: app)
        taskRow.tap()
        let output = app.staticTexts["work.output"]
        XCTAssertTrue(output.waitForExistence(timeout: UIWaitScale.scaled(30)))
        XCTAssertTrue(output.label.contains(taskMarker))
        capture(app, "task-output")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.navigationBars.buttons.element(boundBy: 0).tap()
        openConversationFiles(app)
        app.buttons["files.options"].tap()
        app.buttons["Server reference"].tap()
        let reference = app.textFields["files.reference"]
        XCTAssertTrue(reference.waitForExistence(timeout: UIWaitScale.scaled(10)))
        reference.tap()
        reference.typeText(fileReference)
        app.buttons["files.openReference"].tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", fileMarker))
            .firstMatch.waitForExistence(timeout: UIWaitScale.scaled(30)))
        capture(app, "file-preview")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.navigationBars["Files"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.buttons["conversation.more"].tap()
        openDiagnostics(app)
        app.buttons["diagnostics.prepare"].tap()
        XCTAssertTrue(app.staticTexts["diagnostics.report"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        let send = app.buttons["diagnostics.send"]
        reveal(send, in: app)
        send.tap()
        let confirmButtons = app.sheets.buttons.matching(identifier: "diagnostics.confirmSend")
        XCTAssertTrue(confirmButtons.firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
        // A native sheet can expose the action as a button wrapper and child.
        // Require one leaf action rather than accepting arbitrary duplicate controls.
        let leafButtons = confirmButtons.allElementsBoundByIndex.filter { $0.buttons.count == 0 }
        XCTAssertEqual(leafButtons.count, 1)
        let confirmSend = try XCTUnwrap(leafButtons.first)
        XCTAssertTrue(confirmSend.isHittable)
        capture(app, "diagnostics-explicit-confirmation")
        confirmSend.tap()
        XCTAssertTrue(app.staticTexts[
            "Queued independently; your editor draft is unchanged. Check the Agent's sending queue for receipt."
        ].waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.terminate()
    }

    func testRuntimeBrowserWorkflow() async throws {
        let endpoint = try required("ENDPOINT")
        let agent = try required("AGENT_ID")
        let app = launch(language: "en", dark: false, large: false)
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        try await connectThroughPairing(app, endpoint: endpoint)
        approveSharingConsent(app)
        let agentButton = app.buttons["agent." + agent]
        XCTAssertTrue(agentButton.waitForExistence(timeout: UIWaitScale.scaled(30)))
        agentButton.tap()
        let appLink = app.links["Open runtime app page"].firstMatch
        XCTAssertTrue(appLink.waitForExistence(timeout: UIWaitScale.scaled(30)), "Fixture reply must link the runtime app page")
        reveal(appLink, in: app)
        appLink.tap()
        let close = app.buttons["browser.close"]
        // Full-screen browser presentation is heavy on slow runners.
        XCTAssertTrue(close.waitForExistence(timeout: UIWaitScale.scaled(30)), "A classified app link opens the runtime browser")
        // The WKHTTPCookieStore-bound holon_session cookie must authorize the
        // app page's same-origin API fetch.
        XCTAssertTrue(app.staticTexts["SESSION_200"].firstMatch.waitForExistence(timeout: UIWaitScale.scaled(30)),
                      "The runtime browser session cookie must reach the runtime API")
        // Stage 2 audit follow-up: the external confirm alert must stack over
        // the presented full-screen browser cover.
        let external = app.links["External probe"].firstMatch
        XCTAssertTrue(external.waitForExistence(timeout: UIWaitScale.scaled(15)))
        reveal(external, in: app)
        external.tap()
        // SwiftUI alert buttons surface as nested parent/child nodes sharing
        // one identifier; firstMatch resolves the duplicated hierarchy.
        let confirmExternal = app.buttons["browser.openExternal.confirm"].firstMatch
        XCTAssertTrue(confirmExternal.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "External navigations need an explicit confirm above the runtime browser")
        app.buttons["browser.openExternal.cancel"].firstMatch.tap()
        XCTAssertFalse(confirmExternal.waitForExistence(timeout: UIWaitScale.scaled(5)))
        XCTAssertTrue(close.exists, "Cancelling the external confirm keeps the runtime browser open")
        close.firstMatch.tap()
        XCTAssertTrue(app.descendants(matching: .any)["sending.text"].firstMatch.waitForExistence(timeout: UIWaitScale.scaled(15)),
                      "Closing the runtime browser returns to the conversation")
        // Do not pre-wait for restoration: Settings must handle either the
        // transient Home or the asynchronously restored conversation.
        app.terminate(); app.launch()
        try openSettings(app)
        app.terminate()
    }

    private func openContentReport() async throws -> XCUIApplication {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        let agent = try required("AGENT_ID")
        let turn = try required("RICH_TURN_ID")
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        let search = app.searchFields.firstMatch
        app.swipeDown()
        XCTAssertTrue(search.waitForExistence(timeout: UIWaitScale.scaled(10)))
        search.tap(); search.typeText(agent + "\n")
        let row = app.buttons["agent." + agent]
        XCTAssertTrue(row.waitForExistence(timeout: UIWaitScale.scaled(15))); row.tap()
        if app.buttons["conversation.latest"].exists { app.buttons["conversation.latest"].tap() }
        let message = app.staticTexts["conversation.time." + turn]
        for _ in 0..<40 {
            // Once loaded, reveal the row instead of paging past its turn.
            if message.exists { break }
            let older = app.buttons["conversation.older"]
            if older.exists && older.isHittable { older.tap() } else { app.swipeDown() }
        }
        reveal(message, in: app); XCTAssertTrue(message.isHittable)
        let report = app.buttons["report.open." + turn]
        XCTAssertFalse(report.exists, "Report must not be a permanent message-row button")
        message.press(forDuration: 1)
        XCTAssertTrue(report.waitForExistence(timeout: UIWaitScale.scaled(5))); report.tap()
        let target = app.buttons.matching(NSPredicate(format:
            "identifier BEGINSWITH %@", "report.target.assistant:")).firstMatch
        XCTAssertTrue(target.waitForExistence(timeout: UIWaitScale.scaled(20)))
        reveal(target, in: app); target.tap()
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format:
            "label CONTAINS %@", "IOS_RICH_ASSISTANT:")).firstMatch.waitForExistence(timeout: UIWaitScale.scaled(20)),
                      "Reporting must load the real assistant transcript")
        let category = app.buttons["report.category"]
        reveal(category, in: app); category.tap()
        let reason = app.buttons["Spam or other"]
        XCTAssertTrue(reason.waitForExistence(timeout: UIWaitScale.scaled(10))); reason.tap()
        return app
    }

    func testContentReportFullResponseIncludesTail() async throws {
        let app = try await openContentReport()
        defer { app.terminate() }
        let full = app.buttons["report.viewFullResponse"]
        reveal(full, in: app); full.tap()
        let source = app.textViews["reading.selectionText"]
        XCTAssertTrue(source.waitForExistence(timeout: UIWaitScale.scaled(10)))
        let content = try XCTUnwrap(source.value as? String)
        XCTAssertGreaterThan(content.count, 8_000)
        XCTAssertTrue(content.hasSuffix("IOS_CONTENT_REPORT_TAIL"), "Full preview must include the selected response's tail")
        app.buttons["report.fullResponseDismiss"].tap()
        XCTAssertFalse(app.descendants(matching: .any)["report.accepted"].firstMatch.exists)
        app.buttons["report.dismiss"].tap()
    }

    func testContentReportConfirmationCancelDoesNotPersist() async throws {
        let app = try await openContentReport()
        defer { app.terminate() }
        let submit = app.buttons["report.submit"]
        reveal(submit, in: app); waitForEnabled(submit); submit.tap()
        let confirm = app.alerts.buttons["report.confirm"].firstMatch
        XCTAssertTrue(confirm.waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.alerts.buttons["Cancel"].tap()
        XCTAssertFalse(confirm.exists)
        XCTAssertFalse(app.descendants(matching: .any)["report.accepted"].firstMatch.exists)
        XCTAssertFalse(app.staticTexts["report.error"].exists)
        waitForEnabled(submit, message: "Cancel must leave an editable, unsubmitted draft")
        app.buttons["report.dismiss"].tap()
    }

    func testContentReportInvalidExplanationCannotShowAccepted() async throws {
        let app = try await openContentReport()
        defer { app.terminate() }
        let explanation = app.textViews["report.explanation"]
        reveal(explanation, in: app); explanation.tap()
        explanation.typeText(String(repeating: "x", count: 2_001))
        app.swipeDown()
        let submit = app.buttons["report.submit"]
        reveal(submit, in: app)
        waitForDisabled(submit, message: "An invalid draft must not issue a report")
        XCTAssertFalse(app.alerts.buttons["report.confirm"].exists)
        XCTAssertFalse(app.descendants(matching: .any)["report.accepted"].firstMatch.exists)
        app.buttons["report.dismiss"].tap()
    }

    func testContentReportAcceptedReceiptCannotSubmitTwice() async throws {
        let app = try await openContentReport()
        defer { app.terminate() }
        let explanation = app.textViews["report.explanation"]
        reveal(explanation, in: app); explanation.tap()
        explanation.typeText("IOS_CONTENT_REPORT_ACCEPTANCE")
        // Dismiss the keyboard through the native form before seeking Submit.
        app.swipeDown()
        let submit = app.buttons["report.submit"]
        reveal(submit, in: app); waitForEnabled(submit); submit.tap()
        // SwiftUI exposes the native alert control as nested Button nodes.
        let confirm = app.alerts.buttons["report.confirm"].firstMatch
        XCTAssertTrue(confirm.waitForExistence(timeout: UIWaitScale.scaled(10))); confirm.tap()
        // Assert the receipt text, not the Label's decorative, non-hittable icon.
        let accepted = app.staticTexts["report.accepted"].firstMatch
        XCTAssertTrue(accepted.waitForExistence(timeout: UIWaitScale.scaled(30)))
        reveal(accepted, in: app, fullyVisible: true)
        let receipt = app.staticTexts.matching(NSPredicate(format:
            "label MATCHES %@", "report_[0-9a-f]+")).firstMatch
        reveal(receipt, in: app)
        XCTAssertTrue(receipt.label.hasPrefix("report_"), "Accepted must show the server report ID")
        let receiptID = receipt.label
        XCTAssertFalse(submit.exists, "An accepted draft cannot be submitted again")
        XCTAssertFalse(app.staticTexts["report.error"].exists)
        XCUIDevice.shared.press(.home); app.activate()
        // Foreground refresh may reset the Form offset; receipt rows are lazy.
        reveal(accepted, in: app, fullyVisible: true)
        XCTAssertTrue(accepted.waitForExistence(timeout: UIWaitScale.scaled(30)))
        reveal(receipt, in: app)
        XCTAssertEqual(receipt.label, receiptID, "Foreground restoration must preserve the accepted receipt")
        XCTAssertFalse(submit.exists, "Foreground restoration must not resend an accepted report")
        capture(app, "content-report-real-accepted-receipt")
        app.buttons["report.dismiss"].tap()
    }

    func testRichActivityWorkflow() throws {
        let agent = try required("AGENT_ID")
        let turn = try required("RICH_TURN_ID")
        let app = launch(language: "en", dark: false, large: false)
        // Existing credentials came only from the preceding shipped onboarding flow.
        // Diagnostics may leave home with no saved Agent. Establish selection
        // through the shipped UI before testing confirmed route restoration.
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)) {
            XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)))
            let agentRow = app.buttons["agent." + agent]
            XCTAssertTrue(agentRow.waitForExistence(timeout: UIWaitScale.scaled(15)))
            reveal(agentRow, in: app); agentRow.tap()
        }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        app.terminate()
        app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertFalse(app.tabBars.firstMatch.exists)
        app.swipeDown()
        let search = app.searchFields.firstMatch
        XCTAssertTrue(search.waitForExistence(timeout: UIWaitScale.scaled(10))); search.tap()
        search.typeText("ios-fixture-agent-089\n")
        let lastAgent = app.buttons["agent.ios-fixture-agent-089"]
        XCTAssertTrue(lastAgent.waitForExistence(timeout: UIWaitScale.scaled(15))); lastAgent.tap()
        XCTAssertTrue(app.descendants(matching: .any)["sending.text"].firstMatch.waitForExistence(timeout: UIWaitScale.scaled(15)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(lastAgent.waitForExistence(timeout: UIWaitScale.scaled(10)), "One native back returns to the filtered Agent list")
        XCTAssertTrue(search.exists)
        XCTAssertFalse(app.buttons["conversation.more"].exists)
        search.tap()
        let clearSearch = search.buttons["Clear text"]
        XCTAssertTrue(clearSearch.waitForExistence(timeout: UIWaitScale.scaled(10))); clearSearch.tap()
        search.typeText(agent + "\n")
        let agentRow = app.buttons["agent." + agent]
        XCTAssertTrue(agentRow.waitForExistence(timeout: UIWaitScale.scaled(15))); agentRow.tap()
        app.buttons["sending.options"].tap(); app.buttons["Take photo"].tap()
        XCTAssertTrue(app.staticTexts["The camera is not available on this device. Choose a photo or file instead."].waitForExistence(timeout: UIWaitScale.scaled(10)))
        openConversationWork(app)
        let moreWork = app.buttons["work.moreItems"]
        reveal(moreWork, in: app); moreWork.tap()
        let additionalWork = app.buttons["work.item." + (try required("RICH_ADDITIONAL_WORK_ID"))]
        reveal(additionalWork, in: app)
        XCTAssertTrue(additionalWork.isHittable, "Load more exposes a real item outside the first fifty")
        capture(app, "rich-work-expanded-window")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        // Work returns to the remembered reading position, which can precede
        // this turn. Start at the shipped Latest action before seeking older.
        if app.buttons["conversation.latest"].exists { app.buttons["conversation.latest"].tap() }
        let activity = app.descendants(matching: .any)["activities." + turn].firstMatch
        // This completed turn precedes the baseline's freshly sent messages.
        for _ in 0..<40 {
            // Do not page away from a loaded turn just because it is offscreen.
            if activity.exists { break }
            let olderTurns = app.buttons["conversation.older"]
            if olderTurns.exists && olderTurns.isHittable { olderTurns.tap() }
            else { app.swipeDown() }
        }
        // Hittable can include a sliver above the navigation bar.
        // Reveal the whole disclosure row before asking it to expand.
        reveal(activity, in: app, fullyVisible: true)
        let fullProcess = app.buttons["activities.full." + turn]
        XCTAssertFalse(fullProcess.exists, "Execution details are collapsed by default")
        let brief = app.descendants(matching: .any)["brief." + (try required("RICH_BRIEF_ID"))].firstMatch
        XCTAssertTrue(brief.exists)
        XCTAssertLessThanOrEqual(brief.frame.maxY, activity.frame.minY + 2,
                                 "The result precedes its collapsed execution details")
        XCTAssertTrue(activity.isHittable); activity.tap()
        XCTAssertTrue(fullProcess.waitForExistence(timeout: UIWaitScale.scaled(10)))
        reveal(fullProcess, in: app); fullProcess.tap()
        let fullReader = app.scrollViews["activities.fullReader"]
        XCTAssertTrue(fullReader.waitForExistence(timeout: UIWaitScale.scaled(10)))
        let older = fullReader.buttons["activities.older"]
        XCUIDevice.shared.press(.home); app.activate()
        XCTAssertTrue(older.waitForExistence(timeout: UIWaitScale.scaled(30)),
                      "Open activity reader reacquires detail after a quiet foreground bootstrap")
        let firstBatch = fullReader.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "IOS_RICH_ASSISTANT: read-only inspection batch 1.")).firstMatch
        for _ in 0..<4 {
            if firstBatch.exists { break }
            for _ in 0..<20 {
                if older.exists { break }
                fullReader.swipeDown()
            }
            reveal(older, in: app)
            XCTAssertTrue(older.isEnabled); older.tap()
        }
        reveal(firstBatch, in: app)
        let modelRequest = fullReader.staticTexts.containing(
            NSPredicate(format: "label CONTAINS %@ AND label CONTAINS %@", "Model request", "Succeeded")
        ).firstMatch
        XCTAssertTrue(modelRequest.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "The completed provider request is shown as a dedicated activity, not assistant text")
        capture(app, "rich-activity-paged-to-first-batch")
        let assistant = fullReader.buttons["Full assistant text"].firstMatch
        reveal(assistant, in: app); assistant.tap()
        let rawRecord = fullReader.buttons["Raw record"].firstMatch
        XCTAssertTrue(rawRecord.waitForExistence(timeout: UIWaitScale.scaled(20))); rawRecord.tap()
        XCTAssertTrue(fullReader.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "assistant_round"))
            .firstMatch.waitForExistence(timeout: UIWaitScale.scaled(20)), "Canonical transcript detail was fetched, not the summary fallback")
        capture(app, "rich-assistant-full-detail")
        rawRecord.tap()
        let tool = fullReader.buttons.containing(NSPredicate(format: "label CONTAINS %@", "GetAgent")).firstMatch
        reveal(tool, in: app); tool.tap()
        let input = fullReader.staticTexts["Input"].firstMatch
        XCTAssertTrue(input.waitForExistence(timeout: UIWaitScale.scaled(20)), "Canonical tool input is readable")
        capture(app, "rich-tool-detail")
        app.buttons["Close"].tap()
        app.terminate()
    }

    func testDirectAgentShareWorkflow() async throws {
        try await connectForSharing()
        let agent = try required("AGENT_ID")
        let probe = XCUIApplication(bundleIdentifier: "run.holon.ios.share-probe")
        probe.launchArguments = ["-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        for kind in ["text", "url", "image", "file"] {
            probe.launch()
            let share = probe.buttons["probe." + kind]
            XCTAssertTrue(share.waitForExistence(timeout: UIWaitScale.scaled(10))); share.tap()
            let holon = probe.cells["Holon"].firstMatch
            if !holon.waitForExistence(timeout: UIWaitScale.scaled(5)) {
                let more = probe.cells["More"].firstMatch
                XCTAssertTrue(more.waitForExistence(timeout: UIWaitScale.scaled(10))); more.tap()
            }
            let destination = probe.cells["Holon"].firstMatch
            XCTAssertTrue(destination.waitForExistence(timeout: UIWaitScale.scaled(10))); destination.tap()
            // These elements belong to the real extension hosted in the sender process.
            let recipient = probe.cells["share.agent." + agent]
            guard recipient.waitForExistence(timeout: UIWaitScale.scaled(30)) else {
                capture(probe, "system-share-" + kind + "-failed-preview")
                let detail = XCTAttachment(string: probe.debugDescription)
                detail.name = "share-preview-hierarchy"; detail.lifetime = .keepAlways; add(detail)
                return XCTFail("System share preview and authoritative recipient list must load")
            }
            if kind == "text" {
                let search = probe.descendants(matching: .any)["share.search"].firstMatch
                XCTAssertTrue(search.exists); search.tap(); search.typeText(agent)
                XCTAssertTrue(recipient.waitForExistence(timeout: UIWaitScale.scaled(10)))
            }
            recipient.tap()
            let send = probe.buttons["share.send"]
            waitForEnabled(send)
            capture(probe, "system-share-" + kind + "-agent")
            send.tap()
            let confirm = probe.alerts.buttons["Send"]
            XCTAssertTrue(confirm.waitForExistence(timeout: UIWaitScale.scaled(10))); confirm.tap()
            if kind == "text", ProcessInfo.processInfo.environment["HOLON_UI_LOSS_CONTROL_URL"] != nil {
                let unknown = probe.staticTexts.matching(NSPredicate(format:
                    "identifier == %@ AND label CONTAINS %@", "share.status", "Receipt unknown")).firstMatch
                XCTAssertTrue(unknown.waitForExistence(timeout: UIWaitScale.scaled(35)))
                capture(probe, "system-share-unknown-original-recipient")
                var request = URLRequest(url: try XCTUnwrap(URL(string: required("LOSS_CONTROL_URL"))))
                request.httpMethod = "POST"
                request.setValue("Bearer " + (try required("LOSS_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
                let (_, response) = try await URLSession.shared.data(for: request)
                XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 204)
                XCTAssertEqual(probe.buttons["share.send"].label, "Retry same request")
                probe.buttons["share.send"].tap()
                XCTAssertTrue(confirm.waitForExistence(timeout: UIWaitScale.scaled(10))); confirm.tap()
            }
            let received = probe.staticTexts["Received by Agent"]
            // Fail fast with the extension's own status: a missing receipt can
            // mean the send failed, was left unknown, or is still sending, and
            // only the extension status distinguishes them. Continuing would
            // tap the retry button blind and mislabel evidence as received.
            guard received.waitForExistence(timeout: UIWaitScale.scaled(35)) else {
                let status = probe.descendants(matching: .any)["share.status"].firstMatch
                capture(probe, "system-share-" + kind + "-no-receipt")
                let detail = XCTAttachment(string: probe.debugDescription)
                detail.name = "share-no-receipt-hierarchy"; detail.lifetime = .keepAlways; add(detail)
                return XCTFail("Share \(kind) showed no receipt; extension status: "
                    + (status.exists ? status.label : "missing"))
            }
            capture(probe, "system-share-" + kind + "-received")
            probe.buttons["share.send"].tap()
            probe.terminate()
        }
        try await verifySharedImageReadBack(agent: agent)
    }

    private func verifySharedImageReadBack(agent: String) async throws {
        let control = try XCTUnwrap(URL(string: required("NODE_CONTROL_URL")))
        let endpoint = try XCTUnwrap(URL(string: required("ENDPOINT")))
        let url = control.deletingLastPathComponent().appendingPathComponent("shared-image-reference")
        guard url.scheme == "http", url.host == "127.0.0.1", url.port == endpoint.port else {
            return XCTFail("Only the isolated fixture may supply the generated reference")
        }
        var request = URLRequest(url: url, timeoutInterval: 10)
        request.setValue("Bearer " + (try required("NODE_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
        let (data, response) = try await URLSession.shared.data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        struct Reference: Decodable { let reference: String }
        let reference = try JSONDecoder().decode(Reference.self, from: data).reference

        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        let more = app.buttons["conversation.more"]
        if !more.waitForExistence(timeout: UIWaitScale.scaled(5)) {
            let agentRow = app.buttons["agent." + agent]
            reveal(agentRow, in: app); agentRow.tap()
        }
        XCTAssertTrue(more.waitForExistence(timeout: UIWaitScale.scaled(15)))
        let image = app.images["conversation.image.loaded"].firstMatch
        // Reopening can restore a historical window. Scrolling that window
        // cannot mount the new share turn; follow Latest while waiting for the image.
        guard waitForContentInLatestWindow(image, in: app, timeout: 20) else {
            reportSharedImageDiagnostics(app)
            capture(app, "system-share-image-missing")
            return XCTFail("Reopened chat never rendered the canonical system-share image")
        }
        reveal(image, in: app, fullyVisible: true)
        capture(app, "system-share-conversation-image")
        openConversationFiles(app)
        app.buttons["files.options"].tap()
        app.buttons["Server reference"].tap()
        let entry = app.textFields["files.reference"]
        XCTAssertTrue(entry.waitForExistence(timeout: UIWaitScale.scaled(10)))
        entry.tap(); entry.typeText(reference)
        app.buttons["files.openReference"].tap()
        let name = (reference as NSString).lastPathComponent
        XCTAssertTrue(app.navigationBars[name].waitForExistence(timeout: UIWaitScale.scaled(25)),
                      "The paired app must read the shared image through Files")
        XCTAssertTrue(app.staticTexts["image/png"].exists)
        capture(app, "system-share-image-authorized-reader")
    }

    /// Name what the reopened chat actually held when the canonical image was
    /// absent: the message may be missing entirely, or the message may be there
    /// while its preview still loads, reads as unavailable, or stays collapsed
    /// behind the reference button. Log counts rather than raw accessibility
    /// hierarchy values, which can include message or connection details.
    private func reportSharedImageDiagnostics(_ app: XCUIApplication) {
        let loaded = app.images.matching(identifier: "conversation.image.loaded").count
        let unavailable = app.buttons.matching(identifier: "conversation.image.unavailable").count
        let references = app.buttons.matching(identifier: "conversation.image.loadReferences").count
        let rows = app.buttons.matching(
            NSPredicate(format: "identifier BEGINSWITH %@", "operator.")).count
        let markers = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", "IOS_SHARED")).count
        let latest = app.buttons["conversation.latest"].exists
        // Which window the chat actually rendered separates "the message is not
        // here" from "the reader opened an older window and never advanced".
        let turns = app.staticTexts.matching(
            NSPredicate(format: "identifier BEGINSWITH %@", "conversation.time.")).count
        let activities = app.buttons.matching(
            NSPredicate(format: "identifier BEGINSWITH %@", "activities.")).count
        print("[share-readback] loaded=\(loaded) unavailable=\(unavailable)"
            + " references=\(references) rows=\(rows) markers=\(markers) latest=\(latest)"
            + " turns=\(turns) activities=\(activities)")
    }

    func testConversationLongImageHistory() async throws {
        guard ProcessInfo.processInfo.environment["HOLON_UI_IMAGE_HISTORY_MESSAGE_ID"] != nil else {
            throw XCTSkip("Requires the isolated long image history probe")
        }
        let agent = try required("AGENT_ID")
        let id = try required("IMAGE_HISTORY_MESSAGE_ID")
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        let row = app.buttons["agent." + agent]
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            reveal(row, in: app); row.tap()
        }
        let detail = app.buttons["operator.fullMessage." + id]
        reveal(detail, in: app)
        XCTAssertTrue(detail.waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertFalse(app.images["conversation.image.loaded"].exists,
                       "The truncated summary should not pretend the attachment is present")
        detail.tap()
        let image = app.images["conversation.image.loaded"].firstMatch
        XCTAssertTrue(app.navigationBars["Full message"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(image.waitForExistence(timeout: UIWaitScale.scaled(25)))
        XCTAssertTrue(image.isHittable, "The attachment should be visible before scrolling the long body")
        let unavailable = app.buttons["conversation.image.unavailable"]
        XCTAssertTrue(unavailable.waitForExistence(timeout: UIWaitScale.scaled(15)),
                      "A missing server file must show an explicit retry instead of an image")
        XCTAssertEqual(app.images.matching(identifier: "conversation.image.loaded").count, 1)
        XCTAssertEqual(app.buttons.matching(identifier: "conversation.image.unavailable").count, 1,
                       "Caption references and external images should not create previews")
        let openInFiles = app.buttons["conversation.image.openInFiles"]
        XCTAssertTrue(openInFiles.exists,
                      "An oversized upload should offer Files instead of another retry")
        reveal(unavailable, in: app, fullyVisible: true)
        let imageFrame = image.frame
        unavailable.tap()
        XCTAssertTrue(unavailable.waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertEqual(image.frame, imageFrame, "Retry should not shift the neighboring image")
        capture(app, "conversation-full-message-image")
        reveal(openInFiles, in: app, fullyVisible: true)
        openInFiles.tap()
        XCTAssertTrue(app.navigationBars.matching(
            NSPredicate(format: "identifier ENDSWITH %@", "history-oversized.png")
        ).firstMatch.waitForExistence(timeout: UIWaitScale.scaled(20)),
                      "The Files entry must open the oversized attachment, not merely dismiss the message")
        XCTAssertTrue(app.staticTexts["image/png"].exists,
                      "Files should prepare the oversized attachment as an image")
        capture(app, "conversation-oversized-image-in-files")
    }

    private func connectForSharing(large: Bool = false) async throws {
        let endpoint = try required("ENDPOINT")
        let app = launch(language: "en", dark: false, large: large)
        if !app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            // A full sweep already authenticated through the shipped UI. Restore
            // that validated session; don't require a second disconnected install.
            XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)) ||
                          app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(15)))
            app.terminate(); return
        }
        try await connectThroughPairing(app, endpoint: endpoint)
        approveSharingConsent(app)
        XCTAssertFalse(app.switches["privacy.accept"].exists, "Agreement was completed at the login prompt")
        app.terminate()
    }

    func testLoginConsentRestorationAndWithdrawal() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        // Always exercise Settings from a restored conversation, even when this
        // case runs alone and no preceding workflow has selected an Agent.
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            let agent = app.buttons["agent." + (try required("AGENT_ID"))]
            reveal(agent, in: app); agent.tap()
        }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        try openSettings(app)
        let revoke = app.buttons["privacy.revoke"]
        reveal(revoke, in: app); revoke.tap()
        app.terminate(); app.launch()
        let consent = app.switches["privacy.accept"]
        XCTAssertTrue(consent.waitForExistence(timeout: UIWaitScale.scaled(20)),
                      "A restored session without consent must review it before using the app")
        XCTAssertEqual(app.staticTexts["privacy.target"].label, try required("ENDPOINT") + "/")
        let proceed = app.buttons["privacy.continue"]
        reveal(proceed, in: app)
        XCTAssertFalse(proceed.isEnabled)
        agreeToSharingConsent(app)
        reveal(proceed, in: app); waitForEnabled(proceed); proceed.tap()
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)) ||
                      app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)) ||
                      app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertFalse(consent.exists, "Explicit approval is persistent for this server")
    }

    func testNetworkManagementWorkflow() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(3)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        let manage = app.buttons["connection.manage"]
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(30))); manage.tap()
        let rows = app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH %@", "profiles.select."))
        XCTAssertEqual(rows.count, 1)
        let originalID = rows.firstMatch.identifier

        // Re-enter the same host with a different trailing-slash spelling.
        let add = app.buttons["connection.add"]
        reveal(add, in: app); add.tap()
        let address = app.textFields["onboarding.address"]
        address.tap(); address.typeText(try required("ENDPOINT") + "///")
        let permission = app.switches["onboarding.allowHTTP"]
        reveal(permission, in: app); permission.switches.firstMatch.tap()
        let next = app.buttons["onboarding.checkAddress"]
        reveal(next, in: app); next.tap()
        // Same-partition reconnect keeps the current Connections route.
        let reconnected = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            let status = app.staticTexts["connection.status"]
            return app.navigationBars["Connections"].exists && status.exists && status.label == "Connected"
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [reconnected], timeout: UIWaitScale.scaled(30)), .completed,
                       "The saved session should reconnect without another token")
        XCTAssertFalse(app.secureTextFields["onboarding.token"].exists)
        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows.firstMatch.identifier, originalID, "Duplicate additions must keep the original partition")
        capture(app, "network-deduplicated")

        // A second, unreachable fixture-only host remains independently removable on the welcome screen.
        reveal(add, in: app); add.tap()
        address.tap(); address.typeText("http://127.0.0.1:1")
        reveal(permission, in: app); permission.switches.firstMatch.tap()
        reveal(next, in: app); next.tap()
        // The sharing prompt gates probing of this not-yet-approved host.
        agreeToSharingConsent(app)
        let proceed = app.buttons["privacy.continueLogin"]
        reveal(proceed, in: app)
        waitForEnabled(proceed, message: "Consent must enable the continue action")
        proceed.tap()
        XCTAssertTrue(app.staticTexts["connection.status"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        try assertNoCachedSessionUI(app)
        app.buttons["onboarding.back"].tap()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(rows.count, 2)
        let other = try XCTUnwrap(rows.allElementsBoundByIndex.first { $0.identifier != originalID })
        let otherActions = app.buttons[other.identifier.replacingOccurrences(of: "profiles.select.", with: "profiles.actions.")]
        reveal(otherActions, in: app); otherActions.tap()
        app.buttons["Delete network"].tap()
        XCTAssertTrue(app.alerts.firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(app.alerts.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "http://127.0.0.1:1/api/"))
            .firstMatch.exists, "Confirm the address, not only a potentially shared network name")
        app.alerts.buttons["Cancel"].tap()
        XCTAssertEqual(rows.count, 2, "Cancel must preserve the network")
        otherActions.tap(); app.buttons["Delete network"].tap()
        try confirmNetworkDeletion(app)
        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows.firstMatch.identifier, originalID)
        capture(app, "welcome-network-deleted")
        app.buttons["onboarding.cancel"].tap()
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(30)), "Deleting the attempted host must not prevent returning to the previous host")
        manage.tap()
        let actions = app.buttons[originalID.replacingOccurrences(of: "profiles.select.", with: "profiles.actions.")]
        reveal(actions, in: app); actions.tap()
        app.buttons["Delete network"].tap()
        XCTAssertTrue(app.alerts.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", try required("ENDPOINT") + "/"))
            .firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
        capture(app, "delete-active-network-confirmation")
        try confirmNetworkDeletion(app)
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(rows.count, 0)
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        XCTAssertEqual(rows.count, 0, "Deleted networks must not reappear after process restart")
        try assertNoCachedSessionUI(app)
        capture(app, "network-deletion-restored-empty")
    }

    private func confirmNetworkDeletion(_ app: XCUIApplication) throws {
        let buttons = app.alerts.buttons.matching(identifier: "profiles.confirmDelete")
        XCTAssertTrue(buttons.firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
        // UIKit can expose a wrapper and child for one SwiftUI alert action.
        let actions = buttons.allElementsBoundByIndex.filter { $0.buttons.count == 0 }
        XCTAssertEqual(actions.count, 1, "There must be exactly one destructive action")
        try XCTUnwrap(actions.first).tap()
    }

    func testPopulatedComposerMaximumTextSize() throws {
        let app = launch(language: "zh-Hans", dark: true, large: true)
        defer { app.terminate() }
        // Earlier diagnostics cases intentionally return to home and clear
        // the saved Agent route. Wait for confirmed restoration before treating
        // the transient bootstrap home as a settled navigation destination.
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)) {
            XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(10)))
            let agent = app.buttons["agent." + (try required("AGENT_ID"))]
            XCTAssertTrue(agent.waitForExistence(timeout: UIWaitScale.scaled(15)))
            reveal(agent, in: app); agent.tap()
        }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        try assertConversationIdentity(app, chinese: true)
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(15))); XCTAssertTrue(editor.isHittable)
        editor.tap(); editor.typeText("IOS_ACCESSIBILITY_DRAFT")
        let send = app.buttons["sending.enqueue"]
        XCTAssertTrue(send.isHittable); waitForEnabled(send)
        XCTAssertGreaterThanOrEqual(send.frame.height, 44 - 0.000001,
                                    "The 44pt hit target tolerates floating-point noise only")
        let keyboard = app.keyboards.firstMatch
        XCTAssertTrue(keyboard.exists)
        var keyboardTop = keyboard.frame.minY
        let assistant = app.otherElements["SystemInputAssistantView"].firstMatch
        if assistant.exists && !assistant.frame.isEmpty { keyboardTop = min(keyboardTop, assistant.frame.minY) }
        XCTAssertLessThanOrEqual(send.frame.maxY, keyboardTop + 2)
        XCTAssertGreaterThan(editor.frame.minY, app.navigationBars.firstMatch.frame.maxY)
        capture(app, "chinese-dark-maximum-composer-keyboard")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)), "One native back returns to Agents even with the keyboard open")
        capture(app, "chinese-dark-maximum-agent-home")
    }

    func testRichFilesWorkflow() throws {
        let directory = try required("RICH_DIRECTORY")
        let workspace = try required("WORKSPACE_ID")
        let app = launch(language: "en", dark: false, large: false)
        openConversationFiles(app)
        let home = app.buttons["files.workspace." + workspace].firstMatch
        reveal(home, in: app); home.tap()
        let folder = app.buttons["files.entry." + directory]
        reveal(folder, in: app); folder.tap()
        let lastNote = app.buttons["files.entry." + directory + "/note-079.txt"]
        reveal(lastNote, in: app, fullyVisible: true)
        let savedY = lastNote.frame.minY
        lastNote.tap()
        XCTAssertTrue(app.staticTexts["IOS_RICH_NOTE_079\n"].waitForExistence(timeout: UIWaitScale.scaled(20)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(lastNote.waitForExistence(timeout: UIWaitScale.scaled(10))); XCTAssertTrue(lastNote.isHittable)
        XCTAssertEqual(lastNote.frame.minY, savedY, accuracy: 44, "Reader return preserves native directory position")
        func open(_ name: String) {
            // Returning preserves the bottom-of-directory bookmark. Use the
            // shipped filter to select an earlier file rather than scrolling away.
            let filter = app.searchFields.firstMatch
            XCTAssertTrue(filter.waitForExistence(timeout: UIWaitScale.scaled(10))); filter.tap()
            let clear = filter.buttons["Clear text"]
            if clear.exists { clear.tap() }
            filter.typeText(name + "\n")
            let row = app.buttons["files.entry." + directory + "/" + name]
            reveal(row, in: app); row.tap()
            XCTAssertTrue(app.descendants(matching: .any)["files.preview"].firstMatch.waitForExistence(timeout: UIWaitScale.scaled(20)))
        }
        open("large-utf8.txt")
        app.buttons["files.end"].tap()
        let end = app.staticTexts["files.endOfFile"]
        // Do not swipe to rescue a failed End action; the real footer must be on-screen.
        let endVisible = XCTNSPredicateExpectation(predicate: NSPredicate(format: "hittable == true"), object: end)
        XCTAssertEqual(XCTWaiter.wait(for: [endVisible], timeout: UIWaitScale.scaled(20)), .completed)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "IOS_RICH_TEXT_END"))
            .firstMatch.exists, "The final source bytes are loaded, not just a synthetic footer")
        XCTAssertEqual(app.staticTexts["files.textPageCount"].label, "42/42")
        XCTAssertGreaterThanOrEqual(end.frame.minX, 12)
        XCTAssertLessThanOrEqual(end.frame.maxX, app.windows.firstMatch.frame.maxX - 12)
        capture(app, "large-utf8-real-document-end")
        XCUIDevice.shared.press(.home); app.activate()
        XCTAssertTrue(end.waitForExistence(timeout: UIWaitScale.scaled(30))); XCTAssertTrue(end.isHittable, "Foreground reauthorization restores the last page")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        open("source.ts"); app.buttons["files.end"].tap()
        let codeEnd = XCTNSPredicateExpectation(predicate: NSPredicate(format: "hittable == true"), object: end)
        XCTAssertEqual(XCTWaiter.wait(for: [codeEnd], timeout: UIWaitScale.scaled(30)), .completed)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "IOS_RICH_CODE_END"))
            .firstMatch.exists)
        XCTAssertEqual(app.staticTexts["files.textPageCount"].label, "41/41")
        capture(app, "large-typescript-real-document-end")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        open("report.md")
        let relative = app.links["Open sibling"].firstMatch
        XCTAssertTrue(relative.waitForExistence(timeout: UIWaitScale.scaled(20)))
        // Verify the actual text bounds; native file navigation cannot be
        // substituted with a direct resolver call or an auxiliary button.
        XCTAssertGreaterThan(relative.frame.minY, app.navigationBars.firstMatch.frame.maxY)
        XCTAssertLessThan(relative.frame.maxY, app.windows.firstMatch.frame.maxY - 44)
        capture(app, "native-markdown-relative-file-link")
        relative.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        XCTAssertTrue(app.staticTexts["IOS_RICH_NOTE_079\n"].waitForExistence(timeout: UIWaitScale.scaled(20)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(relative.waitForExistence(timeout: UIWaitScale.scaled(15)), "Relative links return to their source file")
        let heading = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "Native report")).firstMatch
        heading.press(forDuration: 1)
        let selectText = app.buttons["Select source text"]
        XCTAssertTrue(selectText.waitForExistence(timeout: UIWaitScale.scaled(10))); selectText.tap()
        let selection = app.textViews["reading.selectionText"]
        XCTAssertTrue(selection.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue((selection.value as? String)?.contains("[Open sibling](./note-079.txt)") == true)
        selection.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: 45, dy: 25)).press(forDuration: 1)
        let copy = app.menuItems["Copy"].firstMatch
        XCTAssertTrue(copy.waitForExistence(timeout: UIWaitScale.scaled(10)), "Native range selection retains copy")
        capture(app, "native-markdown-text-selection")
        copy.tap()
        app.navigationBars.buttons["Close"].tap()
        XCTAssertTrue(relative.waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        open("image.png")
        let raster = app.descendants(matching: .any)["files.raster"].firstMatch
        XCTAssertTrue(raster.waitForExistence(timeout: UIWaitScale.scaled(20))); XCTAssertTrue(raster.isHittable)
        capture(app, "native-image-preview")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        open("report.pdf")
        XCTAssertTrue(raster.waitForExistence(timeout: UIWaitScale.scaled(20)))
        XCTAssertTrue(app.staticTexts["1/2"].exists)
        app.buttons["files.nextPage"].tap()
        XCTAssertTrue(app.staticTexts["2/2"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        capture(app, "native-pdf-second-page")
        app.buttons["files.options"].tap(); app.buttons["Export a copy"].tap()
        let exportName = app.textFields["DOCPicker.filenameTextField"]
        XCTAssertTrue(exportName.waitForExistence(timeout: UIWaitScale.scaled(15)), "Export opens the native destination picker")
        XCTAssertEqual(exportName.value as? String, "report")
        // Files persists across app reinstalls and fixture runs on this simulator.
        // Keep the real save independent of earlier exports without replacing them.
        let uniqueExportName = "report-\(UUID().uuidString)"
        exportName.tap()
        clearTextField(exportName)
        exportName.typeText(uniqueExportName)
        XCTAssertEqual(exportName.value as? String, uniqueExportName)
        let save = app.buttons["Save"].firstMatch
        XCTAssertTrue(save.isHittable); XCTAssertTrue(save.isEnabled)
        let exportHierarchy = XCTAttachment(string: app.debugDescription)
        exportHierarchy.name = "native-export-picker-hierarchy"; exportHierarchy.lifetime = .keepAlways
        add(exportHierarchy)
        capture(app, "native-file-export-destination")
        save.tap()
        XCTAssertTrue(app.staticTexts["Copy saved."].waitForExistence(timeout: UIWaitScale.scaled(15)),
                      "Native save must finish successfully, not only open a picker")
        XCTAssertTrue(app.buttons["files.options"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.buttons["files.options"].tap(); app.buttons["Share a copy"].tap()
        XCTAssertTrue(app.otherElements["ActivityListView"].waitForExistence(timeout: UIWaitScale.scaled(10)), "Share hands the original file to the native system sheet")
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "report.pdf")).firstMatch.exists,
                      "Sharing preserves the original safe filename")
        capture(app, "native-original-file-share")
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)), "Process relaunch restores the confirmed Agent route")
        XCTAssertTrue(app.descendants(matching: .any)["sending.text"].firstMatch.exists)
        capture(app, "restored-confirmed-conversation")
        app.terminate()
    }

    func testTaskResultProcessWorkflow() async throws {
        let app = launch(language: "en", dark: false, large: false)
        if app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            let endpoint = try required("ENDPOINT")
            try await connectThroughPairing(app, endpoint: endpoint)
            approveSharingConsent(app)
        }
        let agent = try required("AGENT_ID")
        if app.buttons["agent." + agent].waitForExistence(timeout: UIWaitScale.scaled(5)) { app.buttons["agent." + agent].tap() }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        let turn = try required("RESULT_COMPLETED_TURN")
        let message = try required("RESULT_COMPLETED_MESSAGE")
        let failureTurn = try required("RESULT_FAILED_TURN")
        // Composite task-result labels expose the same identifier on their
        // status icon. Select the disclosure button, not that decorative image.
        let process = app.buttons.matching(NSPredicate(
            format: "identifier BEGINSWITH %@", "activities." + turn
        )).firstMatch
        func revealResultProcess() {
            // A previous scenario or cold launch can restore a newer window.
            // Scrolling alone cannot mount the older task-result turn.
            for _ in 0..<40 {
                if process.exists { break }
                let older = app.buttons["conversation.older"]
                guard older.exists else { break }
                reveal(older, in: app, fullyVisible: true)
                older.tap()
            }
            reveal(process, in: app, fullyVisible: true)
        }
        revealResultProcess()
        // The preceding visible brief replaces its placeholder asynchronously.
        // Wait for real content before locating the disclosure's tap position.
        let read = app.staticTexts.containing(NSPredicate(
            format: "label CONTAINS %@", try required("READ_MARKER")
        )).firstMatch
        XCTAssertTrue(read.waitForExistence(timeout: UIWaitScale.scaled(30)),
                      "Visible preceding brief loads before tapping task result controls")
        reveal(process, in: app, fullyVisible: true)
        XCTAssertTrue(process.isHittable)
        XCTAssertFalse(app.buttons["taskResult.source." + message].exists, "Completed results start folded")
        let failure = app.buttons.matching(NSPredicate(
            format: "identifier BEGINSWITH %@", "activities." + failureTurn
        )).firstMatch
        XCTAssertTrue(failure.exists)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "IOS_TASK_FAILURE_REASON")).firstMatch.exists, "Task failure stays visible although the receiving turn completed")
        capture(app, "task-results-collapsed")
        process.tap()
        XCTAssertTrue(app.buttons["activities.full." + turn].waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "Process disclosure expands before looking for task output")
        let output = app.buttons["taskResult.source." + message]
        reveal(output, in: app)
        XCTAssertTrue(output.isHittable)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "IOS_TASK_OUTPUT_COMPLETE")).firstMatch.exists)
        capture(app, "task-result-expanded")
        output.tap()
        let taskOutput = app.staticTexts["work.output"]
        XCTAssertTrue(taskOutput.waitForExistence(timeout: UIWaitScale.scaled(20)))
        XCTAssertTrue(taskOutput.label.contains("IOS_TASK_OUTPUT_COMPLETE"), "Explicit detail opens the authorized task output reader")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        revealResultProcess()
        XCTAssertTrue(process.isHittable)
        XCTAssertFalse(app.buttons["taskResult.source." + message].exists, "Cold launch folds completed process again")
    }

    func testVisibleBriefAutomaticallyUpdatesHomeUnreadCount() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        let agent = app.buttons["agent." + (try required("AGENT_ID"))]
        reveal(agent, in: app); agent.tap()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        let body = app.staticTexts.containing(NSPredicate(
            format: "label CONTAINS %@", "IOS_AUTOMATIC_READ_BRIEF")).firstMatch
        XCTAssertTrue(waitForContentInLatestWindow(body, in: app, timeout: 30),
                      "Load the newest real fixture brief")
        reveal(body, in: app, fullyVisible: true)
        XCTAssertTrue(body.isHittable)
        // Never invoke manual mark-read. The fixture enqueues a later real result
        // after baseline initialization, then verifies its actual cursor advance.
        capture(app, "automatic-read-visible-body")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let read = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            agent.exists && !agent.label.contains(" unread") &&
                !agent.label.contains("Unread unknown")
        }, object: nil)
        let initialRead = await XCTWaiter.fulfillment(of: [read], timeout: UIWaitScale.scaled(30))
        XCTAssertEqual(initialRead, .completed,
                       "Visible loaded body must clear the server-confirmed home badge")

        let control = try XCTUnwrap(URL(string: required("NODE_CONTROL_URL")))
        let endpoint = try XCTUnwrap(URL(string: required("ENDPOINT")))
        XCTAssertEqual(control.scheme, "http")
        XCTAssertEqual(control.host, "127.0.0.1")
        XCTAssertEqual(control.port, endpoint.port)
        XCTAssertEqual(control.path, "/fixture/node-availability")
        let url = control.deletingLastPathComponent().appendingPathComponent("automatic-read-followup")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.timeoutInterval = 60
        request.setValue("Bearer " + (try required("NODE_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
        let (_, response) = try await URLSession.shared.data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 204,
                       "The joining baseline must be persisted before the next brief")
        let unread = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            agent.exists && agent.label.contains(" unread")
        }, object: nil)
        let newUnread = await XCTWaiter.fulfillment(of: [unread], timeout: UIWaitScale.scaled(30))
        XCTAssertEqual(newUnread, .completed, "A new unseen result must first have a nonzero badge")
        capture(app, "automatic-read-new-unread")
        reveal(agent, in: app); agent.tap()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        let followup = app.staticTexts.containing(NSPredicate(
            format: "label CONTAINS %@", "IOS_AUTOMATIC_READ_FOLLOWUP_BRIEF")).firstMatch
        XCTAssertTrue(waitForContentInLatestWindow(followup, in: app, timeout: 30),
                      "Load the newest real fixture brief")
        reveal(followup, in: app, fullyVisible: true)
        XCTAssertTrue(followup.isHittable)
        capture(app, "automatic-read-followup-visible")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let cleared = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            agent.exists && !agent.label.contains(" unread") &&
                !agent.label.contains("Unread unknown")
        }, object: nil)
        let finalRead = await XCTWaiter.fulfillment(of: [cleared], timeout: UIWaitScale.scaled(30))
        XCTAssertEqual(finalRead, .completed, "Reading the new body must clear its known unread badge")
        request.url = control.deletingLastPathComponent().appendingPathComponent("automatic-read-confirmed")
        let (_, confirmedResponse) = try await URLSession.shared.data(for: request)
        XCTAssertEqual((confirmedResponse as? HTTPURLResponse)?.statusCode, 204,
                       "A real persisted cursor must advance through the followup brief")
        capture(app, "automatic-read-home-count")
    }

    private func waitForContentInLatestWindow(_ content: XCUIElement, in app: XCUIApplication,
                                              timeout: TimeInterval) -> Bool {
        let loaded = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            if content.exists { return true }
            // Restoration and content hydration can settle after the toolbar.
            // Follow the latest-window control when it actually appears,
            // instead of making one pre-load existence check.
            let latest = app.buttons["conversation.latest"]
            if latest.exists && latest.isEnabled && latest.isHittable { latest.tap() }
            return content.exists
        }, object: nil)
        return XCTWaiter.wait(for: [loaded], timeout: UIWaitScale.scaled(timeout)) == .completed
    }

    private func waitForRosterStatus(_ label: String, in app: XCUIApplication,
                                     file: StaticString = #filePath, line: UInt = #line) {
        let status = app.staticTexts["agents.connectionStatus"]
        let visible = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            status.exists && status.label == label && status.isHittable
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [visible], timeout: UIWaitScale.scaled(30)), .completed,
                       "Roster status must visibly become \(label)", file: file, line: line)
    }

    func testAgentsRosterMaximumTextSize() async throws {
        let endpoint = try required("ENDPOINT")
        // Prepare the named profile through ordinary onboarding, then change
        // the real system text size in the roster this case is testing.
        let app = launchClean(language: "en", dark: false, large: false)
        defer { app.terminate() }
        let name = "long-connection-name-department-research-development-and-infrastructure.fixture"
        let advanced = app.buttons["Advanced"]
        reveal(advanced, in: app); advanced.tap()
        let nameField = app.textFields["Network name"]
        reveal(nameField, in: app); nameField.tap(); nameField.typeText(name)
        let address = app.textFields["onboarding.address"]
        reveal(address, in: app); address.tap(); address.typeText(endpoint)
        XCTAssertEqual(address.value as? String, endpoint)
        let allowHTTP = app.switches["onboarding.allowHTTP"]
        let permission = allowHTTP.switches.firstMatch
        reveal(permission, in: app, fullyVisible: true); permission.tap()
        waitForValue(allowHTTP, "1")
        let next = app.buttons["onboarding.checkAddress"]
        reveal(next, in: app, fullyVisible: true)
        waitForEnabled(next)
        next.tap()
        XCTAssertTrue(app.switches["privacy.accept"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        agreeToSharingConsent(app)
        let proceed = app.buttons["privacy.continueLogin"]
        reveal(proceed, in: app)
        waitForEnabled(proceed)
        proceed.tap()
        XCTAssertTrue(app.navigationBars.buttons["onboarding.back"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        // Keep the saved profile, but start a fresh address screen so pairing
        // never depends on replacing existing text at the current caret.
        app.terminate()
        app.launchArguments.removeAll { $0 == TestingStateResetArgument.value }
        app.launch()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(15)))
        try await connectThroughPairing(app, endpoint: endpoint)
        waitForRosterStatus("Live", in: app)
        let status = app.staticTexts["agents.connectionStatus"]
        let ordinaryStatusHeight = status.frame.height
        try await changeSystemTextSize("accessibility-extra-extra-extra-large")
        let resized = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            status.exists && status.frame.height > ordinaryStatusHeight + 1
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [resized], timeout: UIWaitScale.scaled(10)), .completed,
                       "The roster must redraw at the verified system text size")
        let host = app.buttons["connection.manage"]
        let agent = app.buttons["agent." + (try required("AGENT_ID"))]
        XCTAssertTrue(host.isHittable)
        XCTAssertEqual(host.label, name, "The accessibility label must not truncate the host")
        XCTAssertTrue(agent.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(agent.isHittable)
        let liveHost = host.frame
        let liveAgent = agent.frame
        capture(app, "agents-maximum-text-size-live")

        try await changeFixtureNodeAvailability(false)
        waitForRosterStatus("Cached content · offline", in: app)
        let retry = app.buttons["agents.retry"]
        XCTAssertTrue(retry.isHittable)
        XCTAssertTrue(agent.isHittable)
        XCTAssertTrue(agent.label.contains("Status unavailable"))
        XCTAssertFalse(agent.label.contains("Cached content"))
        XCTAssertEqual(host.frame.height, liveHost.height, accuracy: 2)
        XCTAssertEqual(agent.frame.height, liveAgent.height, accuracy: 2)
        XCTAssertEqual(agent.frame.minY - host.frame.minY, liveAgent.minY - liveHost.minY, accuracy: 2)
        capture(app, "agents-maximum-text-size-offline")
        // Tap while the button is still observable, before background recovery
        // can make it disappear. This must not activate the host link.
        retry.tap()
        XCTAssertFalse(app.buttons["connection.add"].exists)
        // A row can be hittable even when the floating search bar covers its
        // bottom edge. Verify the complete accessibility-sized row can scroll clear.
        reveal(agent, in: app, fullyVisible: true)
        XCTAssertTrue(agent.label.contains("Status unavailable"))
        let scrolledOfflineAgent = agent.frame
        capture(app, "agents-maximum-text-size-offline-scrolled")
        try await changeFixtureNodeAvailability(true)
        waitForRosterStatus("Live", in: app)
        XCTAssertEqual(agent.frame.minY, scrolledOfflineAgent.minY, accuracy: 2,
                       "Recovering from offline must preserve the scrolled row position")
        let retryRemoved = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in !retry.exists },
                                                     object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [retryRemoved], timeout: UIWaitScale.scaled(10)), .completed,
                       "The recovered roster must not expose an invisible retry action")
        capture(app, "agents-maximum-text-size-recovered")
    }

    func testOfflineReadingCacheColdLaunchAndRetry() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        let agentID = try required("AGENT_ID")
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        let agent = app.buttons["agent." + agentID]
        let host = app.buttons["connection.manage"]
        waitForRosterStatus("Live", in: app)
        XCTAssertTrue(host.isHittable)
        XCTAssertTrue(agent.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(agent.isHittable)
        let liveHost = host.frame
        let liveAgent = agent.frame
        reveal(agent, in: app); agent.tap()
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(30)), "Populate the cache from an authenticated online reader")
        if app.buttons["conversation.latest"].exists { app.buttons["conversation.latest"].tap() }
        let older = app.buttons["conversation.older"]
        for _ in 0..<40 {
            if older.exists { break }
            app.swipeDown()
        }
        reveal(older, in: app); older.tap()
        let timestamp = app.staticTexts["conversation.time." + (try required("HISTORY_OLDER_TOP"))]
        let historicalActivities = app.buttons["activities." + (try required("HISTORY_OLDER_TOP"))]
        let body = app.staticTexts.containing(NSPredicate(
            format: "label CONTAINS %@", try required("OFFLINE_BODY_MARKER"))).firstMatch
        func assertRestoredPosition() {
            let positioned = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                guard timestamp.exists, timestamp.isHittable else { return false }
                let chrome = app.descendants(matching: .any)["conversation.connectionStatus"].firstMatch
                let top = max(app.navigationBars.firstMatch.frame.maxY, chrome.exists ? chrome.frame.maxY : 0)
                return timestamp.frame.minY >= top - 2 && timestamp.frame.minY <= top + 80
            }, object: nil)
            let result = XCTWaiter.wait(for: [positioned], timeout: UIWaitScale.scaled(20))
            if result != .completed { capture(app, "historical-position-restoration-failure") }
            XCTAssertEqual(result, .completed,
                           "The saved historical turn must restore near the reader's unobscured top")
            XCTAssertTrue(historicalActivities.exists, "The restored historical turn must retain its activity disclosure")
        }
        assertRestoredPosition()
        XCTAssertTrue(body.waitForExistence(timeout: UIWaitScale.scaled(30)), "The real historical brief body must be fetched through UI")
        capture(app, "online-history-before-cache-cold-launch")

        // Termination precedes the fixture outage: no running app or live stream
        // can supply the offline reader with an in-memory snapshot.
        app.terminate()
        try await changeFixtureNodeAvailability(false)
        app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)),
                      "A confirmed cached session must not fall back to login when its node is unavailable")
        let statusButton = waitForConversationConnection("Cached content · offline", in: app, timeout: 30)
        statusButton.tap()
        XCTAssertTrue(app.staticTexts["conversation.readOnly"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        app.buttons["conversation.connectionClose"].tap()
        assertRestoredPosition()
        XCTAssertTrue(body.waitForExistence(timeout: UIWaitScale.scaled(10)), "Cold offline launch must retain the fetched brief body")
        XCTAssertFalse(app.staticTexts["conversation.notCached"].exists)
        // Offline keeps the composer available: input and local drafts work without a connection.
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(10)), "Offline must not block input")
        XCTAssertTrue(app.otherElements["sending.composer"].exists)
        XCTAssertTrue(app.buttons["sending.enqueue"].exists)
        editor.tap()
        editor.typeText("offline draft")
        XCTAssertEqual(app.buttons.matching(NSPredicate(
            format: "identifier BEGINSWITH %@", "brief.load.")).count, 0,
                       "Uncached offline briefs must not offer a network load action")
        capture(app, "offline-cold-launch-cached-body-and-position")

        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(agent.waitForExistence(timeout: UIWaitScale.scaled(10)), "The cached Agent roster must survive process death")
        waitForRosterStatus("Cached content · offline", in: app)
        XCTAssertTrue(host.isHittable)
        XCTAssertTrue(agent.isHittable)
        XCTAssertTrue(app.buttons["agents.retry"].isHittable)
        XCTAssertFalse(agent.label.contains("Cached content"), "Cache state belongs to the roster header, not every Agent")
        XCTAssertTrue(agent.label.contains("Status unavailable"), "An unverified Agent still exposes Unknown to VoiceOver")
        XCTAssertEqual(host.frame.height, liveHost.height, accuracy: 2)
        XCTAssertEqual(agent.frame.height, liveAgent.height, accuracy: 2)
        XCTAssertEqual(agent.frame.minY - host.frame.minY, liveAgent.minY - liveHost.minY, accuracy: 2)
        capture(app, "offline-roster-stable-connection-and-agent-rows")
        reveal(agent, in: app); agent.tap()
        func assertReopenedAtLatest(_ turnID: String) {
            let latestTurn = app.buttons["activities." + turnID]
            let latestVisible = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                latestTurn.exists && latestTurn.isHittable && !app.buttons["conversation.latest"].exists
            }, object: nil)
            let result = XCTWaiter.wait(for: [latestVisible], timeout: UIWaitScale.scaled(10))
            if result != .completed { capture(app, "offline-reopen-position-failure") }
            XCTAssertEqual(result, .completed,
                           "Opening a conversation from Agents must show the latest turn without a scroll, even with a saved historical position")
        }
        try assertReopenedAtLatest(required("HISTORY_LATEST_TURN"))
        for _ in 0..<40 {
            if older.exists { break }
            app.swipeDown()
        }
        reveal(older, in: app); older.tap()
        assertRestoredPosition()
        XCTAssertTrue(body.waitForExistence(timeout: UIWaitScale.scaled(10)), "Reopening at the latest message must not discard cached history")
        waitForConversationConnection("Cached content · offline", in: app).tap()
        XCTAssertTrue(app.staticTexts["conversation.readOnly"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        let retry = app.buttons["conversation.retry"]
        XCTAssertTrue(retry.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(retry.label, "Retry")
        try await changeFixtureNodeAvailability(true)
        retry.tap()
        let message = app.staticTexts["conversation.connectionMessage"]
        let writable = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Live"),
                                                 object: message)
        XCTAssertEqual(XCTWaiter.wait(for: [writable], timeout: UIWaitScale.scaled(30)), .completed)
        XCTAssertFalse(app.staticTexts["conversation.readOnly"].exists)
        app.buttons["conversation.connectionClose"].tap()
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(30)), "Explicit UI retry must establish a fresh online bootstrap")
        waitForConversationConnection("Live", in: app)
        XCTAssertFalse(app.buttons["onboarding.scan"].exists)
        XCTAssertTrue(body.waitForExistence(timeout: UIWaitScale.scaled(10)))
        capture(app, "offline-cache-explicit-ui-retry-live")
    }

    func testLiveInterruptionRecoversInPlace() async throws {
        try await verifyLiveInterruption(large: false)
    }

    func testLiveInterruptionMaximumTextSize() async throws {
        try await verifyLiveInterruption(large: true)
    }

    @discardableResult
    private func waitForConversationConnection(_ value: String, in app: XCUIApplication,
                                               timeout: TimeInterval = 10) -> XCUIElement {
        let button = app.buttons["conversation.connectionStatus"].firstMatch
        let state = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            button.exists && (button.value as? String) == value
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [state], timeout: UIWaitScale.scaled(timeout)), .completed,
                       "The compact connection action must expose \(value)")
        return button
    }

    private func verifyLiveInterruption(large: Bool) async throws {
        try await connectForSharing(large: large)
        let app = launch(language: "en", dark: false, large: large)
        defer { app.terminate() }
        // A preceding sweep case can restore straight into its conversation;
        // this case starts from the roster like a fresh sign-in.
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        let agent = app.buttons["agent." + (try required("AGENT_ID"))]
        reveal(agent, in: app); agent.tap()
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(30)), "The live session must open before the interruption")
        let turnTime = app.staticTexts.matching(NSPredicate(
            format: "identifier BEGINSWITH %@", "conversation.time.")).firstMatch
        XCTAssertTrue(turnTime.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "A visible turn must anchor the reading position before the interruption")
        let statusButton = waitForConversationConnection("Live", in: app)
        let viewport = app.scrollViews["conversation.viewport"]
        XCTAssertTrue(viewport.exists)
        let composer = app.otherElements["sending.composer"].firstMatch
        let onlineViewport = viewport.frame
        let onlineAction = statusButton.frame
        let onlineComposer = composer.frame
        // A connection or sheet transition keeps the chrome settling after the
        // action returns, so a single read can catch an all-zero or half-laid-out
        // frame. Poll until two consecutive samples agree, then assert on that
        // settled sample: a bounded wait instead of one mid-transition snapshot.
        let stableChromeTimeout = UIWaitScale.scaled(10)
        func assertStableChrome(_ phase: String) {
            let chrome: [(name: String, element: XCUIElement, baseline: CGRect)] = [
                ("conversation.viewport", viewport, onlineViewport),
                ("conversation.connectionStatus", statusButton, onlineAction),
                ("sending.composer", composer, onlineComposer),
            ]
            var previousFrames: [CGRect] = []
            var stableSamples = 0
            let stable = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                let frames = chrome.map { $0.element.frame }
                if frames == previousFrames {
                    stableSamples += 1
                } else {
                    stableSamples = 0
                }
                previousFrames = frames
                return stableSamples >= 2 && frames.allSatisfy { !$0.isEmpty }
            }, object: nil)
            let settled = XCTWaiter.wait(for: [stable], timeout: stableChromeTimeout) == .completed
            let measured = chrome.map { $0.element.frame }
            let report = zip(chrome, measured)
                .map { item, frame in "\(item.name): measured \(frame), baseline \(item.baseline)" }
                .joined(separator: "; ")
            XCTAssertTrue(settled && measured.allSatisfy { !$0.isEmpty },
                          "Chrome did not settle in phase \"\(phase)\" within \(stableChromeTimeout)s: \(report)")
            XCTAssertEqual(measured[0].minY, onlineViewport.minY, accuracy: 1,
                           "Chrome shifted in phase \"\(phase)\": \(report)")
            XCTAssertEqual(measured[0].height, onlineViewport.height, accuracy: 1,
                           "Chrome shifted in phase \"\(phase)\": \(report)")
            XCTAssertEqual(measured[1].height, onlineAction.height, accuracy: 1,
                           "Chrome shifted in phase \"\(phase)\": \(report)")
            XCTAssertEqual(measured[2].minY, onlineComposer.minY, accuracy: 1,
                           "Chrome shifted in phase \"\(phase)\": \(report)")
        }
        capture(app, "live-interruption-before")

        // Cut both ends of every established stream while the session is being
        // read live. A sustained outage must degrade honestly to offline while
        // keeping the conversation the reader is looking at.
        try await changeFixtureNodeAvailability(false)
        waitForConversationConnection("Cached content · offline", in: app)
        XCTAssertTrue(turnTime.exists,
                      "The interruption must not clear the conversation being read")
        assertStableChrome("offline")
        capture(app, "live-interruption-offline")
        statusButton.tap()
        let offlineMessage = app.staticTexts["conversation.connectionMessage"]
        XCTAssertTrue(offlineMessage.waitForExistence(timeout: UIWaitScale.scaled(10)))
        // `ReadingPresentation.connectionStatusKey` keeps the background
        // verification label ahead of the plain offline one (#3604), so a
        // sustained outage legitimately alternates between both cached labels
        // while the client retries the dropped node with backoff. Wait for the
        // detail to settle inside that family instead of sampling one frame.
        let cachedOutageLabels = ["Cached content · offline", "Cached content · refreshing…"]
        let detailSettled = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            cachedOutageLabels.contains(offlineMessage.label)
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [detailSettled], timeout: UIWaitScale.scaled(10)), .completed,
                       "The outage detail must report cached content, got \(offlineMessage.label)")
        XCTAssertTrue(cachedOutageLabels.contains(offlineMessage.label),
                      "The outage detail must stay cached, got \(offlineMessage.label)")
        XCTAssertFalse(offlineMessage.label.contains("Live"),
                       "A dropped connection must never present the detail as live")
        XCTAssertTrue(app.staticTexts["conversation.readOnly"].exists)
        XCTAssertTrue(app.buttons["conversation.retry"].isHittable)
        capture(app, "live-interruption-offline-details")
        app.buttons["conversation.connectionClose"].tap()
        openModelSettings(app)
        let modelOffline = app.staticTexts["sending.model.offline"]
        let modelClose = app.buttons["sending.model.close"]
        XCTAssertTrue(modelOffline.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "An offline conversation must show a reconnect notice, not try to load model settings")
        XCTAssertFalse(app.buttons["sending.model.apply"].exists,
                       "Offline model settings must not expose a write action")
        capture(app, "live-interruption-offline-model")
        modelClose.tap()
        assertStableChrome("offline after model settings")

        // Unbounded recovery backoff reconnects on its own once the node
        // returns, and the session recovers in place: no onboarding fallback,
        // no roster bounce, no rebuilding of the conversation being read.
        try await changeFixtureNodeAvailability(true)
        waitForConversationConnection("Live", in: app, timeout: 45)
        XCTAssertFalse(app.buttons["onboarding.scan"].exists, "Recovery must not fall back to onboarding")
        XCTAssertTrue(turnTime.waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "The recovered session must keep the conversation in place")
        XCTAssertTrue(editor.waitForExistence(timeout: UIWaitScale.scaled(10)), "The composer must return with the live session")
        assertStableChrome("recovered")
        capture(app, "live-interruption-recovered")
        openModelSettings(app)
        XCTAssertTrue(app.staticTexts["sending.model.effective"].waitForExistence(timeout: UIWaitScale.scaled(10)),
                      "The current model must be readable after the same conversation reconnects")
        XCTAssertFalse(modelOffline.exists)
        if !large {
            // Keep the previously loaded panel alive through an in-place
            // outage; recovery must replace its live snapshot without reopening.
            try await changeFixtureNodeAvailability(false)
            XCTAssertTrue(modelOffline.waitForExistence(timeout: UIWaitScale.scaled(45)))
            XCTAssertFalse(app.staticTexts["sending.model.effective"].exists)
            XCTAssertFalse(app.buttons["sending.model.apply"].exists)
            try await changeFixtureNodeAvailability(true)
            XCTAssertTrue(app.staticTexts["sending.model.effective"].waitForExistence(timeout: UIWaitScale.scaled(60)))
            XCTAssertFalse(modelOffline.exists)
        }
        modelClose.tap()
        assertStableChrome("recovered after model settings")
    }

    func testOfflineReadingCacheSignOutBoundary() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        if app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(5)) {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        let agent = app.buttons["agent." + (try required("AGENT_ID"))]
        reveal(agent, in: app); agent.tap()
        XCTAssertTrue(app.descendants(matching: .any)["sending.text"].firstMatch.waitForExistence(timeout: UIWaitScale.scaled(30)))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let manage = app.buttons["connection.manage"]
        XCTAssertTrue(manage.waitForExistence(timeout: UIWaitScale.scaled(10))); manage.tap()
        let signOut = app.buttons["Sign out"]
        reveal(signOut, in: app); signOut.tap()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(20)))
        app.terminate()
        try await changeFixtureNodeAvailability(false)
        app.launch()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(20)))
        try assertNoCachedSessionUI(app)
        capture(app, "signed-out-offline-cache-inaccessible")
        try await changeFixtureNodeAvailability(true)
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["onboarding.scan"].waitForExistence(timeout: UIWaitScale.scaled(20)),
                      "Restoring the node cannot restore an explicitly signed-out reading context")
        try assertNoCachedSessionUI(app)
    }

    func testConversationHistoryWindowPosition() async throws {
        try await connectForSharing()
        let app = launch(language: "en", dark: false, large: false)
        defer { app.terminate() }
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(10)) {
            let agent = app.buttons["agent." + (try required("AGENT_ID"))]
            reveal(agent, in: app); agent.tap()
        }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        if app.buttons["conversation.latest"].exists { app.buttons["conversation.latest"].tap() }
        let older = app.buttons["conversation.older"]
        // The lazy older-window control is above the initial latest position.
        for _ in 0..<40 {
            if older.exists { break }
            app.swipeDown()
        }
        reveal(older, in: app); older.tap()
        func assertTop(_ id: String) {
            let timestamp = app.staticTexts["conversation.time." + id]
            let status = app.navigationBars.firstMatch
            // A hittable target can still precede the native ID scroll's
            // committed layout. Wait for the same geometry we assert below.
            let positioned = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                guard timestamp.exists, timestamp.isHittable else { return false }
                let chromeTop = status.exists ? status.frame.maxY : app.navigationBars.firstMatch.frame.maxY
                let top = max(app.scrollViews["conversation.viewport"].frame.minY, chromeTop)
                return timestamp.frame.minY >= top - 2 && timestamp.frame.minY <= top + 50
            }, object: nil)
            let result = XCTWaiter.wait(for: [positioned], timeout: UIWaitScale.scaled(20))
            if result != .completed {
                capture(app, "native-window-position-timeout")
                let hierarchy = XCTAttachment(string: app.debugDescription)
                hierarchy.name = "native-window-position-timeout"; hierarchy.lifetime = .keepAlways
                add(hierarchy)
            }
            let viewport = app.scrollViews["conversation.viewport"].frame
            let chromeTop = status.exists ? status.frame.maxY : app.navigationBars.firstMatch.frame.maxY
            XCTAssertEqual(result, .completed,
                "Window navigation must finish positioning its first turn; "
                + "turn=\(timestamp.frame), viewport=\(viewport), status=\(status.frame)")
            XCTAssertTrue(status.exists)
            // Exclude the navigation bar from the scroll view's AX frame.
            let top = max(viewport.minY, status.frame.maxY)
            XCTAssertGreaterThanOrEqual(timestamp.frame.minY, top - 2)
            XCTAssertLessThanOrEqual(timestamp.frame.minY, top + 50,
                "Window navigation must position its first turn, not just change the underlying range; "
                + "turn=\(timestamp.frame), viewport=\(viewport), chromeTop=\(chromeTop)")
        }
        capture(app, "native-older-turn-window-before-assertion")
        assertTop(try required("HISTORY_OLDER_TOP"))
        capture(app, "native-older-turn-window-position")
        let newer = app.buttons["conversation.newer"]
        reveal(newer, in: app); newer.tap()
        let positionHierarchy = XCTAttachment(string: app.debugDescription)
        positionHierarchy.name = "native-window-position-controls"; positionHierarchy.lifetime = .keepAlways
        add(positionHierarchy)
        capture(app, "native-window-after-newer-tap")
        assertTop(try required("HISTORY_NEWER_TOP"))
        capture(app, "native-newer-turn-window-position")
        let anchor = app.staticTexts["conversation.time." + (try required("HISTORY_NEWER_TOP"))]
        let historicalY = anchor.frame.minY
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        editor.tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertEqual(anchor.frame.minY, historicalY, accuracy: 3,
                       "Opening the keyboard while reading history must not pull the viewport to the tail")
        editor.typeText("IOS_LAYOUT_DRAFT\nsecond line\nthird line\nfourth line")
        XCTAssertEqual(anchor.frame.minY, historicalY, accuracy: 3,
                       "Growing the composer must preserve the historical top anchor")
        capture(app, "native-history-multiline-keyboard-position")
        // AX exposes the scroll view behind its safe-area insets. Start in the
        // actual message region, not the composer/keyboard covering that frame.
        let status = app.navigationBars.firstMatch
        let messageTop = status.frame.maxY
        let messageBottom = editor.frame.minY
        XCTAssertGreaterThan(messageBottom - messageTop, 40)
        let dragStart = app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(
            dx: app.frame.midX, dy: messageTop + (messageBottom - messageTop) * 0.7))
        let dragEnd = app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(
            dx: app.frame.midX, dy: app.frame.maxY - 10))
        dragStart.press(forDuration: 0.1, thenDragTo: dragEnd)
        let dismissed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"),
                                                object: app.keyboards.firstMatch)
        XCTAssertEqual(XCTWaiter.wait(for: [dismissed], timeout: UIWaitScale.scaled(10)), .completed)
        XCTAssertTrue(anchor.isHittable, "Interactive keyboard dismissal must stay in the historical window")
        let latest = app.buttons["conversation.latest"]
        XCTAssertTrue(latest.exists)
        latest.tap()
        let following = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: latest)
        XCTAssertEqual(XCTWaiter.wait(for: [following], timeout: UIWaitScale.scaled(10)), .completed,
                       "Explicit Latest must still resume tail following")
    }

    func testLostResponseAndProcessRecovery() async throws {
        let marker = "IOS_LOST_RESPONSE_SEND"
        let app = launch(language: "en", dark: false, large: false)
        // The maximum-size composer case intentionally returns to Agents.
        // Establish selection before testing restoration after process death.
        if !app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)) {
            XCTAssertTrue(app.buttons["settings.open"].waitForExistence(timeout: UIWaitScale.scaled(15)))
            let agent = app.buttons["agent." + (try required("AGENT_ID"))]
            XCTAssertTrue(agent.waitForExistence(timeout: UIWaitScale.scaled(15)))
            reveal(agent, in: app); agent.tap()
        }
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        let editor = app.descendants(matching: .any)["sending.text"].firstMatch
        editor.tap(); editor.typeText(marker)
        // The preceding composer case legitimately preserves its unsent draft.
        let frozenText = try XCTUnwrap(editor.value as? String)
        XCTAssertTrue(frozenText.contains(marker))
        app.buttons["sending.enqueue"].tap()
        func openQueue() {
            app.buttons["sending.options"].tap(); app.buttons["sending.queue"].tap()
        }
        openQueue()
        let unknown = app.staticTexts["sending.state.unknown"]
        XCTAssertTrue(unknown.waitForExistence(timeout: UIWaitScale.scaled(30)))
        let row = app.cells.containing(.staticText, identifier: frozenText).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(row.staticTexts["sending.state.unknown"].exists)
        let uuid = row.staticTexts.matching(NSPredicate(format:
            "label MATCHES %@", "[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")).firstMatch.label
        XCTAssertNotNil(UUID(uuidString: uuid))
        capture(app, "lost-response-unknown-immutable-request")
        app.terminate(); app.launch()
        XCTAssertTrue(app.buttons["conversation.more"].waitForExistence(timeout: UIWaitScale.scaled(30)))
        openQueue()
        let entry = app.cells.containing(.staticText, identifier: frozenText).firstMatch
        XCTAssertTrue(entry.waitForExistence(timeout: UIWaitScale.scaled(10)), "Process death retains the frozen text")
        XCTAssertTrue(entry.staticTexts["sending.state.unknown"].waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(entry.staticTexts["sending.requestID." + uuid].exists,
                      "Process death retains the original UUID")
        var request = URLRequest(url: try XCTUnwrap(URL(string: required("LOSS_CONTROL_URL"))))
        request.httpMethod = "POST"
        request.setValue("Bearer " + (try required("LOSS_CONTROL_TOKEN")), forHTTPHeaderField: "Authorization")
        let (_, response) = try await URLSession.shared.data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 204)
        let retry = entry.buttons["sending.retry." + uuid]
        XCTAssertTrue(retry.waitForExistence(timeout: UIWaitScale.scaled(10)))
        XCTAssertTrue(retry.isEnabled, "The original request must be explicitly retryable after restoration")
        let queueGeometry = XCTAttachment(string: app.debugDescription)
        queueGeometry.name = "lost-response-restored-queue-controls"
        queueGeometry.lifetime = .keepAlways; add(queueGeometry)
        reveal(retry, in: app); retry.tap()
        // The retried send must round-trip the real daemon; keep the same
        // wide window as the primary outbox acceptance wait.
        XCTAssertTrue(entry.staticTexts["sending.state.received"].waitForExistence(timeout: UIWaitScale.scaled(60)))
        XCTAssertTrue(entry.staticTexts["sending.requestID." + uuid].exists)
        capture(app, "lost-response-explicit-retry-received")
        app.terminate()
    }
}
