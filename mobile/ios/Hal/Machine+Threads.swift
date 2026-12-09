import Foundation
import UIKit

/// A message or new thread sent but not yet answered: waiting for the
/// connection, or on its way. `op` takes it back while the core holds it unsent.
struct PendingSend: Identifiable, Equatable {
    let op: String
    /// The thread it's for; nil for a new thread.
    let thread: String?
    /// The new thread's project; nil for a message.
    let project: String?
    let text: String

    var id: String { op }
}

/// A send's text, back as a draft. `warning`: it may have been sent anyway
/// (it went out, then its answer was lost), to show above the composer.
struct ReturnedDraft: Equatable {
    let text: String
    let warning: String?
}

/// Something a Mac says that belongs to no screen in particular, once.
struct MachineNotice: Equatable {
    let seq: Int
    let text: String
}

/// The key a thread's returned draft goes by.
func draftKey(_ thread: String) -> String { threadDraftPrefix + thread }

/// The thread id a `draftKey` is for, or nil for another kind of key.
func threadDraftId(_ key: String) -> String? {
    key.hasPrefix(threadDraftPrefix) ? String(key.dropFirst(threadDraftPrefix.count)) : nil
}

/// The key a new thread's returned prompt goes by: its draft's id.
func newThreadDraftKey(_ draftId: String) -> String { newThreadDraftPrefix + draftId }

/// The draft id a `newThreadDraftKey` is for, or nil for another kind of key.
func newThreadDraftId(_ key: String) -> String? {
    key.hasPrefix(newThreadDraftPrefix) ? String(key.dropFirst(newThreadDraftPrefix.count)) : nil
}

private let threadDraftPrefix = "thread:"
private let newThreadDraftPrefix = "new:"

/// A random id for one send or new thread (`HalClient.cancelHeld`).
func newOp() -> String { UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased() }

/// What a failed call says, for the user.
func clientMessage(_ error: Error) -> String {
    guard let error = error as? ClientError else { return error.localizedDescription }
    switch error {
    case .NotConnected(let message), .Disconnected(let message), .Host(let message),
        .Unexpected(let message), .Cancelled(let message), .AlreadySent(let message),
        .Expired(let message), .TooManyWaiting(let message), .Unconfirmed(let message):
        return message
    }
}

/// The longest side a photo is shrunk to before it goes to the Mac.
let maxPhotoSide: CGFloat = 2048

/// A thread's conversation, messages and new threads: Android's `Machine`'s
/// thread half. On the main actor.
extension Machine {
    /// Calls that may come after `dispose` (a screen still open): they fail
    /// as a lost connection does.
    private func live() throws {
        if disposed { throw ClientError.Disconnected(message: Strings.macForgotten) }
    }

    // Threads

    /// Follow a thread's transcript until `closeThread`.
    func openThread(_ thread: String) -> TranscriptState {
        let state = transcripts[thread] ?? newTranscript(thread)
        transcripts[thread] = state
        state.viewers += 1
        if state.viewers == 1 && !disposed { client.openThread(thread: thread) }
        return state
    }

    private func newTranscript(_ thread: String) -> TranscriptState {
        let state = TranscriptState(thread: thread)
        state.supportsDetail = supportsDetail
        state.fetchDetail = { [weak self] item, part in
            guard let self, !self.disposed else { return }
            self.client.requestDetail(thread: thread, item: item, part: part)
        }
        return state
    }

    func closeThread(_ thread: String) {
        guard let state = transcripts[thread] else { return }
        state.viewers -= 1
        if state.viewers <= 0 {
            transcripts[thread] = nil
            if !disposed { client.closeThread(thread: thread) }
        }
    }

    func loadEarlier(_ thread: String) {
        guard !disposed else { return }
        client.loadEarlier(thread: thread)
    }

    /// The models a new thread in `cwd` can use; its project's default is marked.
    func models(cwd: String?) async throws -> [ModelInfo] {
        try live()
        return try await client.models(cwd: cwd)
    }

    // Messages and new threads

    /// Send a message (it waits for the connection if there's none).
    func send(thread: String, text: String, images: [String], queue: Bool) {
        let pending = PendingSend(op: newOp(), thread: thread, project: nil, text: text)
        let client = client
        _ = hold(pending, draft: draftKey(thread)) {
            try await client.send(thread: thread, text: text, images: images, queue: queue, op: pending.op)
        }
    }

