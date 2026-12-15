import XCTest

@testable import Hal

/// The conversation's non-UI parts: tool groups, the transcript's patches,
/// drafts, new-thread choices and the composer's labels (Android's
/// `ToolGroupsTest`, `DraftStoreTest`, `NewThreadPrefsTest`, `ComposerMetaTest`).
@MainActor
final class ThreadTests: XCTestCase {
    // Items

    private func tool(output: Bool = true, error: Bool = false, permission: PermissionState? = nil) -> ItemBody {
        .tool(
            tool: ToolView(
                name: "Bash", summary: "ls", input: "", output: output
                    ? ToolOutputView(text: "ok", error: error, truncated: false) : nil,
                permission: permission, questions: [], answers: [], images: [], imageCaptions: [], halCall: nil,
                preview: nil))
    }

    /// A `hal call preview show --title Tabs` of `pictures` (ref and caption, "" for none).
    private func shown(_ pictures: [(String, String)]) -> ItemBody {
        .tool(
            tool: ToolView(
                name: "mcp__hal__hal", summary: "hal call preview show", input: "{}",
                output: ToolOutputView(text: "Showing", error: false, truncated: false),
                permission: nil, questions: [], answers: [], images: pictures.map(\.0),
                imageCaptions: pictures.map(\.1), halCall: nil,
                preview: PreviewCardView(
                    title: "Tabs", about: "Tabs", start: 0,
                    pictures: pictures.map { PictureView(image: $0.0, caption: $0.1.isEmpty ? nil : $0.1) })))
    }

    private func item(_ ix: Int64, _ body: ItemBody, id: Int64? = nil) -> ItemView {
        ItemView(id: id ?? 100 + ix, ix: ix, at: nil, body: body)
    }

    private let text = ItemBody.assistant(
        blocks: [.paragraph(spans: [MdSpan(text: "hi", bold: false, italic: false, strike: false, code: false, small: false, picture: nil, link: nil, image: nil, action: nil)])],
        streaming: false, images: [])
    private let user = ItemBody.user(text: "do it", images: [], sender: nil, fromOther: false)
    private let thinking = ItemBody.thinking(text: "hmm", streaming: false)
    private let turnEnd = ItemBody.turnEnd(error: false, subtype: "success", durationMs: 1200, costUsd: nil)

    // Tool groups

    func testGroupsNeedTwoCallsAndTakeThoughts() {
        let kinds = [user, thinking, tool(), thinking, tool(error: true), text, tool()].map(itemGroupKind)
        let groups = findToolGroups(kinds)
        XCTAssertEqual(groups.count, 1)
        XCTAssertEqual(groups[0].items, 1...4)
        XCTAssertEqual(groups[0].lastCall, 4)
        XCTAssertEqual(groups[0].count, 2)
        XCTAssertEqual(groups[0].status, .failed)
        // Both thoughts have text: the folded header says so.
        XCTAssertEqual(groups[0].thoughts, 2)
    }

    func testOnlyThoughtsWithTextAreCounted() {
        let empty = ItemBody.thinking(text: " ", streaming: false)
        XCTAssertEqual(itemGroupKind(empty), .quiet)
        XCTAssertEqual(itemGroupKind(thinking), .thought)
        XCTAssertEqual(findToolGroups([empty, tool(), tool()].map(itemGroupKind))[0].thoughts, 0)
        XCTAssertEqual(findToolGroups([tool(), thinking, tool()].map(itemGroupKind))[0].thoughts, 1)
    }

    func testAPendingApprovalOpensItsGroup() {
        let kinds = [tool(), tool(output: false, permission: .pending(description: nil, canRemember: false))]
            .map(itemGroupKind)
        let groups = findToolGroups(kinds)
        XCTAssertEqual(groups[0].status, .pending)
        let rows = buildTranscriptRows(count: 2, groups: groups) { _, folded in folded }
        XCTAssertEqual(rows, [.header(groups[0], folded: false), .item(0), .item(1)])
    }

    func testAFoldedGroupHidesItsItems() {
        let groups = findToolGroups([tool(), tool(), text].map(itemGroupKind))
        let rows = buildTranscriptRows(count: 3, groups: groups) { _, folded in folded }
        XCTAssertEqual(rows, [.header(groups[0], folded: true), .item(2)])
    }

    func testAnEmptyReplyIsQuietButAPictureIsnt() {
        XCTAssertEqual(itemGroupKind(.assistant(blocks: [], streaming: true, images: [])), .quiet)
        XCTAssertEqual(itemGroupKind(.assistant(blocks: [], streaming: false, images: ["a"])), .other)
    }

    func testThreadImagesInOrderEachOnce() {
        let items = [
            item(0, .user(text: "", images: ["a", "b"], sender: nil, fromOther: false)),
            item(1, .assistant(blocks: [], streaming: false, images: ["b", "c"])),
        ]
        XCTAssertEqual(threadImages(items).map(\.ref), ["a", "b", "c"])
        XCTAssertEqual(groupImages(items, 1...1), ["b", "c"])
    }

