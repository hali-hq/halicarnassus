import Foundation
import Observation

/// One transcript item, observed on its own: a streaming reply redraws its
/// own row, not the list.
@MainActor
@Observable
final class ItemBox {
    let id: Int64
    private(set) var item: ItemView

    init(_ item: ItemView) {
        id = item.id
        self.item = item
    }

    fileprivate func set(_ item: ItemView) {
        if self.item != item { self.item = item }
    }
}

/// Which detail of a transcript: an item's part.
struct DetailKey: Hashable {
    let item: Int64
    let part: DetailPart
}

/// The latest state of a detail asked for, for the item's revision `rev`.
struct Detail: Equatable {
    let rev: Int64
    let state: DetailState
}

/// A tool box the thread screen shows whole: the `part` of `item`, and
/// whether it failed.
struct FullOutputRequest: Identifiable, Equatable {
    let item: Int64
    let part: DetailPart
    /// "Input" or "Output", and the call it's from.
    let heading: String
    let call: String
    let error: Bool
    /// The text the phone has, and whether that was cut short.
    let inline: String
    let cut: Bool
    /// The tool's name, to read its input by (`readToolInput`).
    var tool = ""
    var id: DetailKey { DetailKey(item: item, part: part) }
}

/// A tool group's header, as the transcript draws it.
struct GroupHeader: Equatable {
    /// The group's first item's id: its fold is kept under it.
    let firstId: Int64
    let group: ToolGroup
    /// The call a folded header shows.
    let lastTool: ToolView?
    let folded: Bool
    /// A folded group's pictures, shown under it.
    let images: [String]
    /// It's in the last turn (no turn end after it yet): it may be running.
    let inLastTurn: Bool
}

/// What the transcript list draws, oldest first.
enum TranscriptRow: Equatable, Identifiable {
    case item(ItemBox, inLastTurn: Bool)
    case header(GroupHeader)

    enum ID: Hashable {
        case item(Int64)
        case group(Int64)
    }

    var id: ID {
        switch self {
        case .item(let box, _): .item(box.id)
        case .header(let header): .group(header.firstId)
        }
    }

    static func == (a: Self, b: Self) -> Bool {
        switch (a, b) {
        case (.item(let x, let xl), .item(let y, let yl)): x === y && xl == yl
        case (.header(let x), .header(let y)): x == y
        default: false
        }
    }
}

/// An open thread's transcript, as SwiftUI reads it (Android's
/// `TranscriptState`). Patches from the core replace only the items that
/// changed: a streaming reply changes its `ItemBox`, and `rows` only when
/// the list's shape changes (an item comes or goes, a group folds).
@MainActor
@Observable
final class TranscriptState {
    let thread: String
    /// Oldest first; item `ix` is at `ix - earlier`.
    private(set) var boxes: [ItemBox] = []
    private(set) var rows: [TranscriptRow] = []
    /// Items before the first one here, still on the Mac.
    private(set) var earlier: Int64 = 0
    private(set) var loaded = false
    private(set) var loadingEarlier = false
    private(set) var error: String?
    /// The user's folds, by each group's first item's id.
    private(set) var folds: [Int64: Bool] = [:]

    @ObservationIgnored var viewers = 0

    /// The whole of items that came cut short, while they're shown
    /// (`requestDetail` to `releaseDetail`). Out of date (`.outdated`) when
    /// the item changed, the connection was made again or the core let the
    /// text go: ask again to load it as it is now.
    private(set) var details: [DetailKey: Detail] = [:]
    /// Whether the Mac sends those (never for an archived thread).
    var supportsDetail = false
    /// The output the thread screen shows whole, if any: set by a row's
    /// "Show full output".
    var fullOutput: FullOutputRequest?
    /// Asks the core for a detail; set by the `Machine` that opened this.
    @ObservationIgnored var fetchDetail: ((Int64, DetailPart) -> Void)?
    /// The details shown: only their updates are kept.
    @ObservationIgnored private var wanted: Set<DetailKey> = []

    /// The reader is moving the list (the list says so). Earlier items that
    /// come in meanwhile wait, with every patch after them, until it rests:
    /// rows added above under the finger would move what they're reading.
    @ObservationIgnored var holding = false {
        didSet { if !holding && oldValue { applyHeld() } }
    }
    /// Earlier items came in and the list hasn't moved for them yet
    /// (`prependSettled`): patches wait meanwhile, so the height the list
    /// sees added is theirs alone, not a reply's growing at the end too.
    @ObservationIgnored private(set) var settlingPrepend = false
    @ObservationIgnored private var held: [TranscriptPatch] = []

