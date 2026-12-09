import Foundation
import Observation

/// The Project Hub's Threads tab's key; a project panel's is its `show` (`panel:<plugin>/<panel>`).
let threadsTab = "threads"

/// How many slots the Project Hub's tab bar has, `More` included when it shows.
let tabBarSlots = 4

/// The project a computer opens on (#591): `last` (the one opened last) while
/// it's listed in `paths`, or before the list has come; else the first listed.
func defaultProject(last: String?, paths: [String]) -> String? {
    if let last, paths.isEmpty || paths.contains(last) { return last }
    return paths.first
}

/// The tabs to show, in the user's order: the saved ones that still exist,
/// in their saved order, then any new ones in `available`'s (the catalog's).
func resolveTabOrder(saved: [String], available: [String]) -> [String] {
    let there = Set(available)
    var seen = Set<String>()
    let kept = saved.filter { there.contains($0) && seen.insert($0).inserted }
    return kept + available.filter { !seen.contains($0) }
}

/// The tab bar's tabs and the `More` menu's: all of them when they fit, else
/// one slot fewer and the rest.
func splitTabs(_ order: [String], slots: Int = tabBarSlots) -> (bar: [String], overflow: [String]) {
    order.count <= slots
        ? (order, []) : (Array(order.prefix(slots - 1)), Array(order.dropFirst(slots - 1)))
}

/// `order` with the tab at `index` moved `by` places (kept within the ends).
func moveTab(_ order: [String], _ index: Int, by: Int) -> [String] {
    guard order.indices.contains(index) else { return order }
    let to = min(max(index + by, 0), order.count - 1)
    guard to != index else { return order }
    var next = order
    next.insert(next.remove(at: index), at: to)
    return next
}

/// The Project Hub's remembered choices, across restarts (Android's
/// `ProjectTabPrefs`, same keys): each project's tab order (per Mac), the
/// Threads tab's sort, the project last opened on each Mac, and which
/// threads have their subthreads unfolded on each Mac.
///
/// `save` writes one key (nil removes it): the app's defaults, or a
/// dictionary in tests.
@MainActor
@Observable
final class ProjectTabPrefs {
    private(set) var values: [String: String]
    @ObservationIgnored private let save: (String, String?) -> Void

    init(values: [String: String], save: @escaping (String, String?) -> Void) {
        self.values = values
        self.save = save
    }

    /// The app's: a defaults suite of its own.
    static func standard() -> ProjectTabPrefs {
        let defaults = UserDefaults(suiteName: "project-tabs") ?? .standard
        let values = defaults.dictionaryRepresentation().compactMapValues { $0 as? String }
            .filter { key, _ in Key.isOurs(key) }
        return ProjectTabPrefs(values: values) { key, value in
            if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        }
    }

    /// The saved tab order for `project` on `hostId` (empty: the default).
    func order(hostId: String, project: String) -> [String] {
        lines(values[Key.order(hostId, project)])
    }

    /// Save `order` for `project`; the default order (or nil) forgets it.
    func setOrder(hostId: String, project: String, order: [String]?, default: [String]) {
        put(Key.order(hostId, project), order.flatMap { $0 == `default` ? nil : $0.joined(separator: "\n") })
    }

    var sort: ThreadSort { ThreadSort.of(values[Key.sort]) }

    func setSort(_ sort: ThreadSort) { put(Key.sort, sort == .recent ? nil : sort.rawValue) }

    func lastProject(hostId: String) -> String? { values[Key.last(hostId)] }

    func setLastProject(hostId: String, project: String?) { put(Key.last(hostId), project) }

    /// Threads whose subthreads are unfolded on `hostId` (they're folded by default).
    func expandedThreads(hostId: String) -> Set<String> { Set(lines(values[Key.expanded(hostId)])) }

    /// Unfold or fold `threadId`'s subthreads on `hostId`, dropping ids not in `threads`.
    func setThreadExpanded(hostId: String, threadId: String, expand: Bool, threads: [String: ThreadInfo]) {
        let next = updateExpandedThreads(
            expandedThreads(hostId: hostId), id: threadId, expand: expand, threads: threads)
        put(Key.expanded(hostId), next.isEmpty ? nil : next.sorted().joined(separator: "\n"))
    }

    /// Forget what's saved for Macs that are no longer paired.
    func retainHosts(_ hostIds: Set<String>) {
        for key in values.keys {
            if let host = Key.host(of: key), !hostIds.contains(host) { put(key, nil) }
        }
    }

    private func put(_ key: String, _ value: String?) {
        guard values[key] != value else { return }
        values[key] = value
        save(key, value)
    }

    private func lines(_ text: String?) -> [String] {
        (text ?? "").split(separator: "\n").map(String.init)
    }

    private enum Key {
        static let sort = "thread_sort"
        static let orderPrefix = "order:"
        static let lastPrefix = "last:"
        static let expandedPrefix = "expanded:"

        static func order(_ hostId: String, _ project: String) -> String { "\(orderPrefix)\(hostId):\(project)" }
        static func last(_ hostId: String) -> String { lastPrefix + hostId }
        static func expanded(_ hostId: String) -> String { expandedPrefix + hostId }

        static func isOurs(_ key: String) -> Bool { key == sort || host(of: key) != nil }

        /// The Mac a per-Mac key belongs to; nil for an app-wide one.
        static func host(of key: String) -> String? {
            if key.hasPrefix(orderPrefix) {
                return key.dropFirst(orderPrefix.count).split(separator: ":", maxSplits: 1).first.map(String.init)
            }
            if key.hasPrefix(lastPrefix) { return String(key.dropFirst(lastPrefix.count)) }
            if key.hasPrefix(expandedPrefix) { return String(key.dropFirst(expandedPrefix.count)) }
            return nil
        }
    }
}
