import Foundation

// A project's thread list, as Android's `ThreadRows.kt` builds it: the Mac's
// threads by recent activity, subthreads indented under their parents and
// folded away unless expanded. Pure functions over the core's records, so
// the tests can check them.

/// One row of a project's threads. `subthreads` is how many threads sit
/// under it in the tree; `hidden` is how many of those are folded away (by
/// its own fold or one above it).
struct ThreadRow: Equatable {
    var thread: ThreadInfo
    var depth: Int
    var subthreads = 0
    var hidden = 0
    /// What its live subthreads (and theirs) are doing.
    var subthreadsRollup = SubthreadRollup.none

    /// Some of its subthreads are folded away.
    var isFolded: Bool { hidden > 0 }
}

/// What a thread's live descendants (subthreads, theirs, and so on) are
/// doing, as the desktop's sidebar rolls them up.
struct SubthreadRollup: Equatable {
    /// How many run a turn.
    var working = 0
    /// How many wait on the user.
    var needsInput = 0
    /// One of the waiting ones asks a question (else they wait for permission).
    var pendingQuestion = false

    static let none = SubthreadRollup()

    var hasActivity: Bool { working > 0 || needsInput > 0 }
}

/// Every thread's `SubthreadRollup` by id, for threads with busy descendants
/// only. A busy thread counts once toward each of its ancestors (by
/// `parent`); a cycle in the links ends the walk.
func subthreadRollups(_ all: [String: ThreadInfo]) -> [String: SubthreadRollup] {
    var out: [String: SubthreadRollup] = [:]
    for thread in all.values where thread.running || thread.needsInput {
        var seen: Set<String> = [thread.id]
        var next = thread.parent
        while let up = next, seen.insert(up).inserted {
            var acc = out[up, default: .none]
            if thread.running { acc.working += 1 }
            if thread.needsInput {
                acc.needsInput += 1
                acc.pendingQuestion = acc.pendingQuestion || thread.pendingQuestion
            }
            out[up] = acc
            next = all[up]?.parent
        }
    }
    return out
}

/// `threadId`'s `SubthreadRollup` among `all`.
func subthreadRollup(for threadId: String, in all: [String: ThreadInfo]) -> SubthreadRollup {
    subthreadRollups(all)[threadId] ?? .none
}

/// `project`'s threads, by the latest activity in each one's subtree, each
/// child under its parent.
func threadRows(_ project: ProjectInfo, _ all: [String: ThreadInfo]) -> [ThreadRow] {
    // Only what the Mac lists now (and their children): a summary left over
    // from before a reconnect, for a thread that's gone, doesn't show.
    let listed = project.threads.compactMap { all[$0] }
    let children = Dictionary(
        grouping: all.values.filter { $0.parent != nil && $0.project == project.path },
        by: { $0.parent! })
    var activity: [String: Int64] = [:]
    var visiting = Set<String>()
    func subtreeActivity(_ thread: ThreadInfo) -> Int64 {
        if let known = activity[thread.id] { return known }
        guard visiting.insert(thread.id).inserted else { return thread.updatedAt }
        var latest = thread.updatedAt
        for child in children[thread.id] ?? [] { latest = max(latest, subtreeActivity(child)) }
        visiting.remove(thread.id)
        activity[thread.id] = latest
        return latest
    }
    // Ties go by the Mac's order, then the id: `children` comes from a
    // dictionary, whose order changes from one call to the next.
    let position = Dictionary(project.threads.enumerated().map { ($1, $0) }, uniquingKeysWith: { a, _ in a })
    func byActivity(_ threads: [ThreadInfo]) -> [ThreadInfo] {
        threads.sorted { a, b in
            let (x, y) = (subtreeActivity(a), subtreeActivity(b))
            if x != y { return x > y }
            let (i, j) = (position[a.id] ?? .max, position[b.id] ?? .max)
            return i != j ? i < j : a.id < b.id
        }
    }
    let rollups = subthreadRollups(all)
    var rows: [ThreadRow] = []
    var seen = Set<String>()
    func add(_ thread: ThreadInfo, _ depth: Int) {
        guard seen.insert(thread.id).inserted else { return }
        rows.append(ThreadRow(thread: thread, depth: depth, subthreadsRollup: rollups[thread.id] ?? .none))
        for child in byActivity(children[thread.id] ?? []) { add(child, depth + 1) }
    }
    let ids = Set(listed.map(\.id))
    for thread in byActivity(listed.filter { $0.parent.map { !ids.contains($0) } ?? true }) {
        add(thread, 0)
    }
    // A listed child whose parent isn't listed, or a parent loop, still shows.
    for thread in byActivity(listed) { add(thread, 0) }
    return rows
}

