import Foundation
import Observation

// The Mac's archive, as the phone sees it: archived threads listed per
// project, read only, restored or deleted, and live threads archived (with
// Undo). Archived threads never join `Machine.threads`: they come a page at
// a time from the Mac, and an open one's transcript is read once, not followed.

/// The archive's calls, so the models below can be tested without a Mac.
@MainActor
protocol ArchiveService: AnyObject {
    func archivedThreads(project: String?, query: String?, limit: UInt32?, offset: UInt32?) async throws
        -> ArchivedPage
    func openArchived(thread: String, archiveGen: UInt64, last: UInt32) async throws -> ArchivedTranscript
    func earlierArchived(thread: String, archiveGen: UInt64, before: Int64, count: UInt32) async throws
        -> ArchivedTranscript
    func archiveThread(thread: String, force: Bool) async throws -> ArchiveOutcome
    func unarchiveThread(thread: String, archiveGen: UInt64) async throws
    func deleteArchivedThread(thread: String, archiveGen: UInt64) async throws
}

extension Machine: ArchiveService {
    /// Calls that may come after `dispose` (a screen still open): they fail
    /// as a lost connection does.
    private func liveArchive() throws {
        if disposed { throw ClientError.Disconnected(message: Strings.macForgotten) }
    }

    func archivedThreads(project: String?, query: String?, limit: UInt32?, offset: UInt32?) async throws
        -> ArchivedPage
    {
        try liveArchive()
        return try await client.archivedThreads(project: project, query: query, limit: limit, offset: offset)
    }

    func openArchived(thread: String, archiveGen: UInt64, last: UInt32) async throws -> ArchivedTranscript {
        try liveArchive()
        return try await client.openArchived(thread: thread, archiveGen: archiveGen, last: last)
    }

    func earlierArchived(thread: String, archiveGen: UInt64, before: Int64, count: UInt32) async throws
        -> ArchivedTranscript
    {
        try liveArchive()
        return try await client.earlierArchived(thread: thread, archiveGen: archiveGen, before: before, count: count)
    }

    func archiveThread(thread: String, force: Bool) async throws -> ArchiveOutcome {
        try liveArchive()
        return try await client.archiveThread(thread: thread, force: force)
    }

    func unarchiveThread(thread: String, archiveGen: UInt64) async throws {
        try liveArchive()
        try await client.unarchiveThread(thread: thread, archiveGen: archiveGen)
    }

    func deleteArchivedThread(thread: String, archiveGen: UInt64) async throws {
        try liveArchive()
        try await client.deleteArchivedThread(thread: thread, archiveGen: archiveGen)
    }

    /// Archive a live thread; a real archiving (not an empty thread dropped)
    /// is offered for Undo in the hub (`archiveUndo`).
    func archive(_ request: ArchiveRequest, force: Bool) async -> ArchiveAttempt {
        let attempt = await runArchive(self, thread: request.thread, force: force)
        noteArchived(attempt, request)
        return attempt
    }

    /// What an archiving did, for the hub's Undo: only a thread really in
    /// the archive can come back.
    func noteArchived(_ attempt: ArchiveAttempt, _ request: ArchiveRequest) {
        switch attempt {
        case .archived(let gen):
            archiveUndo = ArchiveUndo(
                seq: (archiveUndo?.seq ?? 0) + 1, thread: request.thread, archiveGen: gen, title: request.title,
                project: request.project)
        case .dropped:
            if archiveUndo?.thread == request.thread { archiveUndo = nil }
        case .busy, .failed:
            break
        }
    }

    /// Undo: the thread back in its project.
    func undoArchive(_ undo: ArchiveUndo) {
        if archiveUndo == undo { archiveUndo = nil }
        Task { @MainActor in
            do {
                try await unarchiveThread(thread: undo.thread, archiveGen: undo.archiveGen)
            } catch {
                tell(clientMessage(error))
            }
        }
    }
}

/// A thread just archived, offered for Undo.
struct ArchiveUndo: Equatable {
    let seq: Int
    let thread: String
    let archiveGen: UInt64
    let title: String?
    /// Its project: only that project's hub offers the Undo.
    let project: String?
}

