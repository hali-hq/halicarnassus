import Foundation
import UIKit

/// A message or new thread sent but not yet answered: waiting for the
/// connection, or on its way. `op` takes it back while it waits.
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
func draftKey(_ thread: String) -> String { "thread:\(thread)" }

/// The key a new thread's returned prompt goes by: its draft's id.
func newThreadDraftKey(_ draftId: String) -> String { newThreadDraftPrefix + draftId }

/// The draft id a `newThreadDraftKey` is for, or nil for another kind of key.
func newThreadDraftId(_ key: String) -> String? {
    key.hasPrefix(newThreadDraftPrefix) ? String(key.dropFirst(newThreadDraftPrefix.count)) : nil
}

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
        let state = transcripts[thread] ?? TranscriptState(thread: thread)
        transcripts[thread] = state
        state.viewers += 1
        if state.viewers == 1 && !disposed { client.openThread(thread: thread) }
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
            mode: options.mode, op: op)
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
                returnedDrafts[draft] = ReturnedDraft(text: pending.text, warning: warning)
                returnedSeq += 1
                owner?.draftReturned(self, key: draft)
                if case ClientError.Cancelled = error {} else { tell(clientMessage(error)) }
                throw error
            }
        }
    }

    /// Take back a message or new thread still waiting for the connection.
    func cancel(_ pending: PendingSend) {
        do {
            try live()
            try client.cancelHeld(op: pending.op)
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
    func setModel(thread: String, model: String, effort: String?) async throws {
        try live()
        try await client.setModel(thread: thread, model: model, effort: effort)
    }

    func setEffort(thread: String, effort: String) async throws {
        try live()
        try await client.setEffort(thread: thread, effort: effort)
    }

    func answerPermission(thread: String, item: Int64, allow: Bool, remember: Bool) async throws {
        try live()
        try await client.answerPermission(thread: thread, item: item, allow: allow, remember: remember)
    }

    func answerQuestion(thread: String, item: Int64, answers: [AnswerInfo]) async throws {
        try live()
        try await client.answerQuestion(thread: thread, item: item, answers: answers)
    }

    func image(_ ref: String) async throws -> ImageData {
        try live()
        return try await client.image(image: ref)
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