    /// Start a thread (it waits for the connection if there's none); gives its
    /// id. If it doesn't start, its prompt comes back under
    /// `newThreadDraftKey(draftId)`.
    func newThread(_ options: NewThreadOptions, draftId: String) -> Task<String, Error> {
        let op = newOp()
        let pending = PendingSend(op: op, thread: nil, project: options.cwd, text: options.prompt)
        let sent = NewThreadOptions(
            cwd: options.cwd, prompt: options.prompt, images: options.images, worktree: options.worktree,
            newWorktree: options.newWorktree, model: options.model, effort: options.effort,
            mode: options.mode, op: op, projectless: options.projectless)
        let client = client
        return hold(pending, draft: newThreadDraftKey(draftId)) { try await client.newThread(options: sent) }
    }

    private func hold<T: Sendable>(
        _ pending: PendingSend, draft: String, _ call: @escaping @Sendable () async throws -> T
    ) -> Task<T, Error> {
        self.pending.append(pending)
        return Task { @MainActor in
            defer { self.pending.removeAll { $0.op == pending.op } }
            do {
                try live()
                return try await call()
            } catch {
                // Not sent: the text goes back where it was written. It went
                // out once and may have run: the screen says so.
                var warning: String?
                if case ClientError.Unconfirmed(let message) = error { warning = message }
                recordReturnedDraft(key: draft, text: pending.text, warning: warning)
                if case ClientError.Cancelled = error {} else { tell(clientMessage(error)) }
                throw error
            }
        }
    }

    /// Update `heldOps` from `Changes.held` (`nil` = no change, `[]` = clear).
    func applyHeldOps(_ held: [HeldOp]?) {
        guard let held else { return }
        var next: [String: Bool] = [:]
        for item in held { next[item.op] = item.sent }
        heldOps = next
    }

    /// Whether the core currently reports `item` as held locally and not yet sent.
    func canCancel(_ item: PendingSend) -> Bool {
        heldOps[item.op] == false
    }

    /// Register an open `ThreadModel` to receive returned sends directly.
    func registerDraftReceiver(for thread: String, _ receiver: @escaping () -> Bool) {
        openDraftReceivers[thread] = receiver
    }

    func unregisterDraftReceiver(for thread: String) {
        openDraftReceivers[thread] = nil
    }

    /// Deliver a returned draft to an open `ThreadModel` if one is still alive.
    func deliverReturnedDraft(to thread: String) -> Bool {
        guard let receiver = openDraftReceivers[thread] else { return false }
        if receiver() { return true }
        openDraftReceivers[thread] = nil
        return false
    }

    /// Store a returned send's text (appending to any earlier unconsumed return
    /// in order) and notify `owner`.
    func recordReturnedDraft(key: String, text: String, warning: String?) {
        if let existing = returnedDrafts[key] {
            returnedDrafts[key] = ReturnedDraft(
                text: appendReturned(existing.text, text),
                warning: warning ?? existing.warning)
        } else {
            returnedDrafts[key] = ReturnedDraft(text: text, warning: warning)
        }
        returnedSeq += 1
        owner?.draftReturned(self, key: key)
    }

    /// Take back a message or new thread still waiting for the connection.
    func cancel(_ pending: PendingSend) {
        do {
            try live()
            try client.cancelHeld(op: pending.op)
        } catch let error as ClientError {
            if case .AlreadySent = error, self.pending.contains(where: { $0.op == pending.op }) {
                // Reconnected and sent between render and tap: keep the draft
                // untouched and show it as sent until the next snapshot.
                heldOps[pending.op] = true
            }
            tell(clientMessage(error))
        } catch {
            tell(clientMessage(error))
        }
    }

    /// The text of a failed or cancelled send for this draft, once.
    func takeDraft(_ key: String) -> ReturnedDraft? {
        returnedDrafts.removeValue(forKey: key)
    }

    /// Say `text` on whichever screen shows this Mac's notices.
    func tell(_ text: String) {
        guard !text.isEmpty else { return }
        notice = MachineNotice(seq: (notice?.seq ?? 0) + 1, text: text)
    }