/// A thread worth a look: waiting on the user, running, or with news they haven't seen.
func isActiveThread(_ thread: ThreadInfo) -> Bool {
    thread.needsInput || thread.running || thread.unseen
}

/// `isActiveThread`, or idle with subthreads working or waiting.
func isActiveRow(_ row: ThreadRow) -> Bool {
    isActiveThread(row.thread) || row.subthreadsRollup.hasActivity
}

/// An idle thread with background subagents or shell commands still running.
func hasBackgroundWork(_ thread: ThreadInfo) -> Bool {
    !thread.running && (thread.bgAgents > 0 || thread.bgCommands > 0)
}

/// Whether `thread` matches a search: its title, branch or model name, ignoring case.
func threadMatches(_ thread: ThreadInfo, _ query: String) -> Bool {
    let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
    if q.isEmpty { return true }
    return [thread.title, thread.branch, thread.modelName].contains {
        $0?.range(of: q, options: .caseInsensitive) != nil
    }
}

/// `rows` (from `threadRows`) with each subtree folded unless its parent's
/// id is in `expanded`, except threads where `keep` holds (and the ancestors
/// they're under). Each row says how many subthreads it has and how many of
/// them are hidden.
func foldThreadRows(
    _ rows: [ThreadRow], expanded: Set<String>, keep: (ThreadInfo) -> Bool
) -> [ThreadRow] {
    let n = rows.count
    if n == 0 { return [] }
    // Where each row's subtree ends: at the next row no deeper than it.
    var ends = [Int](repeating: n, count: n)
    var open: [Int] = []
    for i in 0..<n {
        while let last = open.last, rows[last].depth >= rows[i].depth {
            ends[open.removeLast()] = i
        }
        open.append(i)
    }
    // Kept rows so far: a subtree holds one when the count grows across it.
    var kept = [Int](repeating: 0, count: n + 1)
    for i in 0..<n { kept[i + 1] = kept[i] + (keep(rows[i].thread) ? 1 : 0) }
    var show = [Bool](repeating: true, count: n)
    // The fold that hid each row: always one of its ancestors.
    var hiddenBy = [Int](repeating: .max, count: n)
    for i in 0..<n where show[i] && !expanded.contains(rows[i].thread.id) {
        for k in (i + 1)..<max(i + 1, ends[i]) {
            let shown = kept[ends[k]] > kept[k]
            if !shown && show[k] { hiddenBy[k] = i }
            show[k] = shown
        }
    }
    var out: [ThreadRow] = []
    for i in 0..<n where show[i] {
        var row = rows[i]
        row.subthreads = ends[i] - i - 1
        row.hidden = ((i + 1)..<max(i + 1, ends[i])).count { !show[$0] && hiddenBy[$0] <= i }
        out.append(row)
    }
    return out
}

/// Expand `id`'s subthreads (and every ancestor's, since a folded ancestor
/// hides them too), or fold them again. Drops ids no longer in `threads`,
/// once there are any.
func updateExpandedThreads(
    _ expanded: Set<String>, id: String, expand: Bool, threads: [String: ThreadInfo]
) -> Set<String> {
    var next = expanded
    if expand {
        var at: String? = id
        // At most one step per thread: a parent loop ends.
        for _ in 0...threads.count {
            guard let current = at else { break }
            next.insert(current)
            at = threads[current]?.parent
        }
    } else {
        next.remove(id)
    }
    if !threads.isEmpty { next = next.filter { threads[$0] != nil } }
    return next
}

/// The order the Project Hub lists a project's threads in.
enum ThreadSort: String, CaseIterable, Identifiable {
    /// The Mac's order, children under their parents.
    case recent
    case needsInput = "needs-input"
    case runningFirst = "running-first"
    case name

    var id: String { rawValue }

    static func of(_ key: String?) -> ThreadSort { key.flatMap(ThreadSort.init(rawValue:)) ?? .recent }
}

