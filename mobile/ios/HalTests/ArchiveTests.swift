import XCTest

@testable import Hal

/// The archive's non-UI parts: archiving a live thread (asking first when
/// it's busy, Undo only for a real archiving), the Archived list (its
/// search settling, stale answers dropped, paging), and an archived
/// thread opened read only, restored or deleted at its own generation.
@MainActor
final class ArchiveTests: XCTestCase {
    /// An archive that records what it's asked, answering as told. A list
    /// load waits for `release(query)` when `gated`.
    private final class FakeArchive: ArchiveService {
        var pages: [String: ArchivedPage] = [:]
        var pageCalls: [(query: String?, offset: UInt32?)] = []
        var gated = false
        private var waiting: [String: [CheckedContinuation<Void, Never>]] = [:]
        var archiveResult: Result<ArchiveOutcome, ClientError> = .success(
            ArchiveOutcome(archived: true, archiveGen: 3))
        var archiveCalls: [(String, Bool)] = []
        var unarchived: [(String, UInt64)] = []
        var deleted: [(String, UInt64)] = []
        var opened: [(String, UInt64, UInt32)] = []
        var earlierCalls: [(String, UInt64, Int64, UInt32)] = []
        var transcript = ArchivedTranscript(thread: "a", earlier: 0, items: [])
        var openError: ClientError?
        var pageError: ClientError?
        var gatedRestore = false
        private var restoreWaiter: CheckedContinuation<Void, Never>?

        func releaseRestore() {
            restoreWaiter?.resume()
            restoreWaiter = nil
        }
        var earlierPage = ArchivedTranscript(thread: "a", earlier: 0, items: [])

        func release(_ query: String) {
            for waiter in waiting.removeValue(forKey: query) ?? [] { waiter.resume() }
        }

        func archivedThreads(project: String?, query: String?, limit: UInt32?, offset: UInt32?) async throws
            -> ArchivedPage
        {
            pageCalls.append((query, offset))
            if let pageError { throw pageError }
            let key = query ?? ""
            if gated { await withCheckedContinuation { waiting[key, default: []].append($0) } }
            return pages[key] ?? ArchivedPage(threads: [], hasMore: false)
        }

        func openArchived(thread: String, archiveGen: UInt64, last: UInt32) async throws -> ArchivedTranscript {
            opened.append((thread, archiveGen, last))
            if let openError { throw openError }
            return transcript
        }

        func earlierArchived(thread: String, archiveGen: UInt64, before: Int64, count: UInt32) async throws
            -> ArchivedTranscript
        {
            earlierCalls.append((thread, archiveGen, before, count))
            return earlierPage
        }

        func archiveThread(thread: String, force: Bool) async throws -> ArchiveOutcome {
            archiveCalls.append((thread, force))
            return try archiveResult.get()
        }

        func unarchiveThread(thread: String, archiveGen: UInt64) async throws {
            unarchived.append((thread, archiveGen))
            if gatedRestore { await withCheckedContinuation { restoreWaiter = $0 } }
        }

        func deleteArchivedThread(thread: String, archiveGen: UInt64) async throws {
            deleted.append((thread, archiveGen))
        }
    }

    private final class Owner: MachineOwner {
        func paired(_ machine: Machine, pairing: Pairing) {}
        func pathsChanged(_ machine: Machine, paths: MacPaths) {}
        func unpair(_ machine: Machine) {}
    }

    private func archived(_ id: String, gen: UInt64?, at: Int64 = 100) -> ThreadInfo {
        ThreadInfo(
            id: id, title: id.uppercased(), project: "/p", cwd: "/p", branch: nil, running: false, needsInput: false,
            pendingQuestion: false, bgAgents: 0, bgCommands: 0, unseen: false, background: false, updatedAt: at,
            parent: nil, model: nil, modelId: nil, modelName: nil, effort: nil, effortLevels: [], mode: nil,
            context: nil, outbox: [], archivedAt: at, archiveGen: gen)
    }

    private func page(_ ids: [String], more: Bool = false) -> ArchivedPage {
        ArchivedPage(threads: ids.map { archived($0, gen: 1) }, hasMore: more)
    }

    private func item(_ id: Int64) -> ItemView {
        ItemView(id: id, ix: id, at: nil, body: .user(text: "m\(id)", images: [], sender: nil, fromOther: false))
    }

    /// Lets the main actor run the tasks the models started.
    private func settle(_ until: () -> Bool) async {
        for _ in 0..<200 where !until() { try? await Task.sleep(for: .milliseconds(5)) }
    }

