import Foundation

// Back-to-back tool calls fold into one row as they arrive, as the Mac's
// `plugins/conversation/src/groups.rs` and Android's `ToolGroups.kt` do:
// - A group is a run of at least `minToolGroupCalls` tool calls and their
//   adjacent thoughts (or empty assistant blocks). A message, question card,
//   preview card, notice or turn boundary ends it.
// - Groups start folded, even while calls run or after one fails. A pending
//   approval starts its group open, so its controls show.
// - Tapping the header overrides that for the life of the group, keyed by
//   its first item's id, so an opened group stays open as it grows.

let minToolGroupCalls = 2

/// A group's most pressing call decides its status.
enum ToolCallStatus: Int, Comparable {
    case ok, running, failed, pending

    static func < (a: Self, b: Self) -> Bool { a.rawValue < b.rawValue }
}

/// What a transcript item is, as far as grouping goes.
enum GroupItemKind: Equatable {
    case call(ToolCallStatus)
    /// Thinking with no text, or empty assistant text: part of a group it falls in.
    case quiet
    /// Thinking with text: part of a group as `quiet` is, and counted in its header.
    case thought
    /// Anything else (text, a user message, a question card, a turn end): ends a group.
    case other
}

/// A run of calls and quiet items, thoughts at either end included.
struct ToolGroup: Equatable {
    /// Its items' indices.
    let items: ClosedRange<Int>
    /// The call the folded header shows, even while a later thought streams.
    let lastCall: Int
    let count: Int
    let status: ToolCallStatus
    /// How many of its items are thoughts with text, which a folded header mentions.
    var thoughts = 0
}

/// One row of the transcript, oldest first, by item index.
enum TranscriptIndexRow: Equatable {
    /// The item at this index, drawn as itself.
    case item(Int)
    /// A group's header, folded (its items aren't rows) or open.
    case header(ToolGroup, folded: Bool)
}

func itemGroupKind(_ body: ItemBody) -> GroupItemKind {
    switch body {
    case .tool(let tool):
        // A question card, or a preview card of pictures: shown on its own, as a message is.
        if !tool.questions.isEmpty || tool.preview != nil { return .other }
        if case .pending = tool.permission { return .call(.pending) }
        if tool.permission == .denied || tool.output?.error == true { return .call(.failed) }
        return .call(tool.output != nil ? .ok : .running)
    case .thinking(let text, _):
        return text.isBlank ? .quiet : .thought
    // A kind this app can't draw ("Update the app" row) doesn't split a run of calls.
    case .unknown:
        return .quiet
    case .assistant(let blocks, _, let images):
        // A reply that's only a picture (`![](/tmp/a.png)`) still shows.
        return blocks.isEmpty && images.isEmpty ? .quiet : .other
    default:
        return .other
    }
}

/// Every run of calls in `kinds` long enough to fold, in order.
func findToolGroups(_ kinds: [GroupItemKind]) -> [ToolGroup] {
    var groups: [ToolGroup] = []
    var at = 0
    while at < kinds.count {
        if kinds[at] == .other {
            at += 1
            continue
        }
        var end = at
        var lastCall = at
        var count = 0
        var thoughts = 0
        var status = ToolCallStatus.ok
        while end < kinds.count && kinds[end] != .other {
            if kinds[end] == .thought { thoughts += 1 }
            if case .call(let s) = kinds[end] {
                count += 1
                status = max(status, s)
                lastCall = end
            }
            end += 1
        }
        if count >= minToolGroupCalls {
            groups.append(
                ToolGroup(
                    items: at...(end - 1), lastCall: lastCall, count: count, status: status, thoughts: thoughts))
        }
        at = end
    }
    return groups
}

/// The rows for `count` items with `groups`. `isFolded` decides whether the
/// group starting at an index is folded, given its default (folded unless a
/// call waits for approval).
func buildTranscriptRows(
    count: Int, groups: [ToolGroup], isFolded: (_ first: Int, _ defaultFolded: Bool) -> Bool
) -> [TranscriptIndexRow] {
    var rows: [TranscriptIndexRow] = []
    rows.reserveCapacity(count)
    var next = 0
    var at = 0
    while at < count {
        if next < groups.count, groups[next].items.lowerBound == at {
            let group = groups[next]
            let folded = isFolded(at, group.status != .pending)
            rows.append(.header(group, folded: folded))
            next += 1
            if folded {
                at = group.items.upperBound + 1
                continue
            }
        }
        rows.append(.item(at))
        at += 1
    }
    return rows
}