/// A live thread the user asked to archive (a hub row's menu, or the
/// conversation's header menu).
struct ArchiveRequest: Identifiable, Equatable {
    let thread: String
    let title: String?
    let project: String?

    var id: String { thread }
}

/// How archiving a live thread went.
enum ArchiveAttempt: Equatable {
    /// In the archive at `gen` (what Undo passes back).
    case archived(gen: UInt64)
    /// An untouched empty thread, dropped rather than archived: no Undo.
    case dropped
    /// It's running or waiting on the user: ask before stopping it.
    case busy
    case failed(String)
}

/// Whether `error` is the Mac refusing to archive a busy thread unasked.
func isArchiveBusy(_ error: Error) -> Bool {
    if case ClientError.Host(let message) = error { return message == archiveBusyError() }
    return false
}

/// Archive `thread` through `service`, and say how it went.
@MainActor
func runArchive(_ service: ArchiveService, thread: String, force: Bool) async -> ArchiveAttempt {
    do {
        let outcome = try await service.archiveThread(thread: thread, force: force)
        if outcome.archived, let gen = outcome.archiveGen { return .archived(gen: gen) }
        return .dropped
    } catch {
        if !force && isArchiveBusy(error) { return .busy }
        return .failed(clientMessage(error))
    }
}

/// The archived threads of one project, as its hub's Archived view lists
/// them: a page at a time, searched (the query settles first), loaded again
/// when the Mac's archive changes. A load that's been overtaken (a newer
/// query, a refresh) is dropped when it answers.
@MainActor
@Observable
final class ArchivedListModel {
    enum Phase: Equatable {
        case loading
        case loaded
        case failed(String)
    }

    private(set) var threads: [ThreadInfo] = []
    private(set) var hasMore = false
    private(set) var phase: Phase = .loading
    private(set) var loadingMore = false
    /// Why the next page didn't load: the end of the list offers to try again.
    private(set) var pageError: String?
    /// The query the list shows the results of.
    private(set) var query = ""
    /// The thread whose Delete the user is asked to confirm.
    var deleting: ThreadInfo?
    /// A Restore or Delete the Mac refused, to show.
    var problem: String?
    /// Threads being restored or deleted: their buttons wait.
    private(set) var busy: Set<String> = []

    @ObservationIgnored let project: String
    @ObservationIgnored private let service: ArchiveService
    @ObservationIgnored private let debounce: Duration
    @ObservationIgnored let pageSize: UInt32
    /// Goes up with every new load: answers to older ones are dropped.
    @ObservationIgnored private(set) var generation = 0
    @ObservationIgnored private var pendingQuery: String?
    @ObservationIgnored private var settling: Task<Void, Never>?
    @ObservationIgnored private var loading: Task<Void, Never>?
    @ObservationIgnored private var loadingPage: Task<Void, Never>?

    init(service: ArchiveService, project: String, debounce: Duration = .milliseconds(250), pageSize: UInt32 = 50) {
        self.service = service
        self.project = project
        self.debounce = debounce
        self.pageSize = pageSize
    }

    /// The search field changed: load once it settles.
    func setQuery(_ text: String) {
        let next = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard next != (pendingQuery ?? query) else { return }
        pendingQuery = next
        settling?.cancel()
        let wait = debounce
        settling = Task { [weak self] in
            if wait > .zero {
                try? await Task.sleep(for: wait)
                if Task.isCancelled { return }
            }
            guard let self, let pending = self.pendingQuery else { return }
            self.pendingQuery = nil
            self.query = pending
            self.reload()
        }
    }

    /// The list came on screen searching for `text`: load it now.
    func show(query text: String) {
        settling?.cancel()
        pendingQuery = nil
        query = text.trimmingCharacters(in: .whitespacesAndNewlines)
        reload()
    }