    // Archiving a live thread

    func testABusyThreadAsksFirstThenArchivesWithForce() async {
        let fake = FakeArchive()
        fake.archiveResult = .failure(.Host(message: archiveBusyError()))
        let first = await runArchive(fake, thread: "t", force: false)
        XCTAssertEqual(first, .busy)
        fake.archiveResult = .success(ArchiveOutcome(archived: true, archiveGen: 9))
        let second = await runArchive(fake, thread: "t", force: true)
        XCTAssertEqual(second, .archived(gen: 9))
        XCTAssertEqual(fake.archiveCalls.map(\.1), [false, true])
    }

    func testAnotherRefusalIsAFailureNotAQuestion() async {
        let fake = FakeArchive()
        fake.archiveResult = .failure(.Host(message: "nope"))
        let attempt = await runArchive(fake, thread: "t", force: false)
        XCTAssertEqual(attempt, .failed("nope"))
        // Busy again after the user agreed: say so rather than ask again.
        fake.archiveResult = .failure(.Host(message: archiveBusyError()))
        let forced = await runArchive(fake, thread: "t", force: true)
        XCTAssertEqual(forced, .failed(archiveBusyError()))
    }

    func testAnEmptyThreadDroppedOffersNoUndo() async {
        let fake = FakeArchive()
        fake.archiveResult = .success(ArchiveOutcome(archived: false, archiveGen: nil))
        let attempt = await runArchive(fake, thread: "t", force: false)
        XCTAssertEqual(attempt, .dropped)

        let machine = Machine(owner: Owner(), deviceName: "test", saved: nil)
        defer { machine.dispose() }
        machine.noteArchived(.dropped, ArchiveRequest(thread: "t", title: nil, project: "/p"))
        XCTAssertNil(machine.archiveUndo)
        machine.noteArchived(.archived(gen: 4), ArchiveRequest(thread: "u", title: "U", project: "/p"))
        XCTAssertEqual(machine.archiveUndo?.thread, "u")
        XCTAssertEqual(machine.archiveUndo?.archiveGen, 4)
        XCTAssertEqual(machine.archiveUndo?.project, "/p")
        // A busy refusal or a failure leaves the last Undo be.
        machine.noteArchived(.busy, ArchiveRequest(thread: "v", title: nil, project: "/p"))
        XCTAssertEqual(machine.archiveUndo?.thread, "u")
    }

    func testAMachineOfAnOlderOrUnconnectedMacHasNoArchive() {
        let machine = Machine(owner: Owner(), deviceName: "test", saved: nil)
        defer { machine.dispose() }
        XCTAssertFalse(machine.supportsArchive)
    }

    // The Archived list

    func testTheListLoadsItsProjectsFirstPage() async {
        let fake = FakeArchive()
        fake.pages[""] = page(["a", "b"], more: true)
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        XCTAssertEqual(list.phase, .loading)
        list.show(query: "")
        await settle { list.phase == .loaded }
        XCTAssertEqual(list.threads.map(\.id), ["a", "b"])
        XCTAssertTrue(list.hasMore)
        XCTAssertEqual(fake.pageCalls.first?.query, nil)
        XCTAssertEqual(fake.pageCalls.first?.offset, 0)
    }

    func testAStaleSearchsAnswerIsDropped() async {
        let fake = FakeArchive()
        fake.gated = true
        fake.pages["old"] = page(["stale"])
        fake.pages["new"] = page(["fresh"])
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        list.show(query: "old")
        await settle { fake.pageCalls.count == 1 }
        list.show(query: "new")
        await settle { fake.pageCalls.count == 2 }
        fake.release("new")
        await settle { list.phase == .loaded }
        fake.release("old")
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(list.threads.map(\.id), ["fresh"])
        XCTAssertEqual(list.query, "new")
    }

