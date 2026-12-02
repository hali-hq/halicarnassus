import XCTest

/// Plugin views against the fake host (`smoke-test.sh` runs it, with
/// `HAL_PAIR_LINK_3` (a fake host of its own) and optionally `HAL_SHOT_DIR`/`HAL_SHOT_TAG`, as
/// `HalUITests`): a project panel in the hub's tabs and Customize tabs, an
/// interactive panel (an input submitted to the Mac and back, a lazy list,
/// a split's tabs, a menu, a refused capability's banner, ⋮ commands), the
/// conversation's panels pane, an app panel from the drawer and its chart
/// full screen, and nested slots in the kitchen sink.
final class PluginViewsUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testPluginViews() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_3"], "HAL_PAIR_LINK_3 isn't set")
        app.launchArguments = ["-hal-reset"]
        app.launch()
        pair(link)

        // A project's panels are tabs in its hub: Threads and the first two,
        // the rest under More.
        let halProject = app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", "halicarnassus")).firstMatch
        XCTAssertTrue(halProject.waitForExistence(timeout: timeout), "no project in the drawer")
        halProject.tap()
        let files = tab("Files")
        XCTAssertTrue(files.waitForExistence(timeout: timeout), "no Files tab")
        files.tap()
        XCTAssertTrue(text(containing: "Files").waitForExistence(timeout: timeout), "the Files panel didn't draw")
        shot("panel-tab")

        // Customize tabs: Notes moves up into the bar.
        app.buttons["hub.customize"].tap()
        XCTAssertTrue(app.buttons["customize.done"].waitForExistence(timeout: 5), "no Customize tabs")
        let notesUp = app.buttons.matching(identifier: "customize.up")
            .matching(NSPredicate(format: "label CONTAINS %@", "Notes")).firstMatch
        XCTAssertTrue(notesUp.exists, "Notes can't move up")
        notesUp.tap()
        shot("customize-tabs")
        app.buttons["customize.done"].tap()
        XCTAssertTrue(tab("Notes").waitForExistence(timeout: 5), "Notes didn't move into the bar")
        app.buttons["hub.customize"].tap()
        app.buttons["customize.reset"].tap()
        app.buttons["customize.done"].tap()

        // The tracker: an interactive panel, under More.
        app.buttons["hub.tabMore"].tap()
        let tracker = app.buttons["Tracker"].firstMatch
        XCTAssertTrue(tracker.waitForExistence(timeout: 5), "no Tracker under More")
        tracker.tap()
        let input = app.textFields["input:new"]
        XCTAssertTrue(input.waitForExistence(timeout: timeout), "the tracker didn't draw its input")
        // Typed and sent: the Mac adds the issue, its row comes, the input clears.
        input.tap()
        input.typeText("From the phone\n")
        // It goes to the top of the list: its row comes from the Mac.
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "From the phone")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout), "the new issue's row didn't come back")
        XCTAssertTrue(waitUntil { (input.value as? String ?? "").isEmpty || input.value as? String == input.placeholderValue },
            "the plugin's reset didn't clear the input")
        shot("tracker")
        row.tap()
        // The split shows as tabs on a phone: its Detail tab has the issue.
        let detail = app.buttons.matching(identifier: "split.tab").matching(NSPredicate(format: "label == %@", "Detail"))
            .firstMatch
        XCTAssertTrue(detail.waitForExistence(timeout: 5), "no split tabs")
        detail.tap()
        let status = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Status: todo")).firstMatch
        XCTAssertTrue(status.waitForExistence(timeout: timeout), "no issue detail")
        // Its menu, as a sheet: picking a status goes to the Mac and back.
        status.tap()
        let option = app.buttons.matching(NSPredicate(format: "label == %@", "in-progress")).firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: timeout), "no status menu")
        shot("tracker-menu")
        option.tap()
        XCTAssertTrue(
            app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Status: in-progress")).firstMatch
                .waitForExistence(timeout: timeout), "the status didn't change")
        // Run checks needs something the Mac never allowed: a banner, no prompt.
        app.buttons.matching(NSPredicate(format: "label == %@", "Run checks")).firstMatch.tap()
        let banner = app.buttons["refused.dismiss"]
        XCTAssertTrue(banner.waitForExistence(timeout: timeout), "no refused banner")
        shot("refused")
        banner.tap()
        XCTAssertTrue(waitUntil { !banner.exists }, "the banner didn't go")
        // Its ⋮ commands.
        app.buttons["panel.commands"].tap()
        let command = app.buttons.matching(identifier: "panel.command")
            .matching(NSPredicate(format: "label CONTAINS %@", "Show done")).firstMatch
        XCTAssertTrue(command.waitForExistence(timeout: 5), "no commands sheet")
        shot("commands")
        command.tap()
        XCTAssertTrue(waitUntil { !command.exists }, "the commands sheet didn't close")

        // A conversation's own panels, beside it: a swipe left.
        tab("Threads").tap()
        let thread = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", "Fix the reconnect backoff")).firstMatch
        XCTAssertTrue(thread.waitForExistence(timeout: timeout), "no thread in the hub")
        thread.tap()
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: 5), "no thread screen")
        let window = app.windows.firstMatch
        window.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.5))
            .press(forDuration: 0.05, thenDragTo: window.coordinate(withNormalizedOffset: CGVector(dx: 0.2, dy: 0.5)))
        XCTAssertTrue(app.buttons["panels.close"].waitForExistence(timeout: 5), "no panels pane")
        XCTAssertTrue(text(containing: "What happened in thread").waitForExistence(timeout: timeout),
            "the Activity panel didn't draw")
        shot("thread-panels")
        app.buttons["panels.close"].tap()
        XCTAssertTrue(waitUntil { !self.app.buttons["panels.close"].exists }, "the pane didn't close")
        // The top bar's button shows them too.
        app.buttons["thread.panels"].tap()
        XCTAssertTrue(app.buttons["panels.close"].waitForExistence(timeout: 5), "the panels button showed nothing")
        app.buttons["panels.close"].tap()
        XCTAssertTrue(waitUntil { !self.app.buttons["panels.close"].exists }, "the pane didn't close")
        app.buttons["thread.back"].tap()

        // An app-wide panel from the drawer, full screen; its chart opens
        // full screen too.
        app.buttons["hub.drawer"].tap()
        let usage = app.buttons.matching(identifier: "drawer.panel")
            .matching(NSPredicate(format: "label CONTAINS %@", "Token usage")).firstMatch
        XCTAssertTrue(usage.waitForExistence(timeout: timeout), "no Token usage in the drawer")
        shot("drawer-panels")
        usage.tap()
        XCTAssertTrue(app.staticTexts["appPanel.title"].waitForExistence(timeout: 5), "no app panel screen")
        XCTAssertEqual(app.staticTexts["appPanel.title"].label, "Token usage")
        let chart = app.images.matching(NSPredicate(format: "identifier BEGINSWITH %@", "vector:")).firstMatch
        XCTAssertTrue(chart.waitForExistence(timeout: timeout), "the usage chart didn't draw")
        shot("app-panel")
        chart.tap()
        XCTAssertTrue(app.buttons["viewer.close"].waitForExistence(timeout: 5), "the chart didn't open full screen")
        shot("vector-viewer")
        app.buttons["viewer.close"].tap()
        XCTAssertTrue(waitUntil { !self.app.buttons["viewer.close"].exists }, "the viewer didn't close")

        // Panels in panels: the kitchen sink's slots mount cards of their own.
        app.terminate()
        app.launchArguments = ["-hal-debug-panel", "panel:fake/kitchen-sink"]
        app.launch()
        let card = text(containing: "panel:fake/card, mounted")
        XCTAssertTrue(card.waitForExistence(timeout: timeout), "the kitchen sink's slot didn't draw its card")
        shot("nested-slot")
        app.buttons["debugPanel.close"].tap()
    }

    // Steps

    private func pair(_ link: String) {
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        field.tap()
        field.typeText(link)
        app.buttons["pair.submit"].tap()
        let match = app.buttons["pair.match"]
        XCTAssertTrue(match.waitForExistence(timeout: timeout), "no pairing code shown")
        match.tap()
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: timeout), "no drawer after pairing")
    }

    private func tab(_ title: String) -> XCUIElement {
        app.buttons.matching(identifier: "hub.tab").matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
    }

    private func text(containing text: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    private func waitUntil(_ condition: @escaping () -> Bool) -> Bool {
        let met = expectation(for: NSPredicate { _, _ in condition() }, evaluatedWith: nil)
        return XCTWaiter.wait(for: [met], timeout: 5) == .completed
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