    /// Load the first page again (the archive changed, or Retry).
    func reload() {
        generation += 1
        let gen = generation
        loading?.cancel()
        loadingPage?.cancel()
        loadingMore = false
        pageError = nil
        if threads.isEmpty || phase != .loaded { phase = .loading }
        let (service, project, query, limit) = (service, project, query, pageSize)
        loading = Task { [weak self] in
            do {
                let page = try await service.archivedThreads(
                    project: project, query: query.isEmpty ? nil : query, limit: limit, offset: 0)
                guard let self, gen == self.generation else { return }
                self.threads = page.threads
                self.hasMore = page.hasMore
                self.phase = .loaded
            } catch {
                guard let self, gen == self.generation, !Task.isCancelled else { return }
                self.phase = .failed(clientMessage(error))
            }
        }
    }

    /// Near the end of the list (or its Retry): the next page, if there's one.
    func loadMore() {
        guard hasMore, !loadingMore, phase == .loaded else { return }
        loadingMore = true
        pageError = nil
        let gen = generation
        let offset = UInt32(clamping: threads.count)
        let (service, project, query, limit) = (service, project, query, pageSize)
        loadingPage = Task { [weak self] in
            do {
                let page = try await service.archivedThreads(
                    project: project, query: query.isEmpty ? nil : query, limit: limit, offset: offset)
                guard let self, gen == self.generation else { return }
                let known = Set(self.threads.map(\.id))
                self.threads += page.threads.filter { !known.contains($0.id) }
                self.hasMore = page.hasMore
                self.loadingMore = false
            } catch {
                guard let self, gen == self.generation, !Task.isCancelled else { return }
                // What's loaded stays; the end of the list offers to try this page again.
                self.loadingMore = false
                self.pageError = clientMessage(error)
            }
        }
    }

    /// How a Restore or Delete from the list went.
    enum Outcome: Equatable {
        /// The Mac did it: the thread left this list.
        case done
        /// The Mac (or a missing generation) refused it: `problem` says why.
        case refused(String)
        /// One for that thread is already on its way: nothing was sent.
        case alreadyRunning
    }

    /// Restore `thread` to its project; it leaves this list. Once at a time per thread.
    @discardableResult
    func restore(_ thread: ThreadInfo) async -> Outcome {
        await act(thread) { [service] gen in try await service.unarchiveThread(thread: thread.id, archiveGen: gen) }
    }

    /// Delete `thread` for good (asked first: `deleting`); it leaves this list.
    @discardableResult
    func delete(_ thread: ThreadInfo) async -> Outcome {
        await act(thread) { [service] gen in
            try await service.deleteArchivedThread(thread: thread.id, archiveGen: gen)
        }
    }

    private func act(_ thread: ThreadInfo, _ call: @escaping (UInt64) async throws -> Void) async -> Outcome {
        guard !busy.contains(thread.id) else { return .alreadyRunning }
        guard let gen = thread.archiveGen else {
            problem = Strings.archiveMoved
            return .refused(Strings.archiveMoved)
        }
        busy.insert(thread.id)
        defer { busy.remove(thread.id) }
        do {
            try await call(gen)
            remove(thread.id)
            return .done
        } catch {
            let why = archiveErrorMessage(error)
            problem = why
            return .refused(why)
        }
    }

    private func remove(_ id: String) {
        threads.removeAll { $0.id == id }
    }

    /// The list is gone: nothing more to load.
    func close() {
        settling?.cancel()
        loading?.cancel()
        loadingPage?.cancel()
        generation += 1
    }
}

/// An archived thread opened read only: its transcript is read from the
/// Mac at its archiving (`archiveGen`), a page at a time going back, never
/// followed. Restore puts it back in its project; Delete removes it for good.
@MainActor
@Observable
final class ArchivedThreadModel: TranscriptSource {
    let thread: String
    let archiveGen: UInt64
    let transcript: TranscriptState
    /// Restore or Delete is on its way: the buttons wait.
    private(set) var busy = false
    var toast: Toast?
    var failures: Int { 0 }
    var stoppedTurnEnd: Int64? { nil }
    var readOnly: Bool { true }
    @ObservationIgnored let place = HeldPlace()
    @ObservationIgnored private let service: ArchiveService
    @ObservationIgnored private let pageSize: UInt32
    @ObservationIgnored private var items: [ItemView] = []
    @ObservationIgnored private var earlier: Int64 = 0
    @ObservationIgnored private var loadingEarlier = false
    @ObservationIgnored private var loaded = false
    @ObservationIgnored private var error: String?
    @ObservationIgnored private var opening: Task<Void, Never>?
    @ObservationIgnored private var reading: Task<Void, Never>?