    func testTypingSettlesBeforeItSearches() async {
        let fake = FakeArchive()
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .milliseconds(60))
        list.setQuery("a")
        list.setQuery("ab")
        list.setQuery("abc ")
        await settle { fake.pageCalls.count == 1 }
        try? await Task.sleep(for: .milliseconds(120))
        XCTAssertEqual(fake.pageCalls.map(\.query), ["abc"])
        await settle { list.phase == .loaded }
        XCTAssertEqual(list.query, "abc")
    }

    func testMoreLoadsFromTheEndAndKeepsEachThreadOnce() async {
        let fake = FakeArchive()
        fake.pages[""] = page(["a", "b"], more: true)
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        list.show(query: "")
        await settle { list.phase == .loaded }
        fake.pages[""] = page(["b", "c"])
        list.loadMore()
        await settle { !list.loadingMore }
        XCTAssertEqual(list.threads.map(\.id), ["a", "b", "c"])
        XCTAssertFalse(list.hasMore)
        XCTAssertEqual(fake.pageCalls.last?.offset, 2)
    }

    func testRestoreAndDeleteFromTheListPassTheThreadsGeneration() async {
        let fake = FakeArchive()
        fake.pages[""] = ArchivedPage(threads: [archived("a", gen: 7), archived("b", gen: 8)], hasMore: false)
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        list.show(query: "")
        await settle { list.phase == .loaded }
        let restored = await list.restore(list.threads[0])
        XCTAssertEqual(restored, .done)
        let deleted = await list.delete(list.threads[0])
        XCTAssertEqual(deleted, .done)
        XCTAssertEqual(fake.unarchived.map(\.0), ["a"])
        XCTAssertEqual(fake.unarchived.map(\.1), [7])
        XCTAssertEqual(fake.deleted.map(\.0), ["b"])
        XCTAssertEqual(fake.deleted.map(\.1), [8])
        XCTAssertTrue(list.threads.isEmpty)
        // Without a generation there's nothing to name: nothing is sent.
        let none = await list.restore(archived("c", gen: nil))
        XCTAssertEqual(none, .refused(Strings.archiveMoved))
        XCTAssertEqual(list.problem, Strings.archiveMoved)
        XCTAssertEqual(fake.unarchived.count, 1)
    }

    func testATappedTwiceRestoreGoesOnce() async {
        let fake = FakeArchive()
        fake.gatedRestore = true
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        let thread = archived("a", gen: 2)
        async let first = list.restore(thread)
        await settle { fake.unarchived.count == 1 }
        XCTAssertTrue(list.busy.contains("a"))
        let second = await list.restore(thread)
        XCTAssertEqual(second, .alreadyRunning)
        fake.releaseRestore()
        let firstOutcome = await first
        XCTAssertEqual(firstOutcome, .done)
        XCTAssertEqual(fake.unarchived.count, 1)
        XCTAssertTrue(list.busy.isEmpty)
    }

    func testAFailedPageCanBeTriedAgain() async {
        let fake = FakeArchive()
        fake.pages[""] = page(["a", "b"], more: true)
        let list = ArchivedListModel(service: fake, project: "/p", debounce: .zero)
        list.show(query: "")
        await settle { list.phase == .loaded }
        fake.pageError = .Disconnected(message: "gone")
        list.loadMore()
        await settle { list.pageError != nil }
        // What's loaded stays, and there's still more to read.
        XCTAssertEqual(list.phase, .loaded)
        XCTAssertTrue(list.hasMore)
        XCTAssertEqual(list.threads.map(\.id), ["a", "b"])
        fake.pageError = nil
        fake.pages[""] = page(["c"])
        list.loadMore()
        await settle { list.pageError == nil && !list.loadingMore }
        XCTAssertEqual(list.threads.map(\.id), ["a", "b", "c"])
        XCTAssertEqual(fake.pageCalls.last?.offset, 2)
    }

    // An archived thread, read only

    func testAnArchivedThreadOpensReadOnlyAndReadsBack() async {
        let fake = FakeArchive()
        fake.transcript = ArchivedTranscript(thread: "a", earlier: 2, items: [item(2), item(3)])
        fake.earlierPage = ArchivedTranscript(thread: "a", earlier: 0, items: [item(0), item(1)])
        let model = ArchivedThreadModel(service: fake, thread: "a", archiveGen: 5, pageSize: 2)
        XCTAssertTrue(model.readOnly)
        model.open()
        await settle { model.transcript.loaded }
        XCTAssertEqual(fake.opened.first?.1, 5)
        XCTAssertEqual(model.transcript.earlier, 2)
        XCTAssertEqual(model.transcript.boxes.map(\.id), [2, 3])
        model.loadEarlier()
        await settle { model.transcript.earlier == 0 && !model.transcript.loadingEarlier }
        model.transcript.prependSettled()
        XCTAssertEqual(fake.earlierCalls.first?.1, 5)
        XCTAssertEqual(fake.earlierCalls.first?.2, 2)
        XCTAssertEqual(model.transcript.boxes.map(\.id), [0, 1, 2, 3])
    }

    func testAStaleArchivedThreadSaysSo() async {
        final class Gone: ArchiveService {
            func archivedThreads(project: String?, query: String?, limit: UInt32?, offset: UInt32?) async throws
                -> ArchivedPage
            { ArchivedPage(threads: [], hasMore: false) }
            func openArchived(thread: String, archiveGen: UInt64, last: UInt32) async throws -> ArchivedTranscript {
                throw ClientError.Host(message: "not archived")
            }
            func earlierArchived(thread: String, archiveGen: UInt64, before: Int64, count: UInt32) async throws
                -> ArchivedTranscript
            { throw ClientError.Host(message: "not archived") }
            func archiveThread(thread: String, force: Bool) async throws -> ArchiveOutcome {
                ArchiveOutcome(archived: false, archiveGen: nil)
            }
            func unarchiveThread(thread: String, archiveGen: UInt64) async throws {
                throw ClientError.Host(message: "not archived")
            }
            func deleteArchivedThread(thread: String, archiveGen: UInt64) async throws {}
        }
        let model = ArchivedThreadModel(service: Gone(), thread: "a", archiveGen: 5)
        model.open()
        await settle { model.transcript.loaded }
        XCTAssertEqual(model.transcript.error, "not archived")
        let restored = await model.restore()
        XCTAssertFalse(restored)
        XCTAssertEqual(model.toast?.text, "not archived")
        XCTAssertFalse(model.busy)
    }

    func testAnArchivedThreadThatCouldntOpenOpensAgain() async {
        let fake = FakeArchive()
        fake.openError = .Disconnected(message: "offline")
        fake.transcript = ArchivedTranscript(thread: "a", earlier: 0, items: [item(0)])
        let model = ArchivedThreadModel(service: fake, thread: "a", archiveGen: 5)
        model.open()
        await settle { model.openFailed }
        XCTAssertEqual(model.transcript.error, "offline")
        fake.openError = nil
        model.retry()
        await settle { !model.openFailed && model.transcript.loaded && model.transcript.error == nil }
        XCTAssertEqual(model.transcript.boxes.map(\.id), [0])
        XCTAssertEqual(fake.opened.count, 2)
        // Opened: the connection coming back again reads nothing more.
        model.retry()
        XCTAssertEqual(fake.opened.count, 2)
    }

    // The read-only gate

    func testReadOnlyOffersNoAnswers() {
        func tool(permission: PermissionState? = nil, questions: [QuestionView] = [], answers: [AnswerInfo] = [])
            -> ToolView
        {
            ToolView(
                name: "Bash", summary: "ls", input: "", output: nil, permission: permission, questions: questions,
                answers: answers, images: [], imageCaptions: [], halCall: nil, preview: nil)
        }
        let question = QuestionView(question: "Which?", header: "", options: [], multiSelect: false)
        let pending = tool(permission: .pending(description: nil, canRemember: false))
        let asked = tool(questions: [question])
        let answered = tool(questions: [question], answers: [AnswerInfo(question: "Which?", answer: "A")])
        XCTAssertEqual(toolRowKind(pending, readOnly: false), .permissionCard)
        XCTAssertEqual(toolRowKind(pending, readOnly: true), .call)
        XCTAssertEqual(toolRowKind(asked, readOnly: false), .questionForm)
        XCTAssertEqual(toolRowKind(asked, readOnly: true), .questionsSettled)
        XCTAssertEqual(toolRowKind(answered, readOnly: false), .questionsSettled)
        XCTAssertEqual(toolRowKind(tool(), readOnly: true), .call)
        let model = ArchivedThreadModel(service: FakeArchive(), thread: "a", archiveGen: 1)
        XCTAssertTrue(model.readOnly)
    }

    func testRestoreAndDeleteFromTheThreadPassItsGeneration() async {
        let fake = FakeArchive()
        let model = ArchivedThreadModel(service: fake, thread: "a", archiveGen: 11)
        let restored = await model.restore()
        XCTAssertTrue(restored)
        let deleted = await model.delete()
        XCTAssertTrue(deleted)
        XCTAssertEqual(fake.unarchived.map(\.1), [11])
        XCTAssertEqual(fake.deleted.map(\.1), [11])
    }

    func testArchivedWhen() {
        let now = Date(timeIntervalSince1970: 1_000_000)
        XCTAssertEqual(archivedWhen(1_000_000 - 10, now: now), Strings.archivedJustNow)
        XCTAssertEqual(archivedWhen(1_000_000 - 7200, now: now), Strings.archivedAgo("2h"))
        XCTAssertTrue(archivedWhen(1_000_000 - 30 * 86_400, now: now).hasPrefix(Strings.archivedOn("")))
    }
}
