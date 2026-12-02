import Foundation
import Observation

/// A new thread typed but not started yet, with the choices made for it.
struct NewThreadDraft: Equatable {
    var id: String
    var hostId: String
    var project: String
    var text: String
    var model: String?
    var effort: String?
    /// A `PermissionMode`'s name (`permissionModeName`).
    var mode: String?
    var newWorktree: Bool?
    /// Unix milliseconds.
    var updatedAt: Int64
}

struct ThreadDraftKey: Hashable {
    let hostId: String
    let threadId: String
}

/// What the user typed and hasn't sent, across thread switches and
/// restarts (Android's `DraftStore`, same keys): a thread's composer text,
/// and whole new threads (the prompt and its model, effort, mode and
/// worktree choice).
///
/// `save` writes one key (nil removes it): the app's defaults, or a
/// dictionary in tests. A new-thread draft deleted (by Start or Discard)
/// stays deleted for this run: a screen closing after it flushes the text it
/// still holds, and that mustn't bring it back. Likewise an unpaired Mac's
/// drafts aren't saved again until it's paired again.
@MainActor
@Observable
final class DraftStore {
    private(set) var threads: [ThreadDraftKey: String]
    private(set) var newThreads: [String: NewThreadDraft]
    @ObservationIgnored private let save: (String, String?) -> Void
    @ObservationIgnored private var deleted = Set<String>()
    /// What `deleteNewThreadDraft` took, by id, for a start that fails to bring back.
    @ObservationIgnored private var taken: [String: NewThreadDraft] = [:]
    /// Macs unpaired: nothing is saved for them.
    @ObservationIgnored private var forgotten = Set<String>()

    init(values: [String: String], save: @escaping (String, String?) -> Void) {
        (threads, newThreads) = Self.parse(values)
        self.save = save
    }

    /// The app's: a defaults suite of its own.
    static let shared: DraftStore = {
        let defaults = UserDefaults(suiteName: "drafts") ?? .standard
        let values = defaults.dictionaryRepresentation().compactMapValues { $0 as? String }
            .filter { key, _ in key.hasPrefix(threadPrefix) || key.hasPrefix(newPrefix) }
        return DraftStore(values: values) { key, value in
            if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        }
    }()

    func threadDraft(hostId: String, threadId: String) -> String? {
        threads[ThreadDraftKey(hostId: hostId, threadId: threadId)]
    }

    /// Save `text` as the thread's draft; blank text removes it.
    func setThreadDraft(hostId: String, threadId: String, text: String) {
        let key = ThreadDraftKey(hostId: hostId, threadId: threadId)
        let value = text.isBlank || forgotten.contains(hostId) ? nil : text
        guard threads[key] != value else { return }
        threads[key] = value
        save(Self.threadKey(key), value)
    }

    func clearThreadDraft(hostId: String, threadId: String) {
        setThreadDraft(hostId: hostId, threadId: threadId, text: "")
    }

    /// Append a returned send's text onto a closed thread's persisted draft, in order.
    func appendReturnedThreadDraft(hostId: String, threadId: String, text: String) {
        guard !text.isBlank else { return }
        let existing = threadDraft(hostId: hostId, threadId: threadId) ?? ""
        setThreadDraft(hostId: hostId, threadId: threadId, text: appendReturned(existing, text))
    }

    func newThreadDraft(_ id: String) -> NewThreadDraft? { newThreads[id] }

