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
    /// Thinking, or empty assistant text: part of a group it falls in.
    case quiet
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
    case .thinking:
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
        var status = ToolCallStatus.ok
        while end < kinds.count && kinds[end] != .other {
            if case .call(let s) = kinds[end] {
                count += 1
                status = max(status, s)
                lastCall = end
            }
            end += 1
        }
        if count >= minToolGroupCalls {
            groups.append(ToolGroup(items: at...(end - 1), lastCall: lastCall, count: count, status: status))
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