    init(service: ArchiveService, thread: String, archiveGen: UInt64, pageSize: UInt32 = 60) {
        self.service = service
        self.thread = thread
        self.archiveGen = archiveGen
        self.pageSize = pageSize
        transcript = TranscriptState(thread: thread)
    }

    /// It couldn't be read (disconnected, or gone since): Retry, or the
    /// connection coming back, reads it again.
    private(set) var openFailed = false

    /// Read its last items again after a failed open.
    func retry() {
        guard openFailed else { return }
        opening = nil
        openFailed = false
        loaded = false
        error = nil
        publish()
        open()
    }

    /// Read its last items.
    func open() {
        guard opening == nil else { return }
        let (service, thread, gen, last) = (service, thread, archiveGen, pageSize)
        opening = Task { [weak self] in
            do {
                let page = try await service.openArchived(thread: thread, archiveGen: gen, last: last)
                guard let self, !Task.isCancelled else { return }
                self.items = page.items
                self.earlier = page.earlier
                self.loaded = true
                self.error = nil
            } catch {
                guard let self, !Task.isCancelled else { return }
                self.loaded = true
                self.error = archiveErrorMessage(error)
                self.openFailed = true
            }
            self?.publish()
        }
    }

    func loadEarlier() {
        guard earlier > 0, !loadingEarlier, let first = items.first, reading == nil else { return }
        loadingEarlier = true
        publish()
        let (service, thread, gen, count) = (service, thread, archiveGen, pageSize)
        reading = Task { [weak self] in
            do {
                let page = try await service.earlierArchived(
                    thread: thread, archiveGen: gen, before: first.id, count: count)
                guard let self, !Task.isCancelled else { return }
                let known = Set(self.items.map(\.id))
                self.items = page.items.filter { !known.contains($0.id) } + self.items
                self.earlier = page.earlier
            } catch {
                guard let self, !Task.isCancelled else { return }
                self.say(archiveErrorMessage(error))
            }
            guard let self else { return }
            self.loadingEarlier = false
            self.reading = nil
            self.publish()
        }
    }

    func refreshStopped() {}
    func answerPermission(item: Int64, allow: Bool, remember: Bool) {}
    func answerQuestion(item: Int64, answers: [AnswerInfo]) {}

    /// Put it back in its project. True once the Mac did.
    func restore() async -> Bool {
        await act { [self] in try await service.unarchiveThread(thread: thread, archiveGen: archiveGen) }
    }

    /// Delete it for good. True once the Mac did.
    func delete() async -> Bool {
        await act { [self] in try await service.deleteArchivedThread(thread: thread, archiveGen: archiveGen) }
    }

    private func act(_ call: @escaping @MainActor () async throws -> Void) async -> Bool {
        guard !busy else { return false }
        busy = true
        defer { busy = false }
        do {
            try await call()
            return true
        } catch {
            say(archiveErrorMessage(error))
            return false
        }
    }

    func say(_ text: String) {
        guard !text.isEmpty else { return }
        toast = Toast(seq: (toast?.seq ?? 0) + 1, text: text)
    }

    func close() {
        opening?.cancel()
        reading?.cancel()
    }

    /// Hand what's read to the transcript, whole: it keeps the boxes of
    /// items it already has.
    private func publish() {
        transcript.apply(
            TranscriptPatch(
                thread: thread, reset: true, earlier: earlier, len: earlier + Int64(items.count), items: items,
                loaded: loaded, loadingEarlier: loadingEarlier, error: error))
    }
}

/// What a failed archive call says: the Mac's reason, or that the thread
/// was restored or deleted since it was listed.
func archiveErrorMessage(_ error: Error) -> String {
    let message = clientMessage(error)
    return message.isEmpty ? Strings.archiveMoved : message
}
