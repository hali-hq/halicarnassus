import XCTest

/// Chats with no project against a Mac with no projects (`smoke-test.sh`
/// runs it, with `HAL_PAIR_LINK_8`: a fake host started with
/// `--no-projects`): the drawer lists the "No project" group, its seeded
/// chat draws what this app can't (an unknown kind, no output, unfinished
/// turns) quietly, its new-thread screen offers no worktree, a chat starts there, and the first chat listed
/// is archived and restored from the hub. `HAL_PAIR_LINK_8` may name a real
/// test instance too (Allow it there), and `HAL_TEXT_SIZE` a text size.
final class ProjectlessUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testProjectless() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_8"], "HAL_PAIR_LINK_8 isn't set")
        app.launchArguments = ["-hal-reset"]
        // A text size to check the screens at (`HAL_TEXT_SIZE`, a
        // `UIContentSizeCategory` raw value such as
        // `UICTContentSizeCategoryAccessibilityXXXL`).
        if let size = env["HAL_TEXT_SIZE"], !size.isEmpty {
            app.launchArguments += ["-UIPreferredContentSizeCategoryName", size]
        }
        app.launch()
        pair(link)

        // The group is listed with no project beside it.
        let group = app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", "No project")).firstMatch
        XCTAssertTrue(group.waitForExistence(timeout: timeout), "No project isn't listed")
        shot("projectless-drawer")
        group.tap()
        XCTAssertTrue(app.staticTexts["hub.title"].waitForExistence(timeout: timeout), "no hub")
        XCTAssertEqual(app.staticTexts["hub.title"].label, "No project")
        shot("projectless-hub")

        // What a phone draws quietly (the trip chat): a kind from a newer Mac
        // inside a group of calls, a call with no output, and turns that
        // didn't finish.
        let trip = liveRow("Plan a weekend trip")
        XCTAssertTrue(trip.waitForExistence(timeout: timeout), "no trip chat")
        trip.tap()
        XCTAssertTrue(
            app.staticTexts["Plan a weekend trip to the coast"].waitForExistence(timeout: timeout), "the chat didn't open")
        shot("projectless-quiet-items")
        let stopped = turnEnd("Interrupted for 1m 35s · $0.0123")
        XCTAssertTrue(stopped.waitForExistence(timeout: timeout), "the interrupted turn reads wrong")
        XCTAssertTrue(turnEnd("Ended with an error for 4.2s · $0.0007").exists, "the failed turn reads wrong")
        let unknown = app.staticTexts["Update the app to see this item"]
        let calls = app.buttons["toolGroup"].firstMatch
        XCTAssertTrue(calls.waitForExistence(timeout: timeout), "the unknown item split the calls' group")
        XCTAssertFalse(unknown.exists, "a folded group shows the unknown item")
        calls.tap()
        XCTAssertTrue(unknown.waitForExistence(timeout: 5), "an unknown item left a gap")
        let bash = app.buttons.matching(identifier: "transcript.tool")
            .matching(NSPredicate(format: "label CONTAINS %@", "Bash")).firstMatch
        XCTAssertTrue(bash.waitForExistence(timeout: 5), "no Bash call")
        bash.tap()
        XCTAssertTrue(app.staticTexts["(no output)"].waitForExistence(timeout: 5), "empty output shows nothing")
        shot("projectless-quiet-items-open")
        app.buttons["thread.back"].tap()
        XCTAssertTrue(app.staticTexts["hub.title"].waitForExistence(timeout: timeout), "no hub")

        // A new chat: no worktree to choose.
        let new = app.buttons["hub.newThread"]
        XCTAssertTrue(new.waitForExistence(timeout: timeout), "no New thread")
        new.tap()
        let prompt = app.textFields["newThread.prompt"]
        XCTAssertTrue(prompt.waitForExistence(timeout: timeout), "no prompt")
        XCTAssertTrue(
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "in a folder of its own")).firstMatch
                .waitForExistence(timeout: timeout),
            "the greeting doesn't say No project")
        XCTAssertFalse(app.buttons["newThread.worktree"].exists, "a chat with no project offers a worktree")
        shot("projectless-new")
        prompt.tap()
        prompt.typeText("Pack for a rainy weekend")
        shot("projectless-new-typing")
        if env["HAL_TEXT_SIZE"]?.isEmpty == false {
            // Large text with the keyboard up: the greeting scrolls, all of it.
            app.scrollViews["newThread.greeting"].swipeUp()
            shot("projectless-new-scrolled")
        }
        app.buttons["newThread.start"].tap()
        let transcript = app.scrollViews["thread.transcript"]
        XCTAssertTrue(transcript.waitForExistence(timeout: timeout), "the chat didn't open")
        XCTAssertTrue(
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Pack for a rainy weekend")).firstMatch
                .waitForExistence(timeout: timeout),
            "the prompt isn't in the transcript")
        shot("projectless-chat")
        let back = app.buttons["thread.back"]
        back.tap()
        XCTAssertTrue(waitUntil { !back.exists }, "Back didn't show the hub")

        // Archived from the hub, then restored from the Archived view: the
        // first chat listed (a real Mac titles chats itself).
        let row = app.buttons.matching(identifier: "hub.thread").firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout), "the group's chats aren't listed")
        let title = String(row.label.split(separator: ",").first ?? "")
        row.press(forDuration: 1.0)
        let archive = button("hub.archive", "Archive")
        XCTAssertTrue(archive.waitForExistence(timeout: 5), "no Archive in the row's menu")
        archive.tap()
        let gone = liveRow(title)
        XCTAssertTrue(waitUntil(timeout: timeout) { !gone.exists }, "the archived chat stayed in the list")
        app.buttons["hub.mode.archived"].tap()
        let archived = app.buttons.matching(identifier: "archived.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
        XCTAssertTrue(archived.waitForExistence(timeout: timeout), "not in the group's archive")
        archived.tap()
        let restore = app.buttons["archived.restore"]
        XCTAssertTrue(restore.waitForExistence(timeout: timeout), "no Restore")
        restore.tap()
        XCTAssertTrue(app.textFields["composer.text"].waitForExistence(timeout: timeout), "no composer after Restore")
    }

    private func turnEnd(_ text: String) -> XCUIElement {
        app.staticTexts.matching(identifier: "transcript.turnEnd")
            .matching(NSPredicate(format: "label BEGINSWITH %@", text)).firstMatch
    }

    /// A menu's button, by its identifier or (where iOS drops that) its label.
    private func button(_ id: String, _ label: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "identifier == %@ OR label == %@", id, label)).firstMatch
    }

    private func liveRow(_ title: String) -> XCUIElement {
        app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
    }

    private func pair(_ link: String) {
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        field.tap()
        field.typeText(link)
        app.buttons["pair.submit"].tap()
        let match = app.buttons["pair.match"]
        XCTAssertTrue(match.waitForExistence(timeout: timeout), "no pairing code shown")
        match.tap()
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: 120), "no drawer after pairing")
    }

    private func waitUntil(timeout: TimeInterval = 5, _ condition: @escaping () -> Bool) -> Bool {
        let met = expectation(for: NSPredicate { _, _ in condition() }, evaluatedWith: nil)
        return XCTWaiter.wait(for: [met], timeout: timeout) == .completed
    }

    /// Save a screenshot as `<HAL_SHOT_DIR>/<name>-<HAL_SHOT_TAG>.png`, when asked to.
    private func shot(_ name: String) {
        guard let dir = env["HAL_SHOT_DIR"], !dir.isEmpty else { return }
        Thread.sleep(forTimeInterval: 0.6)
        let tag = env["HAL_SHOT_TAG"].map { "-\($0)" } ?? ""
        let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name)\(tag).png")
        do {
            try XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
        } catch {
            XCTFail("couldn't save \(url.path): \(error)")
        }
    }
}
