import XCTest

/// Code blocks in a long reply (`smoke-test.sh` runs it, with
/// `HAL_PAIR_LINK_9`, a fake host of its own): the fake host's reply of
/// about 15 KB ends in seven diff blocks, and each shows every line (#599),
/// with its added and removed lines colored.
final class CodeBlocksUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testLongReplyShowsEveryLine() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_9"], "HAL_PAIR_LINK_9 isn't set")
        app.launchArguments = ["-hal-reset"]
        app.launch()
        pair(link)
        openProject("website")
        openThread("Audit the agent config")

        // It opens at its end: the last block, 26 lines tall, not one.
        let last = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "# Hunk 7")).firstMatch
        XCTAssertTrue(last.waitForExistence(timeout: timeout), "no last diff block")
        shot("code-blocks-end")
        XCTAssertGreaterThan(last.frame.height, 300, "the last diff block is cut to \(last.frame.height) pt")
        // The blocks before it are whole too.
        let transcript = app.scrollViews["thread.transcript"]
        let second = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "# Hunk 2")).firstMatch
        for _ in 0..<6 where !(second.exists && second.isHittable) { transcript.swipeDown(velocity: .slow) }
        XCTAssertTrue(second.exists, "no second diff block")
        shot("code-blocks-hunks")
        XCTAssertGreaterThan(second.frame.height, 80, "the second diff block is cut to \(second.frame.height) pt")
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

    private func openProject(_ name: String) {
        let project = app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch
        XCTAssertTrue(project.waitForExistence(timeout: timeout), "\(name) isn't listed")
        project.tap()
        XCTAssertTrue(app.staticTexts["hub.title"].waitForExistence(timeout: timeout), "no hub")
    }

    private func openThread(_ title: String) {
        let row = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout), "\(title) isn't in the hub")
        row.tap()
        XCTAssertTrue(app.scrollViews["thread.transcript"].waitForExistence(timeout: timeout), "no transcript")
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
