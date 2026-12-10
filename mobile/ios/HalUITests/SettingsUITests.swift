import XCTest

/// Settings, Appearance, the app icon and notifications against a fake host
/// of its own (`smoke-test.sh` runs it, with `HAL_PAIR_LINK_5`, its pairing
/// text, and the screenshot settings as `HalUITests`; its replies stream at
/// `--chunk-ms 300`, t-dark's held before their end, `--hold-thread t-dark`):
/// the theme and text size from the pairing screen, kept across a restart;
/// Settings with the Mac, notifications and Appearance;
/// themes on the hub and a thread; an alternate icon (iOS's alert answered);
/// notifications allowed, one posted for a thread that finishes while the
/// app is in the background, and tapping it opening that thread.
final class SettingsUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!
    private let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testSettingsAppearanceIconAndNotifications() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_5"], "HAL_PAIR_LINK_5 isn't set")
        app.launchArguments = ["-hal-reset"]
        app.launch()

        // The pairing screen: no camera on the Simulator, so no Scan button.
        let field = app.textFields["pair.link"]
        XCTAssertTrue(field.waitForExistence(timeout: timeout), "no paste field")
        XCTAssertFalse(app.buttons["pair.scan"].exists, "a Scan button without a camera")
        shot("pair-screen")

        // Appearance from the pairing screen: a theme and a text size.
        app.buttons["pair.appearance"].tap()
        let xl = app.buttons["appearance.font.xl"]
        XCTAssertTrue(xl.waitForExistence(timeout: 5), "no Appearance sheet")
        XCTAssertTrue(app.buttons["appearance.font.medium"].isSelected, "Medium isn't the default size")
        // The sheet is drawn a step under the phone's size (Large here), once.
        let preview = app.descendants(matching: .any)["appearance.preview"]
        XCTAssertEqual(preview.value as? String, "medium", "the sheet isn't at Medium")
        XCTAssertTrue(app.buttons["appearance.theme.system"].isSelected, "System isn't the default theme")
        shot("appearance-sheet")
        let light = app.buttons["appearance.theme.light"]
        light.tap()
        xl.tap()
        XCTAssertTrue(waitUntil { light.isSelected && xl.isSelected }, "the choices didn't take")
        XCTAssertTrue(app.staticTexts["appearance.font.current"].label.hasPrefix("Extra large"))
        // The preset reaches the sheet, a step over the phone's, not compounded.
        XCTAssertTrue(
            waitUntil { (preview.value as? String) == "xLarge" },
            "the sheet is at \(preview.value ?? "?"), not xLarge")
        app.buttons["appearance.theme.dark"].tap()
        shot("appearance-sheet-dark-xl")
        app.buttons["appearance.done"].tap()

        // Kept across a restart.
        app.terminate()
        app.launchArguments = []
        app.launch()
        app.buttons["pair.appearance"].tap()
        XCTAssertTrue(xl.waitForExistence(timeout: 5), "no Appearance sheet after a restart")
        XCTAssertTrue(xl.isSelected, "the text size wasn't kept")
        XCTAssertTrue(app.buttons["appearance.theme.dark"].isSelected, "the theme wasn't kept")
        // Back to the defaults for the rest.
        app.buttons["appearance.theme.system"].tap()
        app.buttons["appearance.font.medium"].tap()
        app.buttons["appearance.done"].tap()

        pair(link)
        openProject("halicarnassus")

        // Settings: the Mac, notifications (off, and what they cover), Appearance.
        openSettings()
        XCTAssertTrue(app.buttons["settings.unpair"].waitForExistence(timeout: 5), "no Mac in Settings")
        XCTAssertTrue(app.staticTexts["settings.notifications.coverage"].exists, "no word on what's covered")
        let notifications = app.switches["settings.notifications"]
        XCTAssertTrue(notifications.exists, "no notifications switch")
        XCTAssertEqual(notifications.value as? String, "0", "notifications are on before being asked for")
        shot("settings")
        app.swipeUp()
        shot("settings-appearance")

        // Themes on the hub and a thread.
        for theme in ["glass", "oled"] {
            pickTheme(theme)
            closeSettings()
            shot("hub-\(theme)")
            openThread("Fix the reconnect backoff")
            shot("thread-\(theme)")
            app.buttons["thread.back"].tap()
            openSettings()
        }
        pickTheme("system")

        // An alternate icon: iOS says so in an alert of its own.
        let night = app.buttons["appearance.icon.night"]
        scrollTo(night)
        night.tap()
        answerAlert(buttons: ["OK"])
        XCTAssertTrue(waitUntil { night.isSelected }, "the Night icon isn't chosen")
        shot("icon-picker")
        let original = app.buttons["appearance.icon.original"]
        original.tap()
        answerAlert(buttons: ["OK"])
        XCTAssertTrue(waitUntil { original.isSelected }, "the Original icon isn't chosen again")

        // Notifications: iOS asks when they're turned on, not before.
        // Back up only as far as the switch: a swipe down at the top would
        // close the Settings sheet itself.
        XCTAssertTrue(notifications.waitForExistence(timeout: 5))
        let list = app.scrollViews["settings.list"]
        for _ in 0..<6 where !notifications.isHittable { list.swipeDown(velocity: .slow) }
        XCTAssertTrue(notifications.isHittable, "can't reach the notifications switch")
        // The switch itself, at the row's end (the row's label doesn't toggle it).
        notifications.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)).tap()
        answerAlert(buttons: ["Allow"])
        let finished = app.switches["settings.notifications.finished"]
        XCTAssertTrue(finished.waitForExistence(timeout: timeout), "no kinds once notifications are on")
        XCTAssertEqual(notifications.value as? String, "1", "notifications didn't turn on")
        shot("settings-notifications")
        closeSettings()

        // A thread finishing while the app is in the background: a
        // notification, and tapping it opens that thread.
        openThread("Add a dark theme")
        send("Make the dark theme warmer")
        XCUIDevice.shared.press(.home)
        try finishInBackground("t-dark", link: link)
        let done = "Done, and all tests pass"
        let banner = springboard.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", done)).firstMatch
        XCTAssertTrue(banner.waitForExistence(timeout: timeout), "no notification for the finished thread")
        shot("notification-banner")
        notificationCell(containing: done).tap()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: timeout), "tapping didn't open the app")
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: timeout), "tapping didn't open the thread")
        XCTAssertTrue(app.staticTexts["Make the dark theme warmer"].waitForExistence(timeout: timeout))
        shot("notification-opened")

        // Another turn: Notification Center keeps it, as the lock screen shows it.
        send("And the light one cooler")
        XCUIDevice.shared.press(.home)
        try finishInBackground("t-dark", link: link)
        XCTAssertTrue(banner.waitForExistence(timeout: timeout), "no notification for the second turn")
        XCTAssertTrue(waitUntil(timeout: 15) { !banner.exists }, "the banner didn't go")
        let start = springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.005))
        start.press(forDuration: 0.1, thenDragTo: springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.7)))
        XCTAssertTrue(banner.waitForExistence(timeout: 10), "the notification isn't in Notification Center")
        shot("notification-center")
        XCUIDevice.shared.press(.home)
        app.activate()
    }

    // Steps

    /// Let `thread`'s held reply end (`--hold-thread`) once the app is in
    /// the background. A turn that ends while its thread is on screen gets no
    /// notification, and on a busy Mac a reply that isn't held can end before
    /// slow XCTest queries and the app's move to the background are done.
    private func finishInBackground(_ thread: String, link: String) throws {
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: timeout), "the app didn't go to the background")
        // XCTest can see it there a moment before the app itself hears so.
        Thread.sleep(forTimeInterval: 1)
        try releaseHeldReply(thread, link: link)
    }

    /// The smallest element on SpringBoard whose label has `text`: the
    /// notification, not the list holding it.
    private func notificationCell(containing text: String) -> XCUIElement {
        let matches = springboard.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", text))
        var best = matches.firstMatch
        var bestArea = CGFloat.infinity
        for index in 0..<matches.count {
            let element = matches.element(boundBy: index)
            let frame = element.frame
            let area = frame.width * frame.height
            if area > 0, area < bestArea, element.isHittable {
                best = element
                bestArea = area
            }
        }
        return best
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
        XCTAssertTrue(app.buttons["drawer.switcher"].waitForExistence(timeout: timeout), "no drawer after pairing")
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
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: 5), "no thread screen")
        XCTAssertTrue(app.scrollViews["thread.transcript"].waitForExistence(timeout: timeout), "no transcript")
    }

    private func send(_ text: String) {
        let field = app.textFields["composer.text"]
        XCTAssertTrue(field.waitForExistence(timeout: 5), "no composer")
        field.tap()
        field.typeText(text)
        app.buttons["composer.send"].tap()
        XCTAssertTrue(app.staticTexts[text].waitForExistence(timeout: timeout), "the message isn't in the transcript")
    }

    /// Settings from the hub's drawer.
    private func openSettings() {
        let drawer = app.buttons["hub.drawer"]
        XCTAssertTrue(drawer.waitForExistence(timeout: timeout), "no drawer button")
        drawer.tap()
        let settings = app.buttons["drawer.settings"]
        XCTAssertTrue(settings.waitForExistence(timeout: 5), "no Settings in the drawer")
        settings.tap()
        XCTAssertTrue(app.buttons["settings.done"].waitForExistence(timeout: 5), "Settings didn't open")
    }

    /// Settings closed, and the drawer it was opened from: the hub.
    private func closeSettings() {
        app.buttons["settings.done"].tap()
        XCTAssertTrue(waitUntil { !self.app.buttons["settings.done"].exists }, "Settings didn't close")
        let switcher = app.buttons["drawer.switcher"]
        if switcher.isHittable {
            app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)).tap()
        }
        XCTAssertTrue(waitUntil { self.app.staticTexts["hub.title"].isHittable }, "not back on the hub")
    }

    private func pickTheme(_ id: String) {
        let card = app.buttons["appearance.theme.\(id)"]
        scrollTo(card)
        card.tap()
        XCTAssertTrue(waitUntil { card.isSelected }, "the \(id) theme isn't chosen")
    }

    private func scrollTo(_ element: XCUIElement) {
        XCTAssertTrue(element.waitForExistence(timeout: 5), "\(element) isn't there")
        for _ in 0..<6 where !element.isHittable { app.swipeUp() }
        XCTAssertTrue(element.isHittable, "\(element) can't be reached")
    }

    /// Answer a system alert (the app's or SpringBoard's) with the first of
    /// `buttons` it has.
    private func answerAlert(buttons: [String]) {
        let found = expectation(
            for: NSPredicate { _, _ in self.app.alerts.firstMatch.exists || self.springboard.alerts.firstMatch.exists },
            evaluatedWith: nil)
        // iOS shows these (SpringBoard, the notification daemon), not the app.
        // They come in a few seconds, but on a loaded Simulator those services
        // stall for up to two minutes (usernotificationsd waiting on the
        // notification settings service), as long as XCTest waits for idle.
        let asked = Date()
        guard XCTWaiter.wait(for: [found], timeout: 120) == .completed else {
            // What was on screen instead, for the failure's triage.
            let screen = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
            screen.name = "no-alert"
            screen.lifetime = .keepAlways
            add(screen)
            let notifications = app.switches["settings.notifications"]
            return XCTFail(
                "no alert to answer with \(buttons) (notifications switch: "
                    + "\(notifications.exists ? String(describing: notifications.value ?? "nil") : "gone"))")
        }
        let waited = Date().timeIntervalSince(asked)
        if waited > 10 { print("answerAlert: iOS's alert came after \(Int(waited)) s") }
        let alert = app.alerts.firstMatch.exists ? app.alerts.firstMatch : springboard.alerts.firstMatch
        shot("alert-\(buttons[0].lowercased())")
        for label in buttons where alert.buttons[label].exists {
            alert.buttons[label].tap()
            return
        }
        XCTFail("the alert has none of \(buttons): \(alert.debugDescription)")
    }

    private func waitUntil(timeout: TimeInterval = 5, _ condition: @escaping () -> Bool) -> Bool {
        let met = expectation(for: NSPredicate { _, _ in condition() }, evaluatedWith: nil)
        return XCTWaiter.wait(for: [met], timeout: timeout) == .completed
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