    init(thread: String) {
        self.thread = thread
    }

    /// Load the whole of `part` of `item` (again, after a failure or a change).
    func requestDetail(item: Int64, part: DetailPart) {
        guard let fetchDetail else { return }
        wanted.insert(DetailKey(item: item, part: part))
        fetchDetail(item, part)
    }

    /// No longer shown: let its text go (the core keeps it a while, so
    /// showing it again is quick).
    func releaseDetail(item: Int64, part: DetailPart) {
        let key = DetailKey(item: item, part: part)
        wanted.remove(key)
        details[key] = nil
    }

    /// After the patches of the same take.
    func apply(_ update: DetailUpdate) {
        let key = DetailKey(item: update.item, part: update.part)
        guard wanted.contains(key) else { return }
        details[key] = Detail(rev: update.rev, state: update.state)
    }

    /// The items as they are now (reads every one: not for a view's body).
    var items: [ItemView] { boxes.map(\.item) }

    func apply(_ patch: TranscriptPatch) {
        held.append(patch)
        applyHeld()
    }

    /// The list has moved for the earlier items (or they added nothing it
    /// could see): what waited behind them comes in.
    func prependSettled() {
        guard settlingPrepend else { return }
        settlingPrepend = false
        applyHeld()
    }

    /// Whether `patch` brings earlier items in above.
    private func prepends(_ patch: TranscriptPatch) -> Bool { loaded && patch.earlier < earlier }

    /// Applies what waits, in order, up to a prepend the list must move for
    /// first (or, while the reader scrolls, up to any prepend).
    private func applyHeld() {
        while !settlingPrepend, let patch = held.first {
            let prepend = prepends(patch)
            if prepend && holding { return }
            held.removeFirst()
            applyNow(patch)
            if prepend { settlingPrepend = true }
        }
    }

    private func applyNow(_ patch: TranscriptPatch) {
        var next = boxes
        var changed = false
        if patch.reset {
            let old = Dictionary(boxes.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
            next = patch.items.map { item in
                if let box = old[item.id] {
                    box.set(item)
                    return box
                }
                return ItemBox(item)
            }
            changed = next.map(\.id) != boxes.map(\.id)
        } else {
            for item in patch.items {
                let at = Int(item.ix - patch.earlier)
                guard at >= 0 else { continue }
                if at < next.count {
                    if next[at].id == item.id {
                        next[at].set(item)
                    } else {
                        next[at] = ItemBox(item)
                        changed = true
                    }
                } else {
                    next.append(ItemBox(item))
                    changed = true
                }
            }
            let keep = max(0, Int(patch.len - patch.earlier))
            if next.count > keep {
                next.removeSubrange(keep...)
                changed = true
            }
        }
        if changed { boxes = next }
        if earlier != patch.earlier { earlier = patch.earlier }
        if loaded != patch.loaded { loaded = patch.loaded }
        if loadingEarlier != patch.loadingEarlier { loadingEarlier = patch.loadingEarlier }
        if error != patch.error { error = patch.error }
        rebuildRows()
    }

    /// Fold or unfold the group starting with item `firstId`.
    func toggleGroup(_ firstId: Int64, folded: Bool) {
        folds[firstId] = !folded
        rebuildRows()
    }

    private func rebuildRows() {
        let items = boxes.map(\.item)
        let lastTurnEnd = items.lastIndex {
            if case .turnEnd = $0.body { true } else { false }
        } ?? -1
        let groups = findToolGroups(items.map { itemGroupKind($0.body) })
        let indexRows = buildTranscriptRows(count: items.count, groups: groups) { first, folded in
            folds[items[first].id] ?? folded
        }
        let next: [TranscriptRow] = indexRows.map { row in
            switch row {
            case .item(let at):
                return .item(boxes[at], inLastTurn: at > lastTurnEnd)
            case .header(let group, let folded):
                var lastTool: ToolView?
                if case .tool(let tool) = items[group.lastCall].body { lastTool = tool }
                return .header(
                    GroupHeader(
                        firstId: items[group.items.lowerBound].id, group: group,
                        lastTool: folded ? lastTool : nil, folded: folded,
                        images: folded ? groupImages(items, group.items) : [],
                        inLastTurn: group.items.lowerBound > lastTurnEnd))
            }
        }
        if next != rows { rows = next }
    }
}