/// A question waiting for an answer as the newest row, and the row to show the top of with
/// it: the agent's reply before it in the same turn, else its latest thought with text. A
/// question card can be taller than the screen and would hide what it asks about (#593).
struct QuestionReply: Equatable {
    let question: Int64
    let reply: TranscriptRow.ID
}

/// `QuestionReply` for `rows`, or nil when the newest row isn't such a question.
@MainActor
func pendingQuestionReply(_ rows: [TranscriptRow]) -> QuestionReply? {
    func body(_ row: TranscriptRow) -> ItemBody? {
        if case .item(let box, _) = row { box.item.body } else { nil }
    }
    // Thoughts (or empty text) after the card don't count: the card is still the newest thing.
    guard
        let last = rows.lastIndex(where: { row in
            body(row).map { ![.quiet, .thought].contains(itemGroupKind($0)) } ?? true
        }),
        case .item(let card, _) = rows[last], case .tool(let tool) = card.item.body,
        !tool.questions.isEmpty, tool.answers.isEmpty
    else { return nil }
    var thought: TranscriptRow.ID?
    for row in rows[..<last].reversed() {
        switch body(row) {
        case .assistant(let blocks, _, let images) where !blocks.isEmpty || !images.isEmpty:
            return QuestionReply(question: card.id, reply: row.id)
        case .thinking(let text, _) where thought == nil && !text.isBlank:
            thought = row.id
        // The turn began, or an earlier one ended: no reply in this one.
        case .user, .turnEnd:
            return thought.map { QuestionReply(question: card.id, reply: $0) }
        default:
            break
        }
    }
    return thought.map { QuestionReply(question: card.id, reply: $0) }
}

/// What the transcript does when its newest item changes.
enum Follow: Equatable {
    /// Nothing: the reader is elsewhere, or a reply above a question is in view.
    case stay
    /// Scroll to the end.
    case end
    /// Scroll to the end, then up to the top of the question's reply.
    case reveal
}

/// `Follow` for the newest item: `atBottom`, or `following` on from a reveal,
/// with the question whose reply was last shown (`revealed`), and the one
/// waiting now. A quiet item after the card (an empty thought) keeps the
/// reply in view; an answer, or anything else new, ends it.
func followAction(atBottom: Bool, following: Bool, revealed: Int64?, question: QuestionReply?) -> Follow {
    if !atBottom && !following { return .stay }
    if following, let question, question.question == revealed { return .stay }
    if let question, question.question != revealed { return .reveal }
    return .end
}

// The thread's pictures, as the Mac's gallery has them
// (`plugins/conversation/src/images.rs`).

func itemImages(_ body: ItemBody) -> [String] {
    switch body {
    case .user(_, let images, _, _): images
    case .tool(let tool): tool.images
    case .assistant(_, _, let images): images
    default: []
    }
}

/// `itemImages`, each with its caption and its set's title, if the agent gave them.
func itemPictures(_ body: ItemBody) -> [GalleryPicture] {
    guard case .tool(let tool) = body else { return itemImages(body).map { GalleryPicture(ref: $0) } }
    return tool.images.enumerated().map { i, ref in
        let caption = i < tool.imageCaptions.count ? tool.imageCaptions[i] : ""
        return GalleryPicture(ref: ref, caption: caption.isBlank ? nil : caption, title: tool.preview?.title)
    }
}

/// Every picture in `items`, in order, each once: a message's attachments,
/// the pictures tools read or showed, the ones replies link to. Each has the
/// first caption it was shown with.
func threadImages(_ items: [ItemView]) -> [GalleryPicture] {
    var at: [String: Int] = [:]
    var pictures: [GalleryPicture] = []
    for picture in items.flatMap({ itemPictures($0.body) }) {
        if let i = at[picture.ref] {
            if pictures[i].caption == nil && picture.caption != nil { pictures[i] = picture }
        } else {
            at[picture.ref] = pictures.count
            pictures.append(picture)
        }
    }
    return pictures
}

extension PreviewCardView {
    /// Its pictures, as the viewer pages through them.
    var galleryPictures: [GalleryPicture] {
        pictures.map { GalleryPicture(ref: $0.image, caption: $0.caption, title: title) }
    }
}

/// The pictures in `range` of `items` (a folded group's), each once.
func groupImages(_ items: [ItemView], _ range: ClosedRange<Int>) -> [String] {
    var seen = Set<String>()
    return range.filter { $0 < items.count }.flatMap { itemImages(items[$0].body) }
        .filter { seen.insert($0).inserted }
}