    func stop(thread: String) async throws {
        try live()
        try await client.stop(thread: thread)
    }

    /// Cancel a queued message in a thread's outbox on the Mac.
    func unqueue(thread: String, id: Int64) async throws {
        try live()
        try await client.unqueue(thread: thread, id: id)
    }

    /// Switch a thread's model (a `ModelInfo.value` for its folder), and its effort with it.
    /// `handover`: the user agreed to hand a started thread to another provider
    /// (see `needsHandover`); without it the Mac refuses such a switch.
    /// `account`: move it to that Claude account too.
    func setModel(
        thread: String, model: String, effort: String?, handover: Bool = false, account: String? = nil
    ) async throws {
        try live()
        try await client.setModel(thread: thread, model: model, effort: effort, handover: handover, account: account)
    }

    func setEffort(thread: String, effort: String) async throws {
        try live()
        try await client.setEffort(thread: thread, effort: effort)
    }

    /// A folder-gone notice's choice: its own folder makes the worktree again.
    func moveThreadToFolder(thread: String, folder: String) async throws {
        try live()
        try await client.moveThreadToFolder(thread: thread, folder: folder)
    }

    func answerPermission(thread: String, item: Int64, allow: Bool, remember: Bool) async throws {
        try live()
        try await client.answerPermission(thread: thread, item: item, allow: allow, remember: remember)
    }

    func answerQuestion(thread: String, item: Int64, answers: [AnswerInfo]) async throws {
        try live()
        try await client.answerQuestion(thread: thread, item: item, answers: answers)
    }

    /// The value goes only in this request; nil declines.
    func answerSecret(thread: String, id: String, value: String?) async throws {
        try live()
        try await client.answerSecret(thread: thread, id: id, value: value)
    }

    /// `maxPx`: the longest side wanted, for a thumbnail; nil for the
    /// picture as it is.
    func image(_ ref: String, maxPx: UInt32? = nil) async throws -> ImageData {
        try live()
        return try await client.image(image: ref, maxPx: maxPx)
    }

    /// Shrink a picked photo to a sensible size, as JPEG, and hand it to the
    /// Mac; gives its ref. Without the library's access there's no file
    /// name to keep: it goes as `photo.jpg`, as from Android's picker
    /// without one.
    func uploadPhoto(_ data: Data) async throws -> String {
        try live()
        let jpeg = try await Task.detached(priority: .userInitiated) { () throws -> Data in
            guard let jpeg = shrunkJpeg(data) else { throw PhotoError.unreadable }
            return jpeg
        }.value
        return try await client.upload(name: "photo.jpg", mediaType: "image/jpeg", bytes: jpeg)
    }
}

/// Route a returned draft: new-thread drafts revive in `drafts`; open threads
/// merge into their active composer once; closed threads append and persist
/// immediately into `drafts` (in order) so multiple cancellations or an app
/// restart never lose text.
@MainActor
func handleReturnedDraft(machine: Machine, key: String, drafts: DraftStore) {
    if let id = newThreadDraftId(key) {
        guard let returned = machine.takeDraft(key) else { return }
        drafts.reviveNewThreadDraft(id: id, text: returned.text)
        return
    }
    guard let threadId = threadDraftId(key) else { return }
    if machine.deliverReturnedDraft(to: threadId) { return }
    guard let returned = machine.takeDraft(key) else { return }
    drafts.appendReturnedThreadDraft(hostId: machine.hostId, threadId: threadId, text: returned.text)
    if let warning = returned.warning {
        // Keep any unconfirmed warning for this run without duplicating text.
        machine.returnedDrafts[key] = ReturnedDraft(text: "", warning: warning)
    }
}

enum PhotoError: LocalizedError {
    case unreadable

    var errorDescription: String? { Strings.photoUnreadable }
}

/// `data` (any image iOS reads) as a JPEG no longer than `maxPhotoSide`,
/// upright, decoded straight to that size.
func shrunkJpeg(_ data: Data) -> Data? {
    guard let image = downsample(data, maxPixels: maxPhotoSide)?.image else { return nil }
    return UIImage(cgImage: image).jpegData(compressionQuality: 0.85)
}
