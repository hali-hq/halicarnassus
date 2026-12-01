import XCTest

/// Pairs with the fake host and checks the round trip (`smoke-test.sh` runs
/// it). The test runner's environment carries, from `TEST_RUNNER_*`:
/// `HAL_PAIR_LINK`, the fake host's pairing text; `HAL_SHOT_DIR`, when set
/// and not empty, a folder to save screenshots of each step in, named with
/// `HAL_SHOT_TAG`.
final class PairingUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30

    override func setUp() {
        continueAfterFailure = false
    }

    func testPairWithTheFakeHost() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK"], "HAL_PAIR_LINK isn't set")

        let app = XCUIApplication()
        app.launchArguments = ["-hal-reset"]
        app.launch()

        // Something that isn't a pairing code is refused.
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        let pair = app.buttons["pair.submit"]
        XCTAssertFalse(pair.isEnabled, "Pair is enabled with nothing pasted")
        field.tap()
        field.typeText("HAL-PAIR-3 nonsense")
        XCTAssertTrue(app.staticTexts["pair.error"].waitForExistence(timeout: 5), "no error for a bad code")
        XCTAssertFalse(pair.isEnabled, "Pair is enabled for a bad code")
        field.clearText()

        field.typeText(link)
        XCTAssertTrue(pair.isEnabled, "Pair isn't enabled for the fake host's code")
        shot("pair")
        pair.tap()

        // The codes to compare.
        let code = app.staticTexts["pair.code"]
        XCTAssertTrue(code.waitForExistence(timeout: timeout), "no pairing code shown")
        XCTAssertNotNil(
            code.label.range(of: #"^\d( \d)*(, \d( \d)*)*$"#, options: .regularExpression),
            "the code reads \(code.label)")
        shot("codes")
        app.buttons["pair.match"].tap()

        // Paired: the Mac's projects.
        let connection = app.staticTexts["home.connection"]
        XCTAssertTrue(connection.waitForExistence(timeout: timeout), "not paired")
        expect(connection, contains: "Connected to Fake Mac")
        XCTAssertTrue(
            app.descendants(matching: .any)["home.project"].firstMatch.waitForExistence(timeout: timeout),
            "no projects")
        XCTAssertTrue(app.staticTexts["halicarnassus"].exists, "the fake host's project isn't listed")
        shot("projects")

        // Started again, it connects with what it kept in the Keychain.
        app.terminate()
        app.launchArguments = []
        app.launch()
        XCTAssertTrue(connection.waitForExistence(timeout: timeout), "not paired after a restart")
        expect(connection, contains: "Connected to Fake Mac")

        // Unpaired, it's back to pairing.
        app.buttons["home.unpair"].tap()
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no pairing screen after unpairing")
    }

    /// A store that can't be read (a locked device) offers trying again, or
    /// forgetting and pairing again.
    func testUnreadableStore() {
        let app = XCUIApplication()
        app.launchArguments = ["-hal-reset", "-hal-unreadable"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["store.unreadable"].waitForExistence(timeout: timeout),
            "no unreadable-store screen")
        XCTAssertTrue(app.buttons["store.retry"].exists, "no Try again")
        shot("unreadable")
        app.buttons["store.forget"].tap()
        XCTAssertTrue(
            app.textFields["pair.link"].waitForExistence(timeout: timeout),
            "no pairing screen after forgetting")
    }

    private func expect(_ element: XCUIElement, contains text: String) {
        let matches = NSPredicate(format: "label CONTAINS %@", text)
        let found = expectation(for: matches, evaluatedWith: element)
        if XCTWaiter.wait(for: [found], timeout: timeout) != .completed {
            XCTFail("expected \"\(text)\", the screen says \"\(element.label)\"")
        }
    }

    /// Save a screenshot as `<HAL_SHOT_DIR>/<name>-<HAL_SHOT_TAG>.png`, when asked to.
    private func shot(_ name: String) {
        guard let dir = env["HAL_SHOT_DIR"], !dir.isEmpty else { return }
        let tag = env["HAL_SHOT_TAG"].map { "-\($0)" } ?? ""
        let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name)\(tag).png")
        do {
            try XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
        } catch {
            XCTFail("couldn't save \(url.path): \(error)")
        }
    }
}

private extension XCUIElement {
    func clearText() {
        guard let text = value as? String, !text.isEmpty else { return }
        tap()
        typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: text.count))
    }
}
