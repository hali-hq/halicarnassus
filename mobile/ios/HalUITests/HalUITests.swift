import XCTest

/// The app against two fake hosts (`smoke-test.sh` runs it). The test
/// runner's environment carries, from `TEST_RUNNER_*`: `HAL_PAIR_LINK` and
/// `HAL_PAIR_LINK_2`, the two fake hosts' pairing texts (the second one's
/// Mac is named "Studio Mac" and has 14 extra projects, "extra project 01"
/// to "14"); `HAL_SHOT_DIR`, when set and not empty, a
/// folder to save screenshots of each step in, named with `HAL_SHOT_TAG`.
final class HalUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    /// Pairing (a bad code refused, the codes compared), the drawer, a
    /// second Mac and switching between them, a project's hub with its
    /// subthreads folded (and the fold kept across a restart), a thread
    /// slid over the hub and dragged away, and unpairing each Mac.
    func testSeveralMacs() throws {
        let first = try XCTUnwrap(env["HAL_PAIR_LINK"], "HAL_PAIR_LINK isn't set")
        let second = try XCTUnwrap(env["HAL_PAIR_LINK_2"], "HAL_PAIR_LINK_2 isn't set")
        app.launchArguments = ["-hal-reset"]
        app.launch()

        // Something that isn't a pairing code is refused.
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        let pairButton = app.buttons["pair.submit"]
        XCTAssertFalse(pairButton.isEnabled, "Pair is enabled with nothing pasted")
        field.tap()
        field.typeText("HAL-PAIR-3 nonsense")
        XCTAssertTrue(app.staticTexts["pair.error"].waitForExistence(timeout: 5), "no error for a bad code")
        XCTAssertFalse(pairButton.isEnabled, "Pair is enabled for a bad code")
        field.clearText()
        shot("pair")
        // Verify the Paste button actually fills `pair.link` from the pasteboard
        // and enables Pair without a system "Allow Paste" prompt.
        UIPasteboard.general.string = first
        let paste = app.buttons["pair.paste"]
        XCTAssertTrue(paste.waitForExistence(timeout: 5), "no Paste button")
        paste.tap()
        XCTAssertTrue(waitUntil { (field.value as? String) == first }, "Paste didn't fill pair.link")
        XCTAssertTrue(pairButton.isEnabled, "Pair isn't enabled after pasting")
        pairButton.tap()
        let code = app.staticTexts["pair.code"]
        XCTAssertTrue(code.waitForExistence(timeout: timeout), "no pairing code shown")
        XCTAssertNotNil(
            code.label.range(of: #"^\d( \d)*(, \d( \d)*)*$"#, options: .regularExpression),
            "the code reads \(code.label)")
        shot("codes")
        app.buttons["pair.match"].tap()
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: timeout), "no drawer after pairing")

        // Paired: the drawer, with the Mac's projects.
        let status = app.buttons["drawer.switcher"]
        expect(status, contains: "Connected")
        let halProject = project("halicarnassus")
        XCTAssertTrue(halProject.waitForExistence(timeout: timeout), "the fake host's project isn't listed")
        XCTAssertTrue(app.buttons["drawer.waiting"].firstMatch.exists, "no threads waiting on the user")
        shot("drawer-one-mac")

        // A second Mac, from the drawer's switcher.
        app.buttons["drawer.switcher"].tap()
        tapSettled(app.buttons["drawer.addMac"], "Add Mac")
        XCTAssertTrue(app.textFields["pair.link"].waitForExistence(timeout: timeout), "Add Mac didn't open")
        pair(second, codesShot: nil)
        expect(status, contains: "2 computers")
        XCTAssertTrue(waitUntil { status.label.contains("Studio Mac") }, "the new Mac isn't chosen")
        // Its long project list scrolls, and the drawer stays open.
        let last = project("extra project 14")
        XCTAssertTrue(last.waitForExistence(timeout: timeout), "the second Mac's projects aren't listed")
        XCTAssertFalse(last.isHittable, "the drawer is too short to test scrolling")
        for _ in 0..<4 where !last.isHittable { project("website").swipeUp() }
        XCTAssertTrue(last.isHittable, "the drawer didn't scroll")
        XCTAssertTrue(app.buttons["drawer.switcher"].isHittable, "scrolling closed the drawer")
        app.buttons["drawer.switcher"].tap()
        XCTAssertEqual(app.buttons.matching(identifier: "drawer.mac").count, 2)
        shot("drawer-two-macs")
        tapSettled(mac("Fake Mac"), "Fake Mac in the switcher")
        XCTAssertTrue(waitUntil { status.label.contains("Fake Mac") }, "didn't switch Macs")
        expect(status, contains: "Connected")

        // The project's hub: the subthread is folded under its parent.
        halProject.tap()
        let title = app.staticTexts["hub.title"]
        XCTAssertTrue(title.waitForExistence(timeout: timeout), "no hub")
        XCTAssertEqual(title.label, "halicarnassus")
        XCTAssertTrue(thread("Add a dark theme").waitForExistence(timeout: timeout), "no threads in the hub")
        XCTAssertFalse(thread("Test the dark theme").exists, "the subthread isn't folded")
        shot("hub-folded")
        app.buttons["hub.fold"].firstMatch.tap()
        XCTAssertTrue(thread("Test the dark theme").waitForExistence(timeout: 5), "unfolding showed nothing")
        shot("hub-unfolded")

        // The floating New thread pill collapses to a `+` circle when scrolled down, and expands back at the top.
        let newThread = app.buttons["hub.newThread"]
        XCTAssertEqual(newThread.value as? String, "expanded", "New thread isn't expanded at the top")
        let expandedWidth = newThread.frame.width
        let threadList = app.scrollViews["hub.threads"]
        XCTAssertTrue(threadList.waitForExistence(timeout: 5), "no thread list")
        threadList.swipeUp()
        XCTAssertTrue(
            waitUntil { (newThread.value as? String) == "collapsed" },
            "New thread didn't collapse when scrolled down")
        XCTAssertLessThan(newThread.frame.width, expandedWidth - 30, "collapsed New thread didn't shrink")
        shot("hub-scrolled")
        threadList.swipeDown()
        XCTAssertTrue(
            waitUntil { (newThread.value as? String) == "expanded" },
            "New thread didn't expand back at the top")

        // A thread slides over the hub; dragged right, it goes back.
        thread("Fix the reconnect backoff").tap()
        let back = app.buttons["thread.back"]
        XCTAssertTrue(back.waitForExistence(timeout: 5), "no thread screen")
        XCTAssertTrue(app.staticTexts["Fix the reconnect backoff"].waitForExistence(timeout: 5))
        shot("thread")
        app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.5))
            .press(forDuration: 0.05, thenDragTo: app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)))
        XCTAssertTrue(waitUntil { !back.exists && title.isHittable }, "dragging didn't show the hub")
        // Its row brings it back; its back button slides it away again.
        thread("Fix the reconnect backoff").tap()
        XCTAssertTrue(back.waitForExistence(timeout: 5), "the thread didn't come back")
        back.tap()
        XCTAssertTrue(waitUntil { !back.exists && title.isHittable }, "Back didn't show the hub")

        // A swipe right on the hub pulls the drawer out under the finger: let
        // go early, it slides back; pulled past halfway, it opens. Started on
        // a thread's row, it doesn't open the thread.
        let window = app.windows.firstMatch
        let switcher = app.buttons["drawer.switcher"]
        func pull(to x: CGFloat) {
            window.coordinate(withNormalizedOffset: CGVector(dx: 0.1, dy: 0.6)).press(
                forDuration: 0.05,
                thenDragTo: window.coordinate(withNormalizedOffset: CGVector(dx: x, dy: 0.6)),
                withVelocity: .slow, thenHoldForDuration: 0.3)
        }
        XCTAssertFalse(switcher.isHittable, "the shut drawer can be reached")
        pull(to: 0.25)
        XCTAssertTrue(waitUntil { !switcher.isHittable }, "a short pull opened the drawer")
        XCTAssertTrue(waitUntil { title.isHittable }, "a short pull left the hub covered")
        XCTAssertFalse(back.exists, "the pull opened the thread it started on")
        pull(to: 0.9)
        XCTAssertTrue(switcher.waitForExistence(timeout: 5) && waitUntil { switcher.isHittable }, "pulling didn't open the drawer")
        window.coordinate(withNormalizedOffset: CGVector(dx: 0.97, dy: 0.5)).tap()
        XCTAssertTrue(waitUntil { title.isHittable && !switcher.isHittable }, "the scrim didn't close the drawer")

        // Started again: the same hub, its fold kept, both Macs connected.
        app.terminate()
        app.launchArguments = []
        app.launch()
        XCTAssertTrue(title.waitForExistence(timeout: timeout), "not back on the hub after a restart")
        XCTAssertEqual(title.label, "halicarnassus")
        XCTAssertTrue(thread("Test the dark theme").waitForExistence(timeout: timeout), "the fold wasn't kept")
        app.buttons["hub.drawer"].tap()
        expect(status, contains: "Connected")
        expect(status, contains: "2 computers")

        // Unpairing one Mac leaves the other; unpairing that too goes back to pairing.
        unpair("Studio Mac")
        expect(status, contains: "Connected")
        XCTAssertFalse((status.value as? String ?? "").contains("2 computers"))
        XCTAssertTrue(waitUntil { status.label.contains("Fake Mac") }, "Fake Mac isn't chosen")
        unpair("Fake Mac")
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no pairing screen after unpairing")
    }

    /// A store that can't be read (a locked device) offers trying again, or
    /// forgetting and pairing again.
    func testUnreadableStore() {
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

    // Steps

    /// Paste `link` and pair, comparing the codes.
    private func pair(_ link: String, codesShot: String?) {
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        field.tap()
        field.typeText(link)
        let pairButton = app.buttons["pair.submit"]
        XCTAssertTrue(pairButton.isEnabled, "Pair isn't enabled for the fake host's code")
        pairButton.tap()
        let code = app.staticTexts["pair.code"]
        XCTAssertTrue(code.waitForExistence(timeout: timeout), "no pairing code shown")
        XCTAssertNotNil(
            code.label.range(of: #"^\d( \d)*(, \d( \d)*)*$"#, options: .regularExpression),
            "the code reads \(code.label)")
        if let codesShot { shot(codesShot) }
        app.buttons["pair.match"].tap()
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: timeout), "no drawer after pairing")
    }

    private func unpair(_ name: String) {
        app.buttons["drawer.settings"].tap()
        let unpair = app.buttons.matching(identifier: "settings.unpair")
            .matching(NSPredicate(format: "label ENDSWITH %@", name)).firstMatch
        XCTAssertTrue(unpair.waitForExistence(timeout: timeout), "\(name) isn't in Settings")
        unpair.tap()
        let confirm = app.buttons["settings.confirmUnpair"].firstMatch
        XCTAssertTrue(confirm.waitForExistence(timeout: 5), "no confirmation")
        confirm.tap()
        // Unpairing the last Mac goes back to pairing, and Settings goes
        // with it: only close Settings when it stays.
        if app.textFields["pair.link"].waitForExistence(timeout: 2) { return }
        let done = app.buttons["settings.done"]
        if done.exists { done.tap() }
    }

    /// Tap `element` once it's at rest. The switcher's rows slide in, and a
    /// tap mid-slide lands on whatever is under the row's final place then
    /// (often the chosen Mac's row, which only closes the switcher: #370).
    private func tapSettled(_ element: XCUIElement, _ what: String) {
        XCTAssertTrue(element.waitForExistence(timeout: timeout), "no \(what)")
        // The same frame on two reads a poll apart (about a second): the slide is over.
        var last = CGRect.null
        let settled = waitUntil {
            let frame = element.frame
            defer { last = frame }
            return frame == last && element.isHittable
        }
        XCTAssertTrue(settled, "\(what) never came to rest")
        element.tap()
    }

    private func project(_ name: String) -> XCUIElement {
        app.buttons.matching(identifier: "drawer.project")
            .matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch
    }

    private func mac(_ name: String) -> XCUIElement {
        app.buttons.matching(identifier: "drawer.mac")
            .matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch
    }

    private func thread(_ title: String) -> XCUIElement {
        app.buttons.matching(identifier: "hub.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
    }

    private func expect(_ element: XCUIElement, contains text: String) {
        let matches = NSPredicate(format: "label CONTAINS %@ OR value CONTAINS %@", text, text)
        let found = expectation(for: matches, evaluatedWith: element)
        if XCTWaiter.wait(for: [found], timeout: timeout) != .completed {
            XCTFail("expected \"\(text)\", the screen says \"\(element.label)\" \"\(element.value ?? "")\"")
        }
    }

    /// Whether `condition` comes true within a few seconds.
    private func waitUntil(_ condition: @escaping () -> Bool) -> Bool {
        let met = expectation(for: NSPredicate { _, _ in condition() }, evaluatedWith: nil)
        return XCTWaiter.wait(for: [met], timeout: 5) == .completed
    }

    /// Save a screenshot as `<HAL_SHOT_DIR>/<name>-<HAL_SHOT_TAG>.png`, when asked to.
    private func shot(_ name: String) {
        guard let dir = env["HAL_SHOT_DIR"], !dir.isEmpty else { return }
        // Let animations settle.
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

private extension XCUIElement {
    func clearText() {
        guard let text = value as? String, !text.isEmpty else { return }
        tap()
        typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: text.count))
    }
}