    func testAShownPictureKeepsItsCaptionAndTitleWhereverItOpens() {
        let items = [
            item(0, .user(text: "", images: ["a", "b"], sender: nil, fromOther: false)),
            item(1, shown([("b", "Dark: check contrast"), ("c", "")])),
        ]
        let pictures = threadImages(items)
        // Attached first without one, shown later with one: the caption wins.
        XCTAssertEqual(pictures[1], GalleryPicture(ref: "b", caption: "Dark: check contrast", title: "Tabs"))
        XCTAssertEqual(pictures[2], GalleryPicture(ref: "c", caption: nil, title: "Tabs"))
        XCTAssertEqual(pictures[0], GalleryPicture(ref: "a"))
    }

    func testAPreviewCardOpensJustItsSetAndEndsAGroup() {
        let body = shown([("a", "One"), ("b", "Two")])
        guard case .tool(let tool) = body, let card = tool.preview else { return XCTFail("no card") }
        let gallery = GalleryState { [] }
        gallery.open(card.galleryPictures, at: 1)
        XCTAssertTrue(gallery.isOpen)
        XCTAssertEqual(gallery.shown.map(\.ref), ["a", "b"])
        XCTAssertEqual(gallery.page, 1)
        XCTAssertEqual(gallery.shown[1].caption, "Two")
        XCTAssertEqual(gallery.shown[1].title, "Tabs")
        XCTAssertEqual(itemGroupKind(body), .other)
    }

    // The transcript

    private func patch(
        _ items: [ItemView], reset: Bool = false, earlier: Int64 = 0, len: Int64? = nil
    ) -> TranscriptPatch {
        TranscriptPatch(
            thread: "t", reset: reset, earlier: earlier, len: len ?? earlier + Int64(items.count), items: items,
            loaded: true, loadingEarlier: false, error: nil)
    }

    private func question(answered: Bool = false) -> ItemBody {
        .tool(
            tool: ToolView(
                name: "AskUserQuestion", summary: "Steps", input: "{}", output: nil, permission: nil,
                questions: [
                    QuestionView(
                        question: "Are steps 1 to 4 correct?", header: "Steps",
                        options: [QuestionOptionView(label: "Yes", description: "")], multiSelect: false)
                ],
                answers: answered ? [AnswerInfo(question: "Are steps 1 to 4 correct?", answer: "Yes")] : [],
                images: [], imageCaptions: [], halCall: nil, preview: nil))
    }

    private func rows(_ bodies: [ItemBody]) -> [TranscriptRow] {
        let state = TranscriptState(thread: "t")
        state.apply(patch(bodies.enumerated().map { item(Int64($0.offset), $0.element) }, reset: true))
        return state.rows
    }

    func testAPendingQuestionShowsTheReplyAboveIt() {
        let empty = ItemBody.thinking(text: "", streaming: false)
        // The reply, past the thought and calls between it and the card, and past an empty thought after it.
        let found = pendingQuestionReply(rows([user, text, thinking, tool(), question(), empty]))
        XCTAssertEqual(found, QuestionReply(question: 104, reply: .item(101)))
        // No reply: the thought with text.
        XCTAssertEqual(pendingQuestionReply(rows([user, empty, thinking, question()]))?.reply, .item(102))
        // Nothing to show, an answered question, or one that isn't the newest row.
        XCTAssertNil(pendingQuestionReply(rows([user, empty, question()])))
        XCTAssertNil(pendingQuestionReply(rows([user, text, question(answered: true)])))
        XCTAssertNil(pendingQuestionReply(rows([user, text, question(), text])))
        // A reply from an earlier turn doesn't count.
        XCTAssertNil(pendingQuestionReply(rows([text, turnEnd, user, question()])))
    }

    func testTheListShowsTheReplyOnceAndHoldsItUntilAnAnswer() {
        let asking = QuestionReply(question: 7, reply: .item(1))
        // Opened, or a question streamed in, at the end: show the reply.
        XCTAssertEqual(followAction(atBottom: true, following: false, revealed: nil, question: asking), .reveal)
        // An empty thought after the card: stay on the reply.
        XCTAssertEqual(followAction(atBottom: false, following: true, revealed: 7, question: asking), .stay)
        // Answered, then more came: follow to the end again.
        XCTAssertEqual(followAction(atBottom: false, following: true, revealed: 7, question: nil), .end)
        // The reader scrolled away: leave them there.
        XCTAssertEqual(followAction(atBottom: false, following: false, revealed: 7, question: nil), .stay)
        // Back at the end with the same question waiting: just follow.
        XCTAssertEqual(followAction(atBottom: true, following: false, revealed: 7, question: asking), .end)
        // A new question: show its reply too.
        let next = QuestionReply(question: 9, reply: .item(3))
        XCTAssertEqual(followAction(atBottom: true, following: false, revealed: 7, question: next), .reveal)
    }

