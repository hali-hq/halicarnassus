import XCTest

/// Screenshots of the screens a design pass looks at, in one theme and text
/// size: not a test, skipped unless `HAL_DESIGN_SHOTS` names a folder. It
/// pairs with the fake host `HAL_PAIR_LINK_5` gives. `HAL_DESIGN_ARGS` holds
/// launch arguments (`-appearance.theme glass -appearance.fontScale xl`) and
/// `HAL_DESIGN_TAG` names the set (`<screen>-<tag>.png`). The Simulator's
/// own text size (`simctl ui <device> content_size …`) counts too.
final class DesignShotsUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = true
        app = XCUIApplication()
    }

    func testShots() throws {
        let dir = env["HAL_DESIGN_SHOTS"] ?? ""
        try XCTSkipIf(dir.isEmpty, "HAL_DESIGN_SHOTS isn't set: no design shots")
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_5"], "HAL_PAIR_LINK_5 isn't set")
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
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 40))
        app.buttons["pair.appearance"].tap()
        XCTAssertTrue(app.buttons["appearance.done"].waitForExistence(timeout: 5))
        shot("appearance-sheet")
        app.swipeUp()
        shot("appearance-sheet-icons")
        app.buttons["appearance.done"].tap()
        field.tap()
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
        let row = app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", "Fix the reconnect backoff")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: timeout))
        for _ in 0..<6 where !row.isHittable { app.swipeUp() }
        row.tap()
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: timeout))
        Thread.sleep(forTimeInterval: 1)
        shot("thread")
        let composer = app.textViews["composer.text"].exists ? app.textViews["composer.text"] : app.textFields["composer.text"]
        composer.tap()
        shot("thread-keyboard")
        app.buttons["composer.model"].tap()
        if app.buttons["model.option"].firstMatch.waitForExistence(timeout: 5) { shot("model-sheet") }
        app.swipeDown(velocity: .fast)
        Thread.sleep(forTimeInterval: 1)
        app.buttons["thread.back"].tap()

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