/// The Project Hub's thread list: the tree, folded (busy threads stay
/// visible), when nothing narrows or reorders it; else a flat list of the
/// threads matching `query` (only active ones with `activeOnly`) in `sort`'s
/// order.
func hubThreadRows(
    _ project: ProjectInfo, _ all: [String: ThreadInfo], query: String, sort: ThreadSort,
    activeOnly: Bool, expanded: Set<String> = []
) -> [ThreadRow] {
    let tree = threadRows(project, all)
    if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !activeOnly && sort == .recent {
        return foldThreadRows(tree, expanded: expanded) { $0.needsInput || $0.running }
    }
    let flat = tree.filter { threadMatches($0.thread, query) && (!activeOnly || isActiveRow($0)) }
    func recent(_ a: ThreadRow, _ b: ThreadRow) -> Bool { a.thread.updatedAt > b.thread.updatedAt }
    let sorted: [ThreadRow] =
        switch sort {
        case .recent: flat.stableSorted(by: recent)
        // A thread's own wait or turn first, then one of its subthreads'.
        case .needsInput:
            flat.stableSorted { a, b in
                firstTrue([
                    (a.thread.needsInput, b.thread.needsInput),
                    (a.subthreadsRollup.needsInput > 0, b.subthreadsRollup.needsInput > 0),
                ]) ?? recent(a, b)
            }
        case .runningFirst:
            flat.stableSorted { a, b in
                firstTrue([
                    (a.thread.running, b.thread.running),
                    (a.thread.needsInput, b.thread.needsInput),
                    (a.subthreadsRollup.working > 0, b.subthreadsRollup.working > 0),
                    (a.subthreadsRollup.needsInput > 0, b.subthreadsRollup.needsInput > 0),
                ]) ?? recent(a, b)
            }
        case .name:
            flat.stableSorted { a, b in
                // Not by locale: as Kotlin's CASE_INSENSITIVE_ORDER.
                switch (a.thread.title ?? "").compare(b.thread.title ?? "", options: [.caseInsensitive, .literal]) {
                case .orderedAscending: true
                case .orderedDescending: false
                case .orderedSame: recent(a, b)
                }
            }
        }
    return sorted.map { ThreadRow(thread: $0.thread, depth: 0, subthreadsRollup: $0.subthreadsRollup) }
}

/// Whether `a` goes first at the first key where the two differ, a true
/// before a false; nil when every key ties.
private func firstTrue(_ keys: [(Bool, Bool)]) -> Bool? {
    keys.first { $0.0 != $0.1 }?.0
}

/// The threads waiting on the user across `projects`, newest first, each with its project.
func needsInputThreads(_ projects: [ProjectInfo], _ all: [String: ThreadInfo]) -> [(ThreadInfo, ProjectInfo)] {
    var seen = Set<String>()
    return projects.flatMap { project in threadRows(project, all).map { ($0.thread, project) } }
        .filter { $0.0.needsInput && seen.insert($0.0.id).inserted }
        .stableSorted { $0.0.updatedAt > $1.0.updatedAt }
}

/// The listed project `thread` belongs to: its `project` when that's listed,
/// else the deepest project whose folder holds its `cwd` (a worktree under
/// `.hal/worktrees` is inside its project). Nil when not known yet or none.
func resolveProjectForThread(_ thread: ThreadInfo?, _ projects: [ProjectInfo]) -> String? {
    guard let thread else { return nil }
    if let own = projects.first(where: { $0.path == thread.project }) { return own.path }
    let cwd = thread.cwd.trimmingTrailingSlashes
    if cwd.isEmpty { return nil }
    return projects.filter { project in
        let path = project.path.trimmingTrailingSlashes
        return !path.isEmpty && (cwd == path || cwd.hasPrefix(path + "/"))
    }
    .max { $0.path.count < $1.path.count }?
    .path
}

extension String {
    var trimmingTrailingSlashes: String {
        var s = Substring(self)
        while s.hasSuffix("/") { s = s.dropLast() }
        return String(s)
    }
}

extension Array {
    /// Sorted, keeping equal elements in their order.
    func stableSorted(by less: (Element, Element) -> Bool) -> [Element] {
        enumerated()
            .sorted { a, b in
                less(a.element, b.element) || (!less(b.element, a.element) && a.offset < b.offset)
            }
            .map(\.element)
    }
}
