import XCTest

/// A tool box opened whole with a tap, a cut one fetched on demand (#605), against a fake
/// host of its own: `HAL_PAIR_LINK_FULL`, its pairing text (and
/// `HAL_PAIR_LINK_FULL_OLD`, one started with `--old-mac`, for the older
/// Mac's note). Its "Read the build logs" thread has a 40 KB output, a 9 MB
/// one (cut at 8 MB) and a flaky one whose first fetch fails. Screenshots as
/// `HalUITests` takes them (`HAL_SHOT_DIR`, `HAL_SHOT_TAG`).
final class FullOutputUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testAFullOutputLoadsFailsAndEndsAtTheCap() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_FULL"], "HAL_PAIR_LINK_FULL isn't set")
        openLogs(link)

        // A cut input (its hint in the box) over an output that isn't cut: the
        // whole input is fetched on a tap.
        openRow("notes/build-report.md")
        XCTAssertTrue(reveal(box("transcript.toolOutput")).isHittable, "no Output box")
        XCTAssertTrue(app.staticTexts["Cut short · tap to see all"].exists, "no hint in the cut box")
        XCTAssertTrue(app.buttons["Open the full input"].exists, "VoiceOver can't open the box")
        XCTAssertTrue(app.buttons["Open the full output"].exists, "VoiceOver can't open the box")
        shot("tool-row")
        box("transcript.toolInput").tap()
        XCTAssertTrue(app.navigationBars["Input"].waitForExistence(timeout: timeout), "no Input viewer")
        XCTAssertTrue(app.buttons["Copy"].waitForExistence(timeout: timeout), "the whole input didn't load")
        shot("full-input-ready")
        close()
        openRow("notes/build-report.md")

        // The 40 KB log: the inline part stays, the whole of it opens on a tap.
        openRow("cat build.log")
        let show = box("transcript.toolOutput")
        XCTAssertTrue(reveal(show).isHittable, "no Output box")
        reveal(show).tap()
        XCTAssertTrue(line(1, of: "build.log").waitForExistence(timeout: timeout), "the whole output didn't load")
        XCTAssertTrue(app.buttons["Copy"].exists, "no Copy once it's loaded")
        shot("full-output-ready")
        close()

        // Its Input, not cut: opens as it is.
        reveal(box("transcript.toolInput")).tap()
        XCTAssertTrue(app.navigationBars["Input"].waitForExistence(timeout: timeout), "no Input viewer")
        close()
        openRow("cat build.log")

        // The 9 MB log: loading, then the first 8 MB under a note.
        openRow("cat huge.log")
        reveal(show).tap()
        XCTAssertTrue(
            app.staticTexts["Loading all of it…"].waitForExistence(timeout: 5), "no loading state")
        shot("full-output-loading")
        XCTAssertTrue(
            app.staticTexts["fullOutput.rest"].waitForExistence(timeout: 120), "no note past 8 MB")
        XCTAssertTrue(line(1, of: "huge.log").waitForExistence(timeout: timeout), "the 8 MB didn't show")
        shot("full-output-cap")
        close()
        openRow("cat huge.log")

        // The flaky log: the first fetch fails, Retry loads it.
        openRow("cat flaky.log")
        reveal(show).tap()
        let retry = app.buttons["Retry"]
        XCTAssertTrue(retry.waitForExistence(timeout: timeout), "no failure with Retry")
        shot("full-output-failed")
        retry.tap()
        XCTAssertTrue(line(1, of: "flaky.log").waitForExistence(timeout: timeout), "Retry didn't load it")
        close()
    }

    func testAnOlderMacShowsWhatThePhoneHas() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_FULL_OLD"], "HAL_PAIR_LINK_FULL_OLD isn't set")
        openLogs(link)
        openRow("cat build.log")
        XCTAssertTrue(reveal(app.staticTexts["Cut short: the rest is on the computer"]).exists, "no cut note")
        shot("full-output-old-mac")
        reveal(box("transcript.toolOutput")).tap()
        XCTAssertTrue(line(1, of: "build.log").waitForExistence(timeout: timeout), "the inline part didn't show")
        XCTAssertFalse(app.staticTexts["Loading all of it…"].exists, "an older Mac can't send the rest")
        shot("full-output-old-mac-viewer")
        close()
    }

    /// Tool inputs read as the Mac's do, a cut one fetched and read, an
    /// Agent's report and its steps, whose first fetch fails (#606).
    func testToolInputsReadAsTheMacsDo() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_FULL"], "HAL_PAIR_LINK_FULL isn't set")
        openLogs(link, thread: "Tidy the parser module")

        // Codex's diff, with each file's headers; the viewer keeps the source a tap away.
        openRow("2 files")
        XCTAssertTrue(reveal(text("diff --git a/src/parser.rs b/src/parser.rs")).exists, "no second file")
        shot("input-codex-diff")
        reveal(box("transcript.toolInput")).tap()
        let source = app.buttons["fullOutput.source"]
        XCTAssertTrue(source.waitForExistence(timeout: timeout), "no Source toggle")
        shot("input-viewer-formatted")
        source.tap()
        XCTAssertTrue(text("  \"file_path\": \"src/lexer.rs\",").waitForExistence(timeout: timeout), "no source")
        shot("input-viewer-source")
        close()
        openRow("2 files")

        // A cut Edit: its source, then read once the whole of it is in.
        openRow("src/token_table.rs")
        XCTAssertTrue(reveal(app.staticTexts["Cut short · tap to see all"]).exists, "no cut hint")
        reveal(box("transcript.toolInput")).tap()
        XCTAssertTrue(
            app.descendants(matching: .any)["fullOutput.readable"].waitForExistence(timeout: timeout),
            "the whole input wasn't read")
        shot("input-cut-edit-read")
        close()
        openRow("src/token_table.rs")

        openRow("3 tasks")
        XCTAssertTrue(reveal(text("Split the parser")).exists, "no checklist")
        shot("input-todos")
        openRow("3 tasks")

        // The Agent: steps from the meta; open, the first fetch fails, Retry loads them.
        let steps = app.descendants(matching: .any)["transcript.steps"]
        XCTAssertTrue(reveal(steps).exists, "no steps line")
        XCTAssertTrue(steps.label.hasPrefix("5 steps"), "steps line: \(steps.label)")
        openRow("Survey the parser")
        let retry = app.buttons["Retry"]
        XCTAssertTrue(reveal(retry).waitForExistence(timeout: timeout), "no failure with Retry")
        shot("steps-failed")
        retry.tap()
        XCTAssertTrue(reveal(text("src/lexer.rs")).waitForExistence(timeout: timeout), "the steps didn't load")
        XCTAssertTrue(reveal(text("Entry points")).exists, "no report")
        shot("steps-and-report")
    }

    private func text(_ label: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "label == %@", label)).firstMatch
    }

    /// The tool box `id` of the open row.
    private func box(_ id: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    /// Pair with `link` and open `thread`, its calls unfolded.
    private func openLogs(_ link: String, thread: String = "Read the build logs") {
        app.launchArguments = ["-hal-reset"]
        app.launch()
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        field.tap()
        field.typeText(link)
        app.buttons["pair.submit"].tap()
        let match = app.buttons["pair.match"]
        XCTAssertTrue(match.waitForExistence(timeout: timeout), "no pairing code shown")
        match.tap()
        let project = app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", "halicarnassus")).firstMatch
        XCTAssertTrue(project.waitForExistence(timeout: timeout), "halicarnassus isn't listed")
        project.tap()
        let row = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", thread)).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout), "the thread isn't in the hub")
        row.tap()
        XCTAssertTrue(app.scrollViews["thread.transcript"].waitForExistence(timeout: timeout), "no transcript")
        let group = app.buttons["toolGroup"].firstMatch
        // A group holding a pending approval starts open already.
        if group.waitForExistence(timeout: 5), !app.buttons["transcript.tool"].firstMatch.exists { group.tap() }
    }

    /// Tap the call whose row names `command` (opens or closes it).
    private func openRow(_ command: String) {
        let row = app.buttons.matching(identifier: "transcript.tool")
            .matching(NSPredicate(format: "label CONTAINS %@", command)).firstMatch
        _ = row.waitForExistence(timeout: timeout)
        // The transcript opens at its end: a row may be above it, or below.
        let transcript = app.scrollViews["thread.transcript"]
        for _ in 0..<8 where !(row.exists && row.isHittable) { transcript.swipeDown(velocity: .slow) }
        XCTAssertTrue(reveal(row).exists, "no row for \(command)")
        row.tap()
    }

    /// `element`, scrolled into view, clear of the bar and the composer
    /// (XCUITest calls an element under the bar hittable, and a tap there
    /// lands on the bar). The lazy list only makes rows near the screen:
    /// until it's made, it scrolls down to it; then a little at a time
    /// towards it.
    private func reveal(_ element: XCUIElement) -> XCUIElement {
        _ = element.waitForExistence(timeout: 3)
        let window = app.windows.firstMatch
        let clear = {
            element.exists && element.isHittable && element.frame.minY > window.frame.height * 0.15
                && element.frame.minY < window.frame.height * 0.7
        }
        for _ in 0..<16 where !clear() {
            let from = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
            let up = !element.exists || element.frame.minY >= window.frame.height * 0.7
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: up ? -200 : 120)))
        }
        return element
    }

    private func line(_ n: Int, of log: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "cat \(log): line      \(n) ")).firstMatch
    }

    private func close() {
        let close = app.buttons["Close"]
        close.tap()
        XCTAssertTrue(
            XCTWaiter.wait(
                for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: close)],
                timeout: 5) == .completed, "the viewer didn't close")
    }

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
