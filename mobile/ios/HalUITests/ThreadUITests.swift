import Network
import XCTest

/// The conversation against a fake host of its own (`smoke-test.sh` runs
/// it, with `HAL_PAIR_LINK_4`, its pairing text, and the screenshot
/// settings as `HalUITests`; its replies stream slowly, `--chunk-ms 800`): a long
/// transcript and loading further back, tool groups and markdown, a message
/// sent and streamed, Stop, the model and context sheets, a captioned preview
/// card and its pictures, an approval and a question answered, a draft kept
/// across a restart, and a new thread started.
final class ThreadUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private let timeout: TimeInterval = 30
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication.underTest()
    }

    func testConversation() throws {
        let link = try XCTUnwrap(env["HAL_PAIR_LINK_4"], "HAL_PAIR_LINK_4 isn't set")
        let app: XCUIApplication = self.app
        app.launchArguments = ["-hal-reset"]
        app.launch()
        pair(link)
        openProject("halicarnassus")

        // A long transcript opens at its end; scrolled up, it reads further back.
        openThread("Fix the reconnect backoff")
        let transcript = app.scrollViews["thread.transcript"]
        XCTAssertTrue(transcript.waitForExistence(timeout: timeout), "no transcript")
        XCTAssertTrue(
            app.staticTexts["Switched to Opus"].waitForExistence(timeout: timeout), "the transcript isn't at its end")
        shot("thread-long-end")
        // Its pictures open full screen, and the conversation is still there after.
        let thumbnail = app.buttons["thumbnail"].firstMatch.exists
            ? app.buttons["thumbnail"].firstMatch : app.otherElements["thumbnail"].firstMatch
        XCTAssertTrue(thumbnail.waitForExistence(timeout: timeout), "no thumbnail")
        thumbnail.tap()
        let closeViewer = app.buttons["gallery.close"]
        XCTAssertTrue(closeViewer.waitForExistence(timeout: 5), "the picture didn't open")
        XCTAssertTrue(app.images["gallery.image"].waitForExistence(timeout: timeout), "the picture didn't load")
        shot("thread-gallery")
        closeViewer.tap()
        XCTAssertTrue(waitUntil { !closeViewer.exists }, "the viewer didn't close")
        XCTAssertTrue(app.staticTexts["Switched to Opus"].exists, "the conversation went with the viewer")
        for _ in 0..<6 { transcript.swipeDown(velocity: .fast) }
        XCTAssertTrue(app.buttons["thread.toBottom"].waitForExistence(timeout: 5), "no jump to the latest")
        shot("thread-long-scrolled")
        // Near the top of what's loaded (it starts in Step 59), it reads one
        // batch further back (Steps 47 to 59), keeps the reader where they
        // were rather than jumping to the batch's top, and reads no more
        // until they scroll up to it.
        let top = app.staticTexts["Step 60: keep going on the backoff"]
        for _ in 0..<40 where !top.exists { transcript.swipeDown(velocity: .fast) }
        XCTAssertTrue(top.exists, "never got near the top of what's loaded")
        let loaded = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Step 58 is in")).firstMatch
        // Let the batch come in (the Mac takes a moment) before reading on.
        Thread.sleep(forTimeInterval: 2)
        for _ in 0..<8 where !loaded.exists { transcript.swipeDown(velocity: .slow) }
        XCTAssertTrue(loaded.waitForExistence(timeout: timeout), "nothing earlier was read")
        Thread.sleep(forTimeInterval: 2)
        let batchTop = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Step 47 is in")).firstMatch
        XCTAssertFalse(batchTop.exists, "it jumped to the top of the batch")
        XCTAssertFalse(app.staticTexts["Step 46: keep going on the backoff"].exists, "it read a second batch unasked")
        XCTAssertFalse(app.staticTexts["Step 1: keep going on the backoff"].exists, "it read all the way back")
        shot("thread-earlier")
        app.buttons["thread.toBottom"].tap()
        XCTAssertTrue(waitUntil { app.staticTexts["Switched to Opus"].isHittable }, "didn't jump to the latest")

        // A message streams in, with its markdown and code.
        send("Make the backoff jitter")
        // Scrolled up mid-reply, it stays there to read.
        transcript.swipeDown(velocity: .slow)
        let toBottom = app.buttons["thread.toBottom"]
        XCTAssertTrue(toBottom.waitForExistence(timeout: 5), "scrolling up mid-reply didn't leave the end")
        Thread.sleep(forTimeInterval: 1.5)
        XCTAssertTrue(app.buttons["composer.stop"].exists, "the reply ended before it could be checked")
        XCTAssertTrue(toBottom.exists, "the streaming reply pulled the list back to its end")
        toBottom.tap()
        XCTAssertTrue(app.buttons["composer.stop"].waitForExistence(timeout: timeout), "no Stop while it runs")
        shot("thread-streaming")
        // t-backoff's stream holds before its final chunk (--hold-thread
        // t-backoff) so slow XCTest queries can't outlast it; let it finish now.
        try releaseStream("t-backoff", link: link)
        XCTAssertTrue(
            app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "all tests pass")).firstMatch
                .waitForExistence(timeout: timeout), "the reply didn't stream in")
        XCTAssertTrue(waitUntil(timeout: timeout) { !app.buttons["composer.stop"].exists }, "the turn didn't end")
        shot("thread-markdown")

        // Stop: the turn ends interrupted.
        send("Now make it configurable")
        let stop = app.buttons["composer.stop"]
        XCTAssertTrue(stop.waitForExistence(timeout: timeout), "no Stop")
        shot("thread-stop")
        stop.tap()
        XCTAssertTrue(
            app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "Interrupted")).firstMatch
                .waitForExistence(timeout: timeout), "Stop didn't interrupt the turn")

        // The model sheet and the context breakdown.
        app.buttons["composer.model"].tap()
        XCTAssertTrue(app.buttons["model.option"].firstMatch.waitForExistence(timeout: timeout), "no models")
        shot("thread-model-sheet")
        let effort = app.buttons["High"]
        XCTAssertTrue(effort.waitForExistence(timeout: 5), "no effort levels")
        effort.tap()
        XCTAssertTrue(
            waitUntil(timeout: timeout) { app.buttons["composer.model"].label.contains("High") },
            "the effort didn't change")
        dismissSheet()
        app.buttons["composer.context"].tap()
        XCTAssertTrue(app.staticTexts["Context window"].waitForExistence(timeout: 5), "no context breakdown")
        shot("thread-context")
        dismissSheet()

        // Another provider's model on a started thread asks before handing it over.
        app.buttons["composer.model"].tap()
        let gpt = app.buttons.matching(identifier: "model.option")
            .matching(NSPredicate(format: "label CONTAINS %@", "GPT-5.5")).firstMatch
        XCTAssertTrue(gpt.waitForExistence(timeout: timeout), "no other provider's model")
        gpt.tap()
        XCTAssertTrue(app.staticTexts["Hand over to Codex?"].waitForExistence(timeout: 5), "it didn't ask")
        shot("thread-handover")
        app.buttons["handover.cancel"].tap()
        XCTAssertTrue(gpt.waitForExistence(timeout: 5), "Cancel didn't go back to the list")
        XCTAssertTrue(app.buttons["composer.model"].label.contains("Opus"), "Cancel switched anyway")
        gpt.tap()
        let confirm = app.buttons["handover.confirm"]
        XCTAssertTrue(confirm.waitForExistence(timeout: 5), "no Hand over button")
        XCTAssertEqual(confirm.label, "Hand over to GPT-5.5")
        confirm.tap()
        XCTAssertTrue(
            waitUntil(timeout: timeout) { app.buttons["composer.model"].label.contains("GPT-5.5") },
            "it didn't hand over")
        XCTAssertTrue(gpt.waitForExistence(timeout: 5), "the sheet didn't go back to the list")
        dismissSheet()

        // A draft outlives the app.
        let field = composerField()
        XCTAssertTrue(field.waitForExistence(timeout: 5), "no composer")
        field.tap()
        field.typeText("A draft to keep")
        back()
        // A new thread written but not started is listed as a draft, and kept too.
        app.buttons["hub.newThread"].tap()
        let newPrompt = promptField()
        XCTAssertTrue(newPrompt.waitForExistence(timeout: 5), "no new thread screen")
        newPrompt.tap()
        newPrompt.typeText("Tidy the settings screen")
        app.buttons["newThread.back"].tap()
        XCTAssertTrue(app.buttons["hub.draft"].waitForExistence(timeout: 5), "the new thread's draft isn't listed")
        shot("hub-draft")
        Thread.sleep(forTimeInterval: 1)
        app.terminate()
        app.launchArguments = []
        app.launch()
        XCTAssertTrue(app.staticTexts["hub.title"].waitForExistence(timeout: timeout), "not back on the hub")
        openThread("Fix the reconnect backoff")
        let kept = composerField()
        XCTAssertTrue(
            waitUntil(timeout: 10) { (kept.value as? String) == "A draft to keep" },
            "the draft wasn't kept: \(kept.value ?? "nil")")
        back()

        // Tool calls fold into groups; a hal call reads as the Mac's.
        openThread("Coordinate the Android workers")
        let group = app.buttons["toolGroup"].firstMatch
        XCTAssertTrue(group.waitForExistence(timeout: timeout), "no tool group")
        shot("thread-tool-group")
        group.tap()
        XCTAssertTrue(
            app.buttons.matching(identifier: "transcript.tool").count >= 2, "opening the group showed no calls")
        shot("thread-tool-group-open")
        back()

        // An approval.
        openThread("Add a dark theme")
        let allow = app.buttons["permission.allow"]
        XCTAssertTrue(allow.waitForExistence(timeout: timeout), "no approval")
        // Open while it waits, as on the Mac: approve seeing what runs.
        XCTAssertTrue(app.staticTexts["Input"].exists, "the approval doesn't show its input")
        shot("thread-approval")
        allow.tap()
        XCTAssertTrue(waitUntil(timeout: timeout) { !allow.exists }, "the approval stayed")
        back()

        // Questions: one option, several, then Answer.
        openThread("Pick an auth method")
        let submit = app.buttons["question.submit"]
        XCTAssertTrue(submit.waitForExistence(timeout: timeout), "no question")
        XCTAssertFalse(submit.isEnabled, "Answer is enabled with nothing chosen")
        shot("thread-question")
        option("Passkeys").tap()
        option("Web").tap()
        option("CLI").tap()
        XCTAssertTrue(submit.isEnabled, "Answer isn't enabled")
        submit.tap()
        XCTAssertTrue(
            app.staticTexts["You answered"].waitForExistence(timeout: timeout), "the answer didn't show")
        XCTAssertTrue(app.staticTexts["Web, CLI"].exists, "the answer reads wrong")
        shot("thread-answered")
        back()

        // The new thread's draft, after the restart: it opens with its prompt,
        // starts with what was typed, and opens as a thread.
        let draft = app.buttons["hub.draft"]
        XCTAssertTrue(draft.waitForExistence(timeout: 5), "the new thread's draft wasn't kept")
        draft.tap()
        let prompt = promptField()
        XCTAssertTrue(
            waitUntil { (prompt.value as? String) == "Tidy the settings screen" },
            "the draft's prompt didn't come back: \(prompt.value ?? "nil")")
        XCTAssertTrue(app.buttons["composer.model"].waitForExistence(timeout: timeout), "no models for the new thread")
        shot("new-thread")
        app.buttons["newThread.mode"].tap()
        let plan = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Plan")).firstMatch
        XCTAssertTrue(plan.waitForExistence(timeout: 5), "no permission modes")
        shot("new-thread-mode")
        plan.tap()
        XCTAssertTrue(waitUntil { app.buttons["newThread.mode"].label.contains("Plan") }, "the mode didn't change")
        app.buttons["newThread.start"].tap()
        XCTAssertTrue(app.buttons["thread.back"].waitForExistence(timeout: timeout), "the new thread didn't open")
        XCTAssertTrue(
            app.staticTexts["Tidy the settings screen"].waitForExistence(timeout: timeout), "not the new thread")
        XCTAssertFalse(app.buttons["hub.draft"].exists, "the started draft is still listed")
        XCTAssertTrue(
            app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "all tests pass")).firstMatch
                .waitForExistence(timeout: timeout), "the new thread's reply didn't come")
        shot("new-thread-started")

        // A draft thrown away from the hub comes back with Undo.
        back()
        app.buttons["hub.newThread"].tap()
        let throwaway = promptField()
        XCTAssertTrue(throwaway.waitForExistence(timeout: 5), "no new thread screen")
        throwaway.tap()
        throwaway.typeText("Maybe later")
        app.buttons["newThread.back"].tap()
        let discard = app.buttons["hub.discardDraft"]
        XCTAssertTrue(discard.waitForExistence(timeout: 5), "the draft isn't listed")
        discard.tap()
        let undo = app.buttons["hub.undoDiscard"]
        XCTAssertTrue(undo.waitForExistence(timeout: 5), "no Undo")
        XCTAssertFalse(app.buttons["hub.draft"].exists, "the draft wasn't discarded")
        shot("hub-undo")
        undo.tap()
        XCTAssertTrue(app.buttons["hub.draft"].waitForExistence(timeout: 5), "Undo didn't bring the draft back")

        // Code blocks a Mac plugin claims draw as its views in the
        // conversation (mermaid, vega-lite); the rest stay code.
        app.buttons["hub.drawer"].tap()
        openProject("website")
        openThread("Sketch the signup flow")
        let mermaid = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Mermaid · flowchart")).firstMatch
        XCTAssertTrue(mermaid.waitForExistence(timeout: timeout), "the mermaid block didn't draw as the plugin's view")
        XCTAssertTrue(
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Vega-Lite · bar chart")).firstMatch
                .waitForExistence(timeout: timeout), "the vega-lite block didn't draw as the plugin's view")
        shot("thread-fences")
        let rust = app.staticTexts["fn signup() {}"]
        let list = app.scrollViews["thread.transcript"]
        for _ in 0..<4 where !rust.exists { list.swipeUp() }
        XCTAssertTrue(rust.exists, "the rust block isn't code")

        // The screen's full-screen views and sheets, one after another: the
        // diagram full screen, then a composer sheet.
        // The card's own Expand (the plugin's), or the app's under a chart without one.
        let expand = app.buttons.matching(
            NSPredicate(format: "identifier == %@ OR label == %@", "fence.expand", "Expand")
        ).firstMatch
        for _ in 0..<6 where !(expand.exists && expand.isHittable) { list.swipeDown(velocity: .slow) }
        XCTAssertTrue(expand.waitForExistence(timeout: 5), "no Expand on the diagrams")
        expand.tap()
        let closeVector = app.buttons["viewer.close"]
        XCTAssertTrue(closeVector.waitForExistence(timeout: 5), "the diagram didn't open full screen")
        shot("thread-fence-viewer")
        closeVector.tap()
        XCTAssertTrue(waitUntil { !closeVector.exists }, "the diagram viewer didn't close")
        openAndCloseModelSheet()
        back()

        // Pictures open at the one tapped (not the first), then a sheet still opens.
        openThread("Review the landing page screenshots")
        let thumbnails = app.descendants(matching: .any).matching(identifier: "thumbnail")
        let second = thumbnails.element(boundBy: 1)
        XCTAssertTrue(second.waitForExistence(timeout: timeout), "fewer than two pictures")
        // The thread opens at its end, which can leave the first strip under
        // the bar (where XCUITest still calls it hittable, and a tap lands on
        // the status bar): scrolled a little at a time until it is clear of
        // the bar and the composer.
        let window = app.windows.firstMatch
        let clear = {
            second.isHittable && second.frame.minY > window.frame.height * 0.15
                && second.frame.maxY < window.frame.height * 0.75
        }
        for _ in 0..<12 where !clear() {
            let from = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
            let down = second.frame.midY < window.frame.midY
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: down ? 120 : -120)))
        }
        XCTAssertTrue(clear(), "the second picture never came clear of the bar")
        second.tap()
        let page = app.staticTexts["gallery.page"]
        XCTAssertTrue(page.waitForExistence(timeout: 5), "the viewer didn't open")
        XCTAssertTrue(waitUntil { page.label.hasPrefix("2 / ") }, "the viewer opened at \(page.label), not 2")
        XCTAssertTrue(app.images["gallery.image"].firstMatch.waitForExistence(timeout: timeout), "no picture")
        shot("thread-gallery-second")
        app.buttons["gallery.close"].tap()
        XCTAssertTrue(waitUntil { !page.exists }, "the viewer didn't close")
        // Back to the end, if reaching the picture scrolled away from it.
        let jump = app.buttons["thread.toBottom"]
        if jump.waitForExistence(timeout: 2) { jump.tap() }
        checkPreviewCard()
        openAndCloseModelSheet()
    }

    // Steps

    /// A captioned `hal call preview show`: its own card, never folded; a
    /// picture tapped opens just that set at it, with its title and caption.
    /// In "Review the landing page screenshots", at its end.
    private func checkPreviewCard() {
        XCTAssertTrue(
            app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Worked for 12s · $0.0800")).firstMatch
                .waitForExistence(timeout: timeout), "the transcript isn't at its end")
        // Scrolled back a little at a time until the card's heading is clear of
        // the bar (on a small screen at a large text size, until it's made at all).
        let heading = app.buttons["preview.heading"]
        let window = app.windows.firstMatch
        for _ in 0..<16 where !heading.exists || heading.frame.minY < window.frame.height * 0.15 {
            let from = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: 120)))
        }
        XCTAssertTrue(heading.waitForExistence(timeout: 5), "no preview card")
        XCTAssertTrue(heading.label.contains("Landing page: the picks"), "heading reads \(heading.label)")
        // Off screen, a lazy list hasn't made them yet: looked for once it shows.
        let thumbnails = app.buttons.matching(identifier: "preview.thumbnail")
        XCTAssertTrue(thumbnails.firstMatch.waitForExistence(timeout: 5), "no thumbnails")
        XCTAssertEqual(thumbnails.firstMatch.label, "Dark workspace: check the sidebar's contrast")
        shot("thread-preview-card")
        thumbnails.element(boundBy: 1).tap()
        let page = app.staticTexts["gallery.page"]
        XCTAssertTrue(page.waitForExistence(timeout: 5), "the viewer didn't open")
        XCTAssertEqual(page.label, "2 / 3", "not just the card's set, at the picture tapped")
        XCTAssertEqual(app.descendants(matching: .any)["gallery.title"].label, "Landing page: the picks")
        // The band is one element (a long caption scrolls), whatever its type.
        let caption = app.descendants(matching: .any)["gallery.caption"]
        XCTAssertTrue(caption.label.hasPrefix("Palette, light"), "caption reads \(caption.label)")
        shot("thread-preview-gallery")
        // Swiped to a picture without a caption: none shows.
        app.swipeLeft()
        XCTAssertTrue(waitUntil { page.label == "3 / 3" }, "didn't page")
        XCTAssertFalse(caption.exists)
        app.buttons["gallery.close"].tap()
        XCTAssertTrue(waitUntil { !page.exists }, "the viewer didn't close")
        // A link in the reply opens the thread's pictures, the caption still with
        // its picture. Scrolled to it first: at large text sizes it's below.
        let link = app.links.matching(NSPredicate(format: "label == %@", "the dark workspace")).firstMatch
        for _ in 0..<12 where !(link.exists && link.isHittable) {
            let from = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.6))
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: -120)))
        }
        XCTAssertTrue(link.isHittable, "the reply's link to the dark workspace isn't on screen")
        link.tap()
        XCTAssertTrue(caption.waitForExistence(timeout: 5), "the picture opened from a link has no caption")
        XCTAssertEqual(caption.label, "Dark workspace: check the sidebar's contrast")
        shot("thread-preview-gallery-from-link")
        app.buttons["gallery.close"].tap()
        XCTAssertTrue(waitUntil { !page.exists }, "the viewer didn't close")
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

    private func back() {
        let back = app.buttons["thread.back"]
        back.tap()
        XCTAssertTrue(waitUntil { !back.exists }, "Back didn't show the hub")
    }

    // Both are SwiftUI TextFields (vertical ones), text fields to XCUITest.
    private func composerField() -> XCUIElement { app.textFields["composer.text"] }

    private func promptField() -> XCUIElement { app.textFields["newThread.prompt"] }

    private func send(_ text: String) {
        let field = composerField()
        XCTAssertTrue(field.waitForExistence(timeout: 5), "no composer")
        field.tap()
        field.typeText(text)
        let send = app.buttons["composer.send"]
        XCTAssertTrue(send.isEnabled, "Send isn't enabled")
        send.tap()
        XCTAssertTrue(
            app.staticTexts[text].waitForExistence(timeout: timeout), "the sent message isn't in the transcript")
    }

    private func option(_ label: String) -> XCUIElement {
        app.buttons.matching(identifier: "question.option")
            .matching(NSPredicate(format: "label BEGINSWITH %@", label)).firstMatch
    }

    private func openAndCloseModelSheet() {
        app.buttons["composer.model"].tap()
        XCTAssertTrue(app.buttons["model.option"].firstMatch.waitForExistence(timeout: timeout), "no model sheet")
        dismissSheet()
        XCTAssertTrue(waitUntil { !self.app.buttons["model.option"].firstMatch.exists }, "the sheet didn't close")
    }

    private func dismissSheet() {
        let app: XCUIApplication = self.app
        // Drag the sheet down by its grabber.
        let top = app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.45))
        top.press(forDuration: 0.05, thenDragTo: app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.98)))
        _ = waitUntil { !app.otherElements["sheet.model"].exists && !app.otherElements["sheet.context"].exists }
    }

    private func waitUntil(timeout: TimeInterval = 5, _ condition: @escaping () -> Bool) -> Bool {
        let met = expectation(for: NSPredicate { _, _ in condition() }, evaluatedWith: nil)
        return XCTWaiter.wait(for: [met], timeout: timeout) == .completed
    }

    /// Tell the fake host (`--hold-thread`) to finish `thread`'s held reply.
    private func releaseStream(_ thread: String, link: String) throws {
        let lan = try XCTUnwrap(
            link.split(separator: " ").first { $0.hasPrefix("lan=") }.map { String($0.dropFirst(4)) },
            "no lan= in pairing link")
        let parts = lan.split(separator: ":")
        guard parts.count == 2, let port = NWEndpoint.Port(String(parts[1])) else {
            XCTFail("bad lan address \(lan)")
            return
        }
        let conn = NWConnection(host: NWEndpoint.Host(String(parts[0])), port: port, using: .tcp)
        let done = DispatchSemaphore(value: 0)
        var finished = false
        var buffer = Data()
        var failure: String?
        let queue = DispatchQueue(label: "hal.uitest.release")
        let finish: () -> Void = {
            guard !finished else { return }
            finished = true
            done.signal()
        }
        func readMore() {
            conn.receive(minimumIncompleteLength: 1, maximumLength: 1024) { data, _, isComplete, error in
                if let data { buffer.append(data) }
                if isComplete || buffer.count >= 4096 {
                    finish()
                } else if let error {
                    if buffer.isEmpty { failure = "receive failed: \(error)" }
                    finish()
                } else {
                    readMore()
                }
            }
        }
        conn.stateUpdateHandler = { state in
            switch state {
            case .ready:
                let req = Data(
                    "POST /release/\(thread) HTTP/1.1\r\nHost: \(lan)\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .utf8)
                conn.send(content: req, completion: .contentProcessed { error in
                    if let error {
                        failure = "send failed: \(error)"
                        finish()
                        return
                    }
                    readMore()
                })
            case .failed(let error):
                failure = "connect failed: \(error)"
                finish()
            default:
                break
            }
        }
        conn.start(queue: queue)
        defer { conn.cancel() }
        XCTAssertEqual(done.wait(timeout: .now() + 5), .success, "releasing \(thread) timed out")
        // Synchronize with `queue` before reading shared vars after `cancel()`.
        conn.cancel()
        queue.sync {}
        if let failure { XCTFail("releasing \(thread): \(failure)") }
        let reply = String(decoding: buffer, as: UTF8.self)
        let sections = reply.components(separatedBy: "\r\n\r\n")
        let statusLine = sections.first?.components(separatedBy: "\r\n").first ?? ""
        let releasedCount = sections.count >= 2 ? Int(sections[1].trimmingCharacters(in: .whitespacesAndNewlines)) : nil
        XCTAssertTrue(statusLine.hasPrefix("HTTP/1.1 200 "), "releasing \(thread) failed: \(reply)")
        XCTAssertTrue((releasedCount ?? 0) >= 1, "releasing \(thread) didn't release an active hold: \(reply)")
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
