import XCTest

@testable import Hal

/// The hub's remembered choices (Android's `ProjectTabPrefsTest`).
@MainActor
final class ProjectTabPrefsTests: XCTestCase {
    private let tasks = "panel:fake/tasks"
    private let notes = "panel:fake/notes"
    private let files = "panel:fake/files"
    private let git = "panel:fake/git"
    private var backing: [String: String] = [:]

    private func prefs() -> ProjectTabPrefs {
        ProjectTabPrefs(values: backing) { [unowned self] key, value in backing[key] = value }
    }

    /// A computer opens on its last project while it's listed, else its first (#591).
    func testDefaultProject() {
        let paths = ["/w/alpha", "/w/beta"]
        XCTAssertEqual(defaultProject(last: "/w/beta", paths: paths), "/w/beta")
        XCTAssertEqual(defaultProject(last: "/w/gone", paths: paths), "/w/alpha")
        XCTAssertEqual(defaultProject(last: nil, paths: paths), "/w/alpha")
        // The list hasn't come yet: the last one, else none.
        XCTAssertEqual(defaultProject(last: "/w/beta", paths: []), "/w/beta")
        XCTAssertNil(defaultProject(last: nil, paths: []))
    }

    func testTabOrder() {
        let available = [threadsTab, tasks, notes]
        XCTAssertEqual(resolveTabOrder(saved: [], available: available), available)
        XCTAssertEqual(
            resolveTabOrder(saved: [notes, threadsTab, tasks], available: [threadsTab, tasks, files, notes, git]),
            [notes, threadsTab, tasks, files, git])
        XCTAssertEqual(
            resolveTabOrder(saved: [tasks, "panel:gone", tasks, threadsTab], available: [threadsTab, tasks, notes]),
            [tasks, threadsTab, notes])
    }

    func testFourTabsFitAndFiveSpillIntoMore() {
        let four = [threadsTab, tasks, notes, files]
        XCTAssertEqual(splitTabs(four).bar, four)
        XCTAssertEqual(splitTabs(four).overflow, [])
        let five = four + [git]
        XCTAssertEqual(splitTabs(five).bar, [threadsTab, tasks, notes])
        XCTAssertEqual(splitTabs(five).overflow, [files, git])
    }

    func testChoicesSurviveARestart() {
        let p = prefs()
        p.setOrder(hostId: "mac-1", project: "/repo/a", order: [notes, threadsTab, tasks], default: [threadsTab, tasks, notes])
        p.setSort(.name)
        p.setLastProject(hostId: "mac-1", project: "/repo/a")
        let again = prefs()
        XCTAssertEqual(again.order(hostId: "mac-1", project: "/repo/a"), [notes, threadsTab, tasks])
        XCTAssertEqual(again.order(hostId: "mac-1", project: "/repo/b"), [])
        XCTAssertEqual(again.order(hostId: "mac-2", project: "/repo/a"), [])
        XCTAssertEqual(again.sort, .name)
        XCTAssertEqual(again.lastProject(hostId: "mac-1"), "/repo/a")
    }

    func testDefaultsAreNotStored() {
        let p = prefs()
        p.setOrder(hostId: "mac-1", project: "/repo/a", order: [threadsTab, tasks], default: [threadsTab, tasks])
        p.setSort(.recent)
        XCTAssertTrue(backing.isEmpty)
        XCTAssertEqual(ThreadSort.of("bogus"), .recent)
        XCTAssertEqual(ThreadSort.of(nil), .recent)
        XCTAssertEqual(ThreadSort.of("needs-input"), .needsInput)
    }

    func testFoldsPersistPerMacAndGoWithIt() {
        let threads = Dictionary(
            uniqueKeysWithValues: [
                makeThread("a", "A", 3), makeThread("a1", "A1", 2, parent: "a"), makeThread("b", "B", 1),
            ].map { ($0.id, $0) })
        let p = prefs()
        p.setThreadExpanded(hostId: "mac-1", threadId: "a1", expand: true, threads: threads)
        p.setThreadExpanded(hostId: "mac-2", threadId: "b", expand: true, threads: threads)
        p.setLastProject(hostId: "mac-1", project: "/repo/a")
        p.setSort(.name)
        let again = prefs()
        XCTAssertEqual(again.expandedThreads(hostId: "mac-1"), ["a", "a1"])
        XCTAssertEqual(again.expandedThreads(hostId: "mac-2"), ["b"])

        // Unpairing mac-1 forgets its choices only.
        again.retainHosts(["mac-2"])
        XCTAssertEqual(again.expandedThreads(hostId: "mac-1"), [])
        XCTAssertNil(again.lastProject(hostId: "mac-1"))
        XCTAssertFalse(backing.keys.contains { $0.contains("mac-1") })
        XCTAssertEqual(again.sort, .name)

        again.setThreadExpanded(hostId: "mac-2", threadId: "b", expand: false, threads: threads)
        XCTAssertEqual(again.expandedThreads(hostId: "mac-2"), [])
        XCTAssertEqual(backing, ["thread_sort": "name"])
    }
}