    func testAStreamingReplyChangesItsBoxNotTheRows() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(0, user), item(1, text)], reset: true))
        let box = state.boxes[1]
        let rows = state.rows
        let streamed = ItemBody.assistant(blocks: [], streaming: true, images: ["x"])
        state.apply(patch([item(1, streamed)], len: 2))
        XCTAssertTrue(state.boxes[1] === box, "the reply's box was replaced")
        XCTAssertEqual(box.item.body, streamed)
        XCTAssertEqual(state.rows, rows)
    }

    func testPatchesAppendAndTrim() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(0, user), item(1, text), item(2, turnEnd)], reset: true))
        state.apply(patch([item(3, user)], len: 4))
        XCTAssertEqual(state.boxes.map(\.id), [100, 101, 102, 103])
        state.apply(patch([], len: 2))
        XCTAssertEqual(state.boxes.map(\.id), [100, 101])
        // Earlier items read in: a reset with more before.
        state.apply(patch([item(5, user), item(6, text)], reset: true, earlier: 5))
        XCTAssertEqual(state.earlier, 5)
        XCTAssertEqual(state.boxes.count, 2)
    }

    func testEarlierItemsWaitWhileTheReaderScrolls() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(5, user), item(6, text)], reset: true, earlier: 5))
        state.holding = true
        // A reply growing at the end isn't held.
        state.apply(patch([item(7, user)], earlier: 5, len: 8))
        XCTAssertEqual(state.boxes.map(\.id), [105, 106, 107])
        // Earlier items are, and whatever comes after them, in order.
        let earlier = (3...7).map { item($0, $0 == 6 ? text : user) }
        state.apply(patch(earlier, reset: true, earlier: 3))
        state.apply(patch([item(8, turnEnd)], earlier: 3, len: 9))
        XCTAssertEqual(state.earlier, 5)
        XCTAssertEqual(state.boxes.map(\.id), [105, 106, 107])
        // Once the list rests the earlier items come in alone; the rest waits
        // until the list has moved for them.
        state.holding = false
        XCTAssertEqual(state.earlier, 3)
        XCTAssertEqual(state.boxes.map(\.id), [103, 104, 105, 106, 107])
        state.prependSettled()
        XCTAssertEqual(state.boxes.map(\.id), [103, 104, 105, 106, 107, 108])
    }

    func testARunningReplyWaitsForThePrependAheadOfIt() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(5, user), item(6, text)], reset: true, earlier: 5))
        // In while the list rests: the reply's next item, in the same frame, waits.
        state.apply(patch((3...6).map { item($0, user) }, reset: true, earlier: 3))
        state.apply(patch([item(7, text)], earlier: 3, len: 8))
        XCTAssertTrue(state.settlingPrepend)
        XCTAssertEqual(state.boxes.map(\.id), [103, 104, 105, 106])
        state.prependSettled()
        XCTAssertFalse(state.settlingPrepend)
        XCTAssertEqual(state.boxes.map(\.id), [103, 104, 105, 106, 107])
        // Patches after that go straight in.
        state.apply(patch([item(8, turnEnd)], earlier: 3, len: 9))
        XCTAssertEqual(state.boxes.count, 6)
    }

    func testTheReaderStaysPutWhenEarlierItemsComeIn() {
        let place = HeldPlace()
        XCTAssertNil(place.update(.init(y: 600, height: 8000), earlier: 290))
        XCTAssertNil(place.update(.init(y: 300, height: 8000), earlier: 290), "a scroll isn't a prepend")
        XCTAssertNil(place.update(.init(y: 300, height: 8000), earlier: 230), "not laid out with them yet")
        XCTAssertEqual(place.update(.init(y: 300, height: 15000), earlier: 230), 7300)
        XCTAssertNil(place.update(.init(y: 7300, height: 15100), earlier: 230), "a row growing isn't a prepend")
    }

    func testAPrependThatAddsNoHeightIsntTakenForALaterChange() {
        let place = HeldPlace()
        XCTAssertNil(place.update(.init(y: 300, height: 8000), earlier: 290))
        // Calls joining the folded group at the top: nothing the list sees.
        XCTAssertNil(place.update(.init(y: 300, height: 8000), earlier: 230))
        place.settle(earlier: 230)
        // Unfolding that group later moves nothing.
        XCTAssertNil(place.update(.init(y: 300, height: 8400), earlier: 230))
    }

    func testRowsKnowTheLastTurn() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(0, user), item(1, turnEnd), item(2, user), item(3, tool(output: false))], reset: true))
        let last = state.rows.map { row -> Bool in
            if case .item(_, let inLastTurn) = row { inLastTurn } else { false }
        }
        XCTAssertEqual(last, [false, false, true, true])
    }

    func testAnUnknownItemDoesntSplitAGroup() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(0, tool()), item(1, .unknown), item(2, tool()), item(3, text)], reset: true))
        guard case .header(let header) = state.rows.first else { return XCTFail("no group: \(state.rows)") }
        XCTAssertEqual(header.group.items, 0...2)
        XCTAssertEqual(header.group.count, 2)
    }

    func testFoldingAGroupKeepsItByItsFirstItem() {
        let state = TranscriptState(thread: "t")
        state.apply(patch([item(0, tool()), item(1, tool())], reset: true))
        XCTAssertEqual(state.rows.count, 1)
        state.toggleGroup(100, folded: true)
        XCTAssertEqual(state.rows.count, 3)
        state.apply(patch([item(2, tool())], len: 3))
        XCTAssertEqual(state.rows.count, 4, "the open group closed as it grew")
    }

    // Drafts

    private func store(_ values: [String: String] = [:]) -> (DraftStore, () -> [String: String]) {
        var saved = values
        let store = DraftStore(values: values) { key, value in saved[key] = value }
        return (store, { saved })
    }

    private func newDraft(_ id: String, host: String = "mac", text: String = "a prompt", at: Int64 = 1)
        -> NewThreadDraft
    {
        NewThreadDraft(
            id: id, hostId: host, project: "/p", text: text, model: "opus", effort: "high", mode: "PLAN",
            newWorktree: false, updatedAt: at)
    }

    func testDraftsSurviveARestart() {
        let (first, saved) = store()
        first.setThreadDraft(hostId: "mac:1", threadId: "t/1", text: "half a thought")
        first.setNewThreadDraft(newDraft("d1", text: "x = a & b; 100%"))
        let (second, _) = store(saved())
        XCTAssertEqual(second.threadDraft(hostId: "mac:1", threadId: "t/1"), "half a thought")
        XCTAssertEqual(second.newThreadDraft("d1"), newDraft("d1", text: "x = a & b; 100%"))
    }

    func testAndroidsKeysRead() {
        // As Android's DraftStore writes them (URLEncoder).
        let (store, _) = store([
            "t:mac%3A1:t%2F1": "hello",
            "n:d1": "v=1&id=d1&host=mac&project=%2Fp&text=two+words&mode=PLAN&worktree=false&at=5",
        ])
        XCTAssertEqual(store.threadDraft(hostId: "mac:1", threadId: "t/1"), "hello")
        XCTAssertEqual(store.newThreadDraft("d1")?.text, "two words")
        XCTAssertEqual(store.newThreadDraft("d1")?.newWorktree, false)
        XCTAssertNil(decodeNewThreadDraft("id=&host=mac&project=p&text=x"))
    }

    func testBlankTextRemovesADraft() {
        let (store, saved) = store()
        store.setThreadDraft(hostId: "mac", threadId: "t", text: "x")
        store.setThreadDraft(hostId: "mac", threadId: "t", text: "  \n")
        XCTAssertNil(store.threadDraft(hostId: "mac", threadId: "t"))
        XCTAssertTrue(saved().values.isEmpty)
    }

    func testADeletedDraftStaysDeletedUntilRevived() {
        let (store, _) = store()
        store.setNewThreadDraft(newDraft("d1"))
        XCTAssertNotNil(store.deleteNewThreadDraft("d1"))
        store.setNewThreadDraft(newDraft("d1", text: "flushed by a closing screen"))
        XCTAssertNil(store.newThreadDraft("d1"))
        XCTAssertTrue(store.reviveNewThreadDraft(id: "d1", text: "came back"))
        XCTAssertEqual(store.newThreadDraft("d1")?.text, "came back")
        XCTAssertEqual(store.newThreadDraft("d1")?.model, "opus")
        XCTAssertFalse(store.reviveNewThreadDraft(id: "unknown", text: "x"))
    }

    func testAnUnpairedMacsDraftsGo() {
        let (store, _) = store()
        store.setThreadDraft(hostId: "gone", threadId: "t", text: "x")
        store.setNewThreadDraft(newDraft("d1", host: "gone"))
        store.setNewThreadDraft(newDraft("d2", host: "kept"))
        store.forgetHost("gone")
        store.setThreadDraft(hostId: "gone", threadId: "t", text: "flushed")
        XCTAssertNil(store.threadDraft(hostId: "gone", threadId: "t"))
        XCTAssertNil(store.newThreadDraft("d1"))
        XCTAssertNotNil(store.newThreadDraft("d2"))
        store.retainHosts(["kept"])
        store.retainHosts(["kept", "gone"])
        store.setThreadDraft(hostId: "gone", threadId: "t", text: "paired again")
        XCTAssertEqual(store.threadDraft(hostId: "gone", threadId: "t"), "paired again")
    }

    func testHubDraftRows() {
        let drafts = [newDraft("a", text: "Fix the build", at: 1), newDraft("b", text: "\n  Tidy up\nmore", at: 2)]
        XCTAssertEqual(hubDraftRows(drafts, query: "", activeOnly: false).map(\.id), ["b", "a"])
        XCTAssertEqual(hubDraftRows(drafts, query: "fix", activeOnly: false).map(\.id), ["a"])
        XCTAssertEqual(hubDraftRows(drafts, query: "", activeOnly: true), [])
        XCTAssertEqual(draftPreview(drafts[1].text), "Tidy up")
    }

    func testAStartedDraftCantBeRevived() {
        let (store, _) = store()
        store.setNewThreadDraft(newDraft("d1"))
        store.deleteNewThreadDraft("d1")
        store.startedNewThread("d1")
        XCTAssertFalse(store.reviveNewThreadDraft(id: "d1", text: "x"))
    }

    func testPreviewSplitsAnyNewline() {
        XCTAssertEqual(draftPreview("\r\n  first\r\nsecond"), "first")
    }

    func testWaitAtMostGivesUp() async {
        let start = ContinuousClock.now
        await waitAtMost(.milliseconds(100)) { try? await Task.sleep(for: .seconds(10)) }
        XCTAssertLessThan(ContinuousClock.now - start, .seconds(2))
        var done = false
        await waitAtMost(.seconds(10)) { }
        done = true
        XCTAssertTrue(done)
    }

    func testMergeReturned() {
        XCTAssertEqual(mergeReturned("", "sent"), "sent")
        XCTAssertEqual(mergeReturned(" sent ", "sent"), " sent ")
        XCTAssertEqual(mergeReturned("new", "sent"), "sent\nnew")
    }

    // New-thread choices

    private func model(
        _ value: String, efforts: [String] = [], isDefault: Bool = false, provider: String = "p"
    ) -> ModelInfo {
        ModelInfo(
            value: value, displayName: value, provider: provider, effortLevels: efforts,
            default: isDefault)
    }

    func testPickModelAndEffort() {
        let models = [model("a"), model("b", efforts: ["low", "medium", "high"], isDefault: true)]
        XCTAssertEqual(pickModel(models, wanted: "a")?.value, "a")
        XCTAssertEqual(pickModel(models, wanted: "gone")?.value, "b")
        XCTAssertEqual(pickModel([model("x")], wanted: nil)?.value, "x")
        XCTAssertNil(pickEffort(models[0], wanted: "high"))
        XCTAssertEqual(pickEffort(models[1], wanted: "high"), "high")
        XCTAssertEqual(pickEffort(models[1], wanted: "max"), "medium")
        XCTAssertEqual(pickEffort(model("c", efforts: ["low"]), wanted: nil), "low")
    }

    func testAProviderThatNamesModesOffersOnlyThose() {
        let pi = ModelInfo(
            value: "hal.pi:openai-codex/gpt", displayName: "GPT", provider: "Pi", effortLevels: [],
            default: false, modes: [.fullAccess])
        XCTAssertEqual(permissionModes(for: pi), [.fullAccess])
        XCTAssertEqual(modeAllowed(.auto, for: pi), .fullAccess)
        // A provider that names none (an older Mac too) keeps every mode.
        XCTAssertEqual(permissionModes(for: model("a")), allPermissionModes)
        XCTAssertEqual(modeAllowed(.plan, for: model("a")), .plan)
        XCTAssertEqual(permissionModes(for: nil), allPermissionModes)
    }

    func testPrefsRemember() {
        var values: [String: String] = [:]
        let prefs = NewThreadPrefs(read: { values[$0] }, write: { values[$0] = $1 })
        XCTAssertEqual(prefs.mode, .auto)
        XCTAssertTrue(prefs.newWorktree)
        prefs.mode = .acceptEdits
        prefs.newWorktree = false
        XCTAssertEqual(values["mode"], "ACCEPT_EDITS")
        XCTAssertEqual(prefs.mode, .acceptEdits)
        XCTAssertFalse(prefs.newWorktree)
        XCTAssertEqual(permissionModeOf("NONSENSE"), .auto)
    }

    // Labels

    func testComposerLabels() {
        XCTAssertEqual(formatTokens(980), "980")
        XCTAssertEqual(formatTokens(21_100), "21.1k")
        XCTAssertEqual(formatTokens(20_000), "20k")
        XCTAssertEqual(formatTokens(967_000), "967k")
        XCTAssertEqual(formatTokens(1_000_000), "1M")
        XCTAssertEqual(formatTokens(1_500_000), "1.5M")
        XCTAssertEqual(effortLabel("xhigh"), "Extra high")
        XCTAssertEqual(effortLabel("medium"), "Medium")
        XCTAssertEqual(modelChipLabel("Opus 5.5", effort: "medium", fallback: "Default"), "Opus 5.5 · Medium")
        XCTAssertEqual(modelChipLabel(nil, effort: nil, fallback: "Default"), "Default")
        XCTAssertEqual(contextPercent(0.734), 73)
        XCTAssertEqual(contextPercent(2), 100)
        XCTAssertEqual(shareLabel(1, max: 1000), "<1%")
        XCTAssertEqual(shareLabel(120, max: 1000), "12%")
        XCTAssertEqual(shareLabel(5, max: 0), "0%")
        XCTAssertEqual(formatDuration(3_200), "3.2s")
        XCTAssertEqual(formatDuration(42_000), "42s")
        XCTAssertEqual(formatDuration(125_000), "2m 5s")
        let grouped = byProvider([
            ModelInfo(value: "a", displayName: "", provider: "x", effortLevels: [], default: false),
            ModelInfo(value: "b", displayName: "", provider: "y", effortLevels: [], default: false),
            ModelInfo(value: "c", displayName: "", provider: "x", effortLevels: [], default: false),
        ])
        XCTAssertEqual(grouped.map(\.provider), ["x", "y"])
        XCTAssertEqual(grouped[0].models.map(\.value), ["a", "c"])
    }

    /// A provider heading shows its provider's icon, a plugin's own too; an
    /// older Mac names none: `bot`.
    func testAProviderHeadingShowsItsIconElseBot() {
        let pi = ModelInfo(
            value: "pi:or/m", displayName: "M", provider: "Pi", effortLevels: [], default: false,
            icon: "hal.pi/pi")
        let codex = ModelInfo(value: "c", displayName: "", provider: "Codex", effortLevels: [], default: false)
        XCTAssertEqual(providerIcon([pi]), "hal.pi/pi")
        XCTAssertEqual(providerIcon([codex]), "bot")
    }

    /// Only plugin icons (`<plugin id>/<name>`) are asked for again after a
    /// reconnect or a catalog change.
    func testOnlyPluginIconsAreAskedForAgain() {
        let (drafts, _) = store()
        let machine = testMachine(owner: DraftOwner(drafts: drafts))
        defer { machine.dispose() }
        _ = machine.plugins.icon("copy", connected: false)
        _ = machine.plugins.icon("hal.pi/pi", connected: false)
        XCTAssertEqual(machine.plugins.pluginIconNames, ["hal.pi/pi"])
    }

    /// A refetch while a fetch is in flight asks again when it lands; a
    /// plain ask doesn't.
    func testARefetchWhileInFlightAsksAgainWhenItLands() {
        var fetches = IconFetches()
        XCTAssertTrue(fetches.start("hal.pi/pi", refetch: false))
        XCTAssertFalse(fetches.start("hal.pi/pi", refetch: true))
        XCTAssertTrue(fetches.finish("hal.pi/pi"))
        XCTAssertTrue(fetches.start("hal.pi/pi", refetch: false))
        XCTAssertFalse(fetches.finish("hal.pi/pi"))
        XCTAssertTrue(fetches.start("copy", refetch: false))
        XCTAssertFalse(fetches.start("copy", refetch: false))
        XCTAssertFalse(fetches.finish("copy"))
    }

    func testMarkdownLinks() {
        let url = MarkdownLink.image("/tmp/a b.png")!
        XCTAssertEqual(MarkdownLink.imageRef(url), "/tmp/a b.png")
        XCTAssertNil(MarkdownLink.web("javascript:alert(1)"))
        XCTAssertNotNil(MarkdownLink.web("HTTPS://example.com"))
    }

    // Returned drafts & pending send state

    @MainActor
    private final class DraftOwner: MachineOwner {
        let drafts: DraftStore
        init(drafts: DraftStore) { self.drafts = drafts }
        func paired(_ machine: Machine, pairing: Pairing) {}
        func pathsChanged(_ machine: Machine, paths: MacPaths) {}
        func unpair(_ machine: Machine) {}
        func draftReturned(_ machine: Machine, key: String) {
            handleReturnedDraft(machine: machine, key: key, drafts: drafts)
        }
    }

    private func testMachine(owner: MachineOwner, hostId: String = "mac-1") -> Machine {
        let pairing = Pairing(
            paths: MacPaths(macId: hostId, tailnet: nil, lan: "127.0.0.1:1"),
            deviceId: "dev-1", token: "tok-1", hostName: "Test Mac")
        return Machine(owner: owner, deviceName: "test", saved: pairing)
    }

    func testTwoReturnsToAClosedThreadPersistInOrderWithoutDuplicates() {
        let (drafts, saved) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }

        machine.recordReturnedDraft(key: draftKey("t-a"), text: "first message", warning: nil)
        machine.recordReturnedDraft(key: draftKey("t-a"), text: "second message", warning: "may have sent")

        XCTAssertEqual(drafts.threadDraft(hostId: "mac-1", threadId: "t-a"), "first message\nsecond message")
        XCTAssertEqual(saved()["t:mac-1:t-a"], "first message\nsecond message")

        // Opening the thread loads the persisted draft once and surfaces the warning without duplicating text.
        let model = ThreadModel(machine: machine, thread: "t-a", drafts: drafts)
        defer { model.close() }
        XCTAssertEqual(model.draft, "first message\nsecond message")
        XCTAssertEqual(model.warning, "may have sent")
        // Taking again is a no-op.
        model.takeReturned()
        XCTAssertEqual(model.draft, "first message\nsecond message")
    }

    func testReturnToAnOpenThreadMergesIntoComposerOnce() {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }

        let model = ThreadModel(machine: machine, thread: "t-open", drafts: drafts)
        defer { model.close() }
        model.draft = "typing something new"

        machine.recordReturnedDraft(key: draftKey("t-open"), text: "earlier offline send", warning: nil)

        XCTAssertEqual(model.draft, "earlier offline send\ntyping something new")
        XCTAssertEqual(drafts.threadDraft(hostId: "mac-1", threadId: "t-open"), "earlier offline send\ntyping something new")
        // A second takeReturned (e.g. from SwiftUI's onChange) never inserts twice.
        model.takeReturned()
        XCTAssertEqual(model.draft, "earlier offline send\ntyping something new")
    }

    func testReturnedDraftsToAClosedThreadSurviveRestartBeforeReopening() {
        let (firstDrafts, saved) = store()
        let firstOwner = DraftOwner(drafts: firstDrafts)
        let firstMachine = testMachine(owner: firstOwner)

        firstMachine.recordReturnedDraft(key: draftKey("t-restart"), text: "one", warning: nil)
        firstMachine.recordReturnedDraft(key: draftKey("t-restart"), text: "two", warning: nil)
        firstMachine.dispose()

        // Simulate a cold restart: fresh DraftStore parsed from persisted values and a new Machine.
        let (restartedDrafts, _) = store(saved())
        let secondOwner = DraftOwner(drafts: restartedDrafts)
        let secondMachine = testMachine(owner: secondOwner)
        defer { secondMachine.dispose() }

        let model = ThreadModel(machine: secondMachine, thread: "t-restart", drafts: restartedDrafts)
        defer { model.close() }
        XCTAssertEqual(model.draft, "one\ntwo")
    }

    func testCanCancelFollowsCoreHeldOpsAndHandlesAlreadySent() {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }

        let heldItem = PendingSend(op: "op-held", thread: "t-1", project: nil, text: "held")
        let sentItem = PendingSend(op: "op-sent", thread: "t-1", project: nil, text: "already sent")
        let unknownItem = PendingSend(op: "op-new", thread: nil, project: "/p", text: "not yet in core")
        machine.pending = [heldItem, sentItem, unknownItem]

        // Unknown op is not cancellable until the core reports it as held & unsent.
        XCTAssertFalse(machine.canCancel(heldItem))
        XCTAssertFalse(machine.canCancel(unknownItem))

        // Core reports op-held unsent and op-sent sent.
        machine.applyHeldOps([
            HeldOp(op: "op-held", sent: false),
            HeldOp(op: "op-sent", sent: true),
        ])
        XCTAssertTrue(machine.canCancel(heldItem))
        XCTAssertFalse(machine.canCancel(sentItem))
        XCTAssertFalse(machine.canCancel(unknownItem))

        // nil means no change.
        machine.applyHeldOps(nil)
        XCTAssertTrue(machine.canCancel(heldItem))
        XCTAssertFalse(machine.canCancel(sentItem))

        // Racing cancel against core when op was already sent (not in resend):
        // core returns AlreadySent -> draft untouched, op marked sent in heldOps.
        machine.cancel(heldItem)
        XCTAssertFalse(machine.canCancel(heldItem))
        XCTAssertNil(machine.takeDraft(draftKey("t-1")))
        XCTAssertNil(drafts.threadDraft(hostId: "mac-1", threadId: "t-1"))

        // Empty list clears all held ops.
        machine.applyHeldOps([])
        XCTAssertTrue(machine.heldOps.isEmpty)
        XCTAssertFalse(machine.canCancel(heldItem))
    }

    // Handing a thread over to another provider

    func testOnlyAStartedThreadOnAnotherProviderAsks() {
        let codex = model("codex:gpt", provider: "Codex")
        let opus = model("claude:opus", provider: "Claude Code")
        let started = makeThread("t", nil, 1, provider: "Claude Code", started: true)
        XCTAssertTrue(needsHandover(started, codex))
        XCTAssertFalse(needsHandover(started, opus), "the same provider switches")
        let fresh = makeThread("t", nil, 1, provider: "Claude Code", started: false)
        XCTAssertFalse(needsHandover(fresh, codex), "no session yet: nothing to hand over")
        let older = makeThread("t", nil, 1, provider: nil, started: true)
        XCTAssertFalse(needsHandover(older, codex), "an older Mac names no provider: its refusal shows")
    }

    func testAnotherAccountMovesAStartedThreadAfterAsking() {
        let work = AccountInfo(id: "work", name: "Work", initials: "W")
        let home = AccountInfo(id: "home", name: "Personal", initials: "P")
        func thread(started: Bool) -> ThreadInfo {
            ThreadInfo(
                id: "t", title: nil, project: "/p", cwd: "/p", branch: nil, running: false, needsInput: false,
                pendingQuestion: false, bgAgents: 0, bgCommands: 0, unseen: false, background: false, updatedAt: 1,
                parent: nil, model: nil, modelId: "claude:opus", modelName: nil, effort: nil, effortLevels: [],
                provider: "Claude Code", started: started, account: work, mode: nil, context: nil, outbox: [])
        }
        func opus(_ account: AccountInfo) -> ModelInfo {
            ModelInfo(
                value: "claude:opus", displayName: "Opus", provider: "Claude Code", effortLevels: [],
                default: false, account: account)
        }
        let onWork = thread(started: true)
        XCTAssertTrue(isCurrentModel(onWork, opus(work)))
        XCTAssertFalse(isCurrentModel(onWork, opus(home)))
        XCTAssertTrue(asksFirst(onWork, opus(home)))
        XCTAssertEqual(accountChange(onWork, opus(home)), "home")
        XCTAssertNil(accountChange(onWork, opus(work)))
        // The same id on another provider is another account: it goes with
        // the handover, which asks as one.
        let codexWork = ModelInfo(
            value: "codex:gpt", displayName: "GPT", provider: "Codex", effortLevels: [], default: false,
            account: work)
        XCTAssertEqual(accountChange(onWork, codexWork), "work")
        XCTAssertFalse(movesAccount(onWork, codexWork))
        XCTAssertTrue(asksFirst(onWork, codexWork))
        XCTAssertFalse(asksFirst(thread(started: false), opus(home)), "a thread that hasn't started just takes the account")
        let groups = byProvider([opus(work), opus(home), model("codex:gpt", provider: "Codex")])
        XCTAssertEqual(groups.map(\.provider), ["Claude Code · Work", "Claude Code · Personal", "Codex"])
        // A model's group joins its heading, after the account.
        let routed = ModelInfo(
            value: "pi:or/m", displayName: "M", provider: "Pi", effortLevels: [], default: false,
            group: "OpenRouter")
        let local = ModelInfo(
            value: "pi:local/m", displayName: "M", provider: "Pi", effortLevels: [], default: false,
            account: work, group: "Local")
        XCTAssertEqual(byProvider([routed, local]).map(\.provider), ["Pi · OpenRouter", "Pi · Work · Local"])
    }

    func testTheSheetAsksThenCancelsOrHandsOver() async {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }
        let model = ThreadModel(machine: machine, thread: "t", drafts: drafts)
        defer { model.close() }
        let started = makeThread("t", nil, 1, provider: "Claude Code", started: true)
        let codex = self.model("codex:gpt", provider: "Codex")
        model.sheet = .model

        model.chooseModel(codex, in: started)
        XCTAssertEqual(model.handover?.value, "codex:gpt", "another provider's model asks first")
        model.cancelHandover()
        XCTAssertNil(model.handover, "Cancel goes back to the list")

        // Same provider: switches straight away (here the offline Mac refuses it).
        model.chooseModel(self.model("claude:sonnet", provider: "Claude Code"), in: started)
        XCTAssertNil(model.handover)

        // Hand over: the question stays up with the refusal in it.
        model.chooseModel(codex, in: started)
        model.confirmHandover(in: started)
        XCTAssertTrue(model.handingOver)
        for _ in 0..<100 where model.handingOver { try? await Task.sleep(for: .milliseconds(20)) }
        XCTAssertFalse(model.handingOver)
        XCTAssertNotNil(model.modelError, "the refusal shows in the sheet")
        XCTAssertEqual(model.handover?.value, "codex:gpt", "a refused handover keeps asking")

        model.closeSheet()
        XCTAssertNil(model.handover, "closing the sheet forgets the question")
        XCTAssertNil(model.modelError)
    }

    func testNothingDropsAHandoverOnItsWay() async {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }
        let model = ThreadModel(machine: machine, thread: "t", drafts: drafts)
        defer { model.close() }
        let started = makeThread("t", nil, 1, provider: "Claude Code", started: true)
        let codex = self.model("codex:gpt", provider: "Codex")
        model.sheet = .model

        model.chooseModel(codex, in: started)
        model.confirmHandover(in: started)
        XCTAssertTrue(model.handingOver)
        model.cancelHandover()
        XCTAssertEqual(model.handover?.value, "codex:gpt", "Cancel waits for the Mac's answer")
        model.threadChanged(makeThread("t", nil, 1, provider: "Codex", started: false))
        XCTAssertEqual(model.handover?.value, "codex:gpt", "a thread change waits for it too")
        model.closeSheet()
        XCTAssertNil(model.sheet)
        XCTAssertTrue(model.handingOver, "closing the sheet leaves the call to finish")
        for _ in 0..<100 where model.handingOver { try? await Task.sleep(for: .milliseconds(20)) }
        // Refused with the sheet gone: a toast says why, and the question is forgotten.
        XCTAssertNil(model.handover)
        XCTAssertNil(model.modelError)
        XCTAssertNotNil(model.toast, "the refusal wasn't dropped")
    }

    func testARefusalUnderAnotherSheetComesAsAToast() async {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }
        let model = ThreadModel(machine: machine, thread: "t", drafts: drafts)
        defer { model.close() }
        let started = makeThread("t", nil, 1, provider: "Claude Code", started: true)
        model.sheet = .model
        model.chooseModel(self.model("codex:gpt", provider: "Codex"), in: started)
        model.confirmHandover(in: started)
        // The context sheet takes the model sheet's place while the Mac answers.
        model.sheet = .context
        for _ in 0..<100 where model.handingOver { try? await Task.sleep(for: .milliseconds(20)) }
        XCTAssertNil(model.handover, "the question would come back on the next model sheet")
        XCTAssertNil(model.modelError)
        XCTAssertNotNil(model.toast, "the refusal wasn't seen")
    }

    func testTheQuestionGoesWhenTheThreadNoLongerNeedsIt() {
        let (drafts, _) = store()
        let owner = DraftOwner(drafts: drafts)
        let machine = testMachine(owner: owner)
        defer { machine.dispose() }
        let model = ThreadModel(machine: machine, thread: "t", drafts: drafts)
        defer { model.close() }
        let codex = self.model("codex:gpt", provider: "Codex")
        model.chooseModel(codex, in: makeThread("t", nil, 1, provider: "Claude Code", started: true))

        // Another provider still: it keeps asking.
        model.threadChanged(makeThread("t", nil, 1, provider: "Gemini", started: true))
        XCTAssertNotNil(model.handover)
        // Handed to Codex elsewhere: nothing left to ask.
        model.threadChanged(makeThread("t", nil, 1, provider: "Codex", started: true))
        XCTAssertNil(model.handover)

        // A new session not yet started: a plain switch, no question.
        model.chooseModel(codex, in: makeThread("t", nil, 1, provider: "Claude Code", started: true))
        model.threadChanged(makeThread("t", nil, 1, provider: "Claude Code", started: false))
        XCTAssertNil(model.handover)
    }
}