    /// `project`'s new-thread drafts on `hostId`, newest first.
    func newThreadDrafts(hostId: String, project: String) -> [NewThreadDraft] {
        newThreads.values.filter { $0.hostId == hostId && $0.project == project }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    /// Save a new-thread draft; one with blank text is removed instead.
    /// Ignored once `deleteNewThreadDraft` took it, unless `revive` (a start
    /// that failed).
    func setNewThreadDraft(_ draft: NewThreadDraft, revive: Bool = false) {
        guard !forgotten.contains(draft.hostId) else { return }
        if revive {
            deleted.remove(draft.id)
        } else if deleted.contains(draft.id) {
            return
        }
        if draft.text.isBlank { return removeNewThread(draft.id) }
        guard newThreads[draft.id] != draft else { return }
        newThreads[draft.id] = draft
        save(Self.newKey(draft.id), encodeNewThreadDraft(draft))
    }

    /// Started or discarded: gone, and not saved again by a closing screen.
    /// Gives what it was.
    @discardableResult
    func deleteNewThreadDraft(_ id: String) -> NewThreadDraft? {
        deleted.insert(id)
        let removed = newThreads[id]
        if let removed { taken[id] = removed }
        removeNewThread(id)
        return removed
    }

    /// Draft `id` started a thread: nothing is kept to bring it back.
    func startedNewThread(_ id: String) {
        taken[id] = nil
    }

    /// A start that failed gave its prompt back: draft `id` is listed again
    /// with `text` and the choices it had, unless it already is. False when
    /// it isn't known (never saved, or from before a restart).
    @discardableResult
    func reviveNewThreadDraft(id: String, text: String) -> Bool {
        if newThreads[id] != nil { return true }
        guard var was = taken[id] else { return false }
        was.text = text
        was.updatedAt = nowMillis()
        setNewThreadDraft(was, revive: true)
        return true
    }

    /// An unpaired Mac: its drafts go, and nothing is saved for it until
    /// it's paired again.
    func forgetHost(_ hostId: String) {
        removeHosts { $0 == hostId }
        forgotten.insert(hostId)
    }

    /// Forget the drafts of Macs no longer paired; those that are may save again.
    func retainHosts(_ hostIds: Set<String>) {
        forgotten.subtract(hostIds)
        removeHosts { !hostIds.contains($0) }
    }

    private func removeHosts(_ gone: (String) -> Bool) {
        for key in threads.keys where gone(key.hostId) {
            setThreadDraft(hostId: key.hostId, threadId: key.threadId, text: "")
        }
        for draft in newThreads.values where gone(draft.hostId) { removeNewThread(draft.id) }
        taken = taken.filter { !gone($0.value.hostId) }
    }

    private func removeNewThread(_ id: String) {
        guard newThreads[id] != nil else { return }
        newThreads[id] = nil
        save(Self.newKey(id), nil)
    }

    private static let threadPrefix = "t:"
    private static let newPrefix = "n:"

    private static func threadKey(_ key: ThreadDraftKey) -> String {
        "\(threadPrefix)\(formEncode(key.hostId)):\(formEncode(key.threadId))"
    }

    private static func newKey(_ id: String) -> String { newPrefix + formEncode(id) }

    /// Saved values back into drafts; a key that doesn't read is skipped.
    static func parse(_ values: [String: String]) -> ([ThreadDraftKey: String], [String: NewThreadDraft]) {
        var threads: [ThreadDraftKey: String] = [:]
        var newThreads: [String: NewThreadDraft] = [:]
        for (key, value) in values {
            if key.hasPrefix(threadPrefix) {
                let parts = key.dropFirst(threadPrefix.count).split(separator: ":", omittingEmptySubsequences: false)
                guard parts.count == 2, !value.isBlank,
                    let host = formDecode(String(parts[0])), let thread = formDecode(String(parts[1]))
                else { continue }
                threads[ThreadDraftKey(hostId: host, threadId: thread)] = value
            } else if key.hasPrefix(newPrefix), let draft = decodeNewThreadDraft(value) {
                newThreads[draft.id] = draft
            }
        }
        return (threads, newThreads)
    }
}

func nowMillis() -> Int64 { Int64(Date().timeIntervalSince1970 * 1000) }

extension String {
    /// Empty or only whitespace, as Kotlin's `isBlank`.
    var isBlank: Bool { allSatisfy(\.isWhitespace) }
}

/// As Java's `URLEncoder` (form encoding), so keys and values read the same
/// as Android's.
func formEncode(_ s: String) -> String {
    var allowed = CharacterSet.alphanumerics.intersection(.init(charactersIn: Unicode.Scalar(0)...Unicode.Scalar(127)))
    allowed.insert(charactersIn: ".-*_ ")
    let encoded = s.addingPercentEncoding(withAllowedCharacters: allowed) ?? s
    return encoded.replacingOccurrences(of: " ", with: "+")
}

/// As Java's `URLDecoder`; nil when it doesn't decode.
func formDecode(_ s: String) -> String? {
    s.replacingOccurrences(of: "+", with: " ").removingPercentEncoding
}

/// A new-thread draft as `field=value&…`, each value form-encoded; absent
/// fields are left out.
func encodeNewThreadDraft(_ d: NewThreadDraft) -> String {
    var fields: [(String, String)] = [("v", "1"), ("id", d.id), ("host", d.hostId), ("project", d.project), ("text", d.text)]
    if let model = d.model { fields.append(("model", model)) }
    if let effort = d.effort { fields.append(("effort", effort)) }
    if let mode = d.mode { fields.append(("mode", mode)) }
    if let worktree = d.newWorktree { fields.append(("worktree", worktree ? "true" : "false")) }
    fields.append(("at", String(d.updatedAt)))
    return fields.map { "\($0.0)=\(formEncode($0.1))" }.joined(separator: "&")
}

/// `encodeNewThreadDraft` read back, or nil when it's damaged or missing
/// what's needed.
func decodeNewThreadDraft(_ s: String) -> NewThreadDraft? {
    var fields: [String: String] = [:]
    for part in s.split(separator: "&", omittingEmptySubsequences: false) {
        guard let eq = part.firstIndex(of: "="), eq > part.startIndex,
            let value = formDecode(String(part[part.index(after: eq)...]))
        else { return nil }
        fields[String(part[..<eq])] = value
    }
    guard let id = fields["id"], !id.isEmpty, let host = fields["host"], !host.isEmpty,
        let project = fields["project"], let text = fields["text"]
    else { return nil }
    let worktree: Bool? =
        switch fields["worktree"] {
        case "true": true
        case "false": false
        default: nil
        }
    return NewThreadDraft(
        id: id, hostId: host, project: project, text: text, model: fields["model"], effort: fields["effort"],
        mode: fields["mode"], newWorktree: worktree, updatedAt: fields["at"].flatMap { Int64($0) } ?? 0)
}

/// Append a returned send onto an existing saved draft for a closed thread,
/// preserving send/cancel order.
func appendReturned(_ existing: String, _ returned: String) -> String {
    if returned.isBlank { return existing }
    if existing.isBlank { return returned }
    return "\(existing)\n\(returned)"
}

/// `now` with a returned prompt put back: just it when `now` is blank or
/// already the same, else both.
func mergeReturned(_ now: String, _ returned: String) -> String {
    if now.isBlank { return returned }
    if returned.isBlank || now.trimmingCharacters(in: .whitespacesAndNewlines)
        == returned.trimmingCharacters(in: .whitespacesAndNewlines)
    {
        return now
    }
    return "\(returned)\n\(now)"
}
