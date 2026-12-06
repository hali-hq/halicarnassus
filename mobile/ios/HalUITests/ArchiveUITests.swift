import XCTest

/// Archived threads against a fake host of its own (`smoke-test.sh` runs
/// it, with `HAL_PAIR_LINK_7`): the hub's Archived view, an archived thread
/// read only and restored into a live one, a busy thread archived after
/// asking (and Undo), a live thread archived from its header, an archived
/// one deleted, and a search with no matches.
final class ArchiveUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testArchive() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_7"], "HAL_PAIR_LINK_7 isn't set")
        app.launchArguments = ["-hal-reset"]
        app.launch()
        pair(link)
        openProject("halicarnassus")

        // The Archived view lists the project's archived threads.
        showArchived(true)
        let icons = archivedRow("Redraw the toolbar icons")
        XCTAssertTrue(icons.waitForExistence(timeout: timeout), "the archived thread isn't listed")
        XCTAssertFalse(archivedRow("Try a sticky navigation bar").exists, "another project's archived thread shows")
        XCTAssertFalse(app.buttons["hub.newThread"].exists, "New thread shows over the archive")
        shot("archive-list")

        // Read only: no composer, no approval buttons, Restore and Delete instead.
        icons.tap()
        XCTAssertTrue(app.otherElements["archived.bar"].waitForExistence(timeout: timeout), "no archived bar")
        XCTAssertTrue(app.scrollViews["thread.transcript"].waitForExistence(timeout: timeout), "no transcript")
        XCTAssertFalse(app.textFields["composer.text"].exists, "an archived thread has a composer")
        XCTAssertFalse(app.buttons["permission.allow"].exists, "an archived thread's approval can be answered")
        shot("archive-thread")

        // Restored, it carries on as a live conversation.
        app.buttons["archived.restore"].tap()
        XCTAssertTrue(app.textFields["composer.text"].waitForExistence(timeout: timeout), "no composer after Restore")
        XCTAssertFalse(app.otherElements["archived.bar"].exists, "the archived bar stayed")
        shot("archive-restored")
        back()
        showArchived(false)
        XCTAssertTrue(liveRow("Redraw the toolbar icons").waitForExistence(timeout: timeout), "not back in the list")

        // A thread waiting on an approval asks before it's stopped and archived; Undo brings it back.
        let dark = liveRow("Add a dark theme")
        XCTAssertTrue(dark.waitForExistence(timeout: timeout), "no busy thread")
        dark.press(forDuration: 1.0)
        let archive = button("hub.archive", "Archive")
        XCTAssertTrue(archive.waitForExistence(timeout: 5), "no Archive in the row's menu")
        archive.tap()
        let confirm = button("archive.confirm", "Stop and archive", in: app.alerts)
        XCTAssertTrue(confirm.waitForExistence(timeout: timeout), "a busy thread wasn't asked about")
        shot("archive-busy")
        confirm.tap()
        let undo = app.buttons["hub.undoArchive"]
        XCTAssertTrue(undo.waitForExistence(timeout: timeout), "no Undo after archiving")
        XCTAssertTrue(waitUntil(timeout: timeout) { !dark.exists }, "the archived thread stayed in the list")
        shot("archive-undo")
        undo.tap()
        XCTAssertTrue(dark.waitForExistence(timeout: timeout), "Undo didn't bring it back")

        // Archived from its conversation's header: back to the hub.
        openThread("Redraw the toolbar icons")
        app.buttons["thread.menu"].tap()
        let headerArchive = button("thread.archive", "Archive")
        XCTAssertTrue(headerArchive.waitForExistence(timeout: 5), "no Archive in the header menu")
        headerArchive.tap()
        XCTAssertTrue(waitUntil(timeout: timeout) { !self.app.buttons["thread.back"].exists }, "the thread stayed")
        XCTAssertTrue(waitUntil(timeout: timeout) { !self.liveRow("Redraw the toolbar icons").exists }, "still listed")

        // Deleted from the Archived view, after asking.
        showArchived(true)
        XCTAssertTrue(icons.waitForExistence(timeout: timeout), "not in the archive")
        let menu = app.buttons.matching(identifier: "archived.menu").firstMatch
        menu.tap()
        let delete = button("archived.delete", "Delete")
        XCTAssertTrue(delete.waitForExistence(timeout: 5), "no Delete in the menu")
        delete.tap()
        let confirmDelete = button("archived.confirmDelete", "Delete", in: app.alerts)
        XCTAssertTrue(confirmDelete.waitForExistence(timeout: 5), "Delete didn't ask")
        shot("archive-delete")
        confirmDelete.tap()
        XCTAssertTrue(waitUntil(timeout: timeout) { !icons.exists }, "still in the archive")
        XCTAssertTrue(app.staticTexts["archived.empty"].waitForExistence(timeout: timeout), "no empty state")
        XCTAssertEqual(app.staticTexts["archived.empty"].label, "No archived threads")
        shot("archive-empty")

        // A search with no matches says so.
        let search = app.textFields["hub.search"]
        search.tap()
        search.typeText("nothing like this")
        XCTAssertTrue(
            waitUntil(timeout: timeout) { self.app.staticTexts["archived.empty"].label == "No archived threads match" },
            "no no-matches state")
    }

    private func showArchived(_ archived: Bool) {
        let segment = app.buttons[archived ? "hub.mode.archived" : "hub.mode.active"]
        XCTAssertTrue(segment.waitForExistence(timeout: timeout), "no Active / Archived switch")
        segment.tap()
    }

    /// A menu's or alert's button, by its identifier or (where iOS drops
    /// that) its label; alerts can list a button twice.
    private func button(_ id: String, _ label: String, in scope: XCUIElementQuery? = nil) -> XCUIElement {
        (scope?.buttons ?? app.buttons)
            .matching(NSPredicate(format: "identifier == %@ OR label == %@", id, label)).firstMatch
    }

    private func archivedRow(_ title: String) -> XCUIElement {
        app.buttons.matching(identifier: "archived.thread")
            .matching(NSPredicate(format: "label CONTAINS %@", title)).firstMatch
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
        let row = liveRow(title)
        XCTAssertTrue(row.waitForExistence(timeout: timeout), "\(title) isn't in the hub")
        row.tap()
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: 5), "no thread screen")
        XCTAssertTrue(app.scrollViews["thread.transcript"].waitForExistence(timeout: timeout), "no transcript")
    }

    private func back() {
        let back = app.buttons["thread.back"]
        back.tap()
        XCTAssertTrue(waitUntil { !back.exists }, "Back didn't show the hub")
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
