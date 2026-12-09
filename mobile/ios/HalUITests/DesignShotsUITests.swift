import XCTest

/// Screenshots of the screens a design pass looks at, in one theme and text
/// size: not a test, skipped unless `HAL_DESIGN_SHOTS` names a folder. It
/// pairs with the fake host `HAL_PAIR_LINK_6` gives (`smoke-test.sh --shots`
/// runs it in light and dark), else `HAL_PAIR_LINK_5`'s. `HAL_DESIGN_ARGS` holds
/// launch arguments (`-appearance.theme glass -appearance.fontScale xl`) and
/// `HAL_DESIGN_TAG` names the set (`<screen>-<tag>.png`). The Simulator's
/// own text size (`simctl ui <device> content_size …`) counts too.
final class DesignShotsUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = true
        app = XCUIApplication.underTest()
    }

    func testShots() throws {
        let dir = env["HAL_DESIGN_SHOTS"] ?? ""
        try XCTSkipIf(dir.isEmpty, "HAL_DESIGN_SHOTS isn't set: no design shots")
        // The smoke test's own fake host for it, else Settings' (run on its own).
        let link = try XCTUnwrap(
            [env["HAL_PAIR_LINK_6"], env["HAL_PAIR_LINK_5"]].compactMap { $0 }.first { !$0.isEmpty },
            "neither HAL_PAIR_LINK_6 nor HAL_PAIR_LINK_5 is set")
        let extra = (env["HAL_DESIGN_ARGS"] ?? "").split(separator: " ").map(String.init)

        // The store that can't be read.
        app.launchArguments = ["-hal-reset", "-hal-unreadable"] + extra
        app.launch()
        XCTAssertTrue(app.staticTexts["store.unreadable"].waitForExistence(timeout: timeout))
        shot("unreadable")
        app.terminate()

        // Pairing: the form, a bad code, Appearance, the codes.
        app.launchArguments = ["-hal-reset"] + extra
        app.launch()
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout))
        shot("pair")
        field.tap()
        field.typeText("HAL-PAIR-3 nonsense")
        shot("pair-error")
        clearField(field)
        app.buttons["pair.appearance"].tap()
        XCTAssertTrue(app.buttons["appearance.done"].waitForExistence(timeout: 5))
        shot("appearance-sheet")
        app.swipeUp()
        shot("appearance-sheet-icons")
        app.buttons["appearance.done"].tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        // Dismissing the sheet may restore focus (and the keyboard) to `field`;
        // tapping `field` again while it sits right above the keyboard on SE at
        // AXXXL can hit a key on the keyboard's top row.
        if app.keyboards.count == 0 { field.tap() }
        clearField(field)
        field.typeText(link)
        shot("pair-ready")
        // Return pairs: at large sizes the button can sit under the keyboard.
        field.typeText("\n")
        XCTAssertTrue(app.buttons["pair.match"].waitForExistence(timeout: timeout))
        shot("codes")
        app.buttons["pair.match"].tap()

        // The drawer, a hub, a thread and its sheets.
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: timeout))
        shot("drawer")
        let project = app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", "halicarnassus")).firstMatch
        XCTAssertTrue(project.waitForExistence(timeout: timeout))
        project.tap()
        XCTAssertTrue(app.staticTexts["hub.title"].waitForExistence(timeout: timeout))
        shot("hub")
        // A project panel, drawn by a Mac plugin in the theme's tokens.
        let filesTab = hubTab("Files")
        if filesTab.waitForExistence(timeout: timeout) {
            filesTab.tap()
            if app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Files")).firstMatch
                .waitForExistence(timeout: timeout) { shot("hub-panel") }
            hubTab("Threads").tap()
        }
        let row = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", "Fix the reconnect backoff")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout))
        for _ in 0..<6 where !row.isHittable { app.swipeUp() }
        row.tap()
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: timeout))
        Thread.sleep(forTimeInterval: 1)
        shot("thread")
        let composer = app.textFields["composer.text"]
        composer.tap()
        shot("thread-keyboard")
        app.buttons["composer.model"].tap()
        if app.buttons["model.option"].firstMatch.waitForExistence(timeout: 5) {
            shot("model-sheet")
            // Pulled up: every section, the Local account's own model too.
            let window = app.windows.firstMatch
            window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.49))
                .press(forDuration: 0.05, thenDragTo: window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.02)))
            Thread.sleep(forTimeInterval: 1)
            shot("model-sheet-full")
            // Another provider's model: the handover question, then back to the list.
            if openHandover(shots: true) {
                shot("model-handover")
                app.buttons["handover.cancel"].tap()
            }
        }
        closeModelSheet()
        // A busy thread (t-backoff's reply holds before its end): the Mac's refusal in the question.
        if composer.exists {
            composer.tap()
            composer.typeText("Keep going")
            app.buttons["composer.send"].tap()
            if app.buttons["composer.stop"].waitForExistence(timeout: timeout) {
                app.buttons["composer.model"].tap()
                if app.buttons["model.option"].firstMatch.waitForExistence(timeout: 5), openHandover(shots: false) {
                    app.buttons["handover.confirm"].tap()
                    if app.staticTexts["handover.error"].waitForExistence(timeout: 10) { shot("model-handover-error") }
                    app.buttons["handover.cancel"].tap()
                }
                closeModelSheet()
                app.buttons["composer.stop"].tap()
            }
        }
        app.buttons["thread.back"].tap()

        // A question waiting under a reply: the reply's top shows above the card,
        // and the folded calls before it say they hold a thought (#593).
        let asking = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", "Pick an auth method")).firstMatch
        // The hub's rows are there under the thread too: wait until it has gone.
        if app.buttons["thread.back"].waitForNonExistence(timeout: timeout), asking.waitForExistence(timeout: timeout) {
            for _ in 0..<6 where !asking.isHittable { app.swipeDown() }
            asking.tap()
            XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: timeout))
            Thread.sleep(forTimeInterval: 1.5)
            shot("thread-question")
            // Above the reply: the folded calls and their thought.
            app.swipeDown()
            shot("thread-question-above")
            app.buttons["thread.back"].tap()
        }

        // Settings, top and scrolled; Add Mac.
        app.buttons["hub.drawer"].tap()
        app.buttons["drawer.settings"].tap()
        XCTAssertTrue(app.buttons["settings.done"].waitForExistence(timeout: 5))
        shot("settings")
        app.scrollViews["settings.list"].swipeUp()
        shot("settings-scrolled")
        app.scrollViews["settings.list"].swipeUp()
        shot("settings-appearance")
        app.buttons["settings.done"].tap()
        let addMac = app.buttons["drawer.addMac"]
        if !addMac.waitForExistence(timeout: 3) { app.buttons["drawer.switcher"].tap() }
        if !addMac.exists { app.buttons["drawer.switcher"].tap() }
        if addMac.waitForExistence(timeout: 3) {
            addMac.tap()
            if app.buttons["addMac.cancel"].waitForExistence(timeout: 5) { shot("add-mac") }
        }
    }

    private func clearField(_ field: XCUIElement) {
        for _ in 0..<4 {
            let current = field.value as? String ?? ""
            if current.isEmpty || current == field.placeholderValue { return }
            if app.keyboards.count == 0 { field.tap() }
            field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: current.count + 4))
        }
    }

    private func hubTab(_ title: String) -> XCUIElement {
        app.buttons.matching(identifier: "hub.tab").matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
    }

    /// Tap GPT-5.5 in the open model sheet (pulling the sheet up and
    /// scrolling to it when it's out of sight) and wait for the question.
    private func openHandover(shots: Bool) -> Bool {
        let gpt = app.buttons.matching(identifier: "model.option")
            .matching(NSPredicate(format: "label CONTAINS %@", "GPT-5.5")).firstMatch
        let window = app.windows.firstMatch
        let options = app.buttons.matching(identifier: "model.option")
        if !options.allElementsBoundByIndex.contains(where: { $0.isHittable }) {
            // At a large text size the effort levels fill the half-height sheet: pull it up.
            window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.49))
                .press(forDuration: 0.05, thenDragTo: window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.02)))
            Thread.sleep(forTimeInterval: 1)
            if shots { shot("model-sheet-full") }
        }
        for _ in 0..<12 where !gpt.isHittable {
            // Scroll the list by its middle (a row may be half out of it).
            let list = app.buttons.matching(identifier: "model.option").allElementsBoundByIndex
                .first { $0.isHittable }?.frame ?? .zero
            guard !list.isEmpty else { break }
            let from = CGVector(dx: 0.5, dy: list.midY / window.frame.height)
            let to = CGVector(dx: 0.5, dy: max(list.midY - 60, 1) / window.frame.height)
            window.coordinate(withNormalizedOffset: from)
                .press(forDuration: 0.05, thenDragTo: window.coordinate(withNormalizedOffset: to))
        }
        guard gpt.exists else { return false }
        gpt.tap()
        return app.buttons["handover.confirm"].waitForExistence(timeout: 5)
    }

    /// Pulled up to full height, one swipe only brings the sheet back to half.
    private func closeModelSheet() {
        for _ in 0..<3 where app.otherElements["sheet.model"].exists || app.buttons["model.option"].exists {
            app.swipeDown(velocity: .fast)
            Thread.sleep(forTimeInterval: 1)
        }
    }

    private func shot(_ name: String) {
        let dir = env["HAL_DESIGN_SHOTS"] ?? ""
        Thread.sleep(forTimeInterval: 0.8)
        let tag = env["HAL_DESIGN_TAG"].map { "-\($0)" } ?? ""
        let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name)\(tag).png")
        do {
            try XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
        } catch {
            XCTFail("couldn't save \(url.path): \(error)")
        }
    }
}
