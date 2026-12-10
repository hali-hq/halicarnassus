import XCTest

@testable import Hal

func makeThread(
    _ id: String, _ title: String?, _ updatedAt: Int64, project: String = "/p", cwd: String? = nil,
    parent: String? = nil, running: Bool = false, needsInput: Bool = false, pendingQuestion: Bool = false,
    unseen: Bool = false, branch: String? = nil, modelName: String? = nil, bgAgents: Int32 = 0, bgCommands: Int32 = 0,
    provider: String? = nil, started: Bool = false
) -> ThreadInfo {
    ThreadInfo(
        id: id, title: title, project: project, cwd: cwd ?? project, branch: branch, running: running,
        needsInput: needsInput, pendingQuestion: pendingQuestion, bgAgents: bgAgents, bgCommands: bgCommands,
        unseen: unseen, background: false, updatedAt: updatedAt, parent: parent, model: nil, modelId: nil,
        modelName: modelName, effort: nil, effortLevels: [], provider: provider, started: started, mode: nil, context: nil, outbox: [])
}

func makeProject(_ path: String, _ ids: String...) -> ProjectInfo {
    ProjectInfo(path: path, name: String(path.drop { $0 == "/" }), icon: nil, threads: ids, git: nil)
}

private func byId(_ threads: [ThreadInfo]) -> [String: ThreadInfo] {
    Dictionary(uniqueKeysWithValues: threads.map { ($0.id, $0) })
}

/// The hub's thread list (Android's `HubThreadRowsTest`).
final class ThreadRowsTests: XCTestCase {
    private let all = byId([
        makeThread("a", "Fix wake freeze", 50, needsInput: true, branch: "t-gz74"),
        makeThread("b", "Android notifications", 40, running: true, modelName: "Opus 5.5"),
        makeThread("c", "Child of b", 45, parent: "b"),
        makeThread("d", "background panel", 10, unseen: true),
        makeThread("e", "Old idea", 5),
    ])
    private let p = makeProject("/p", "a", "b", "d", "e")

    private func ids(_ rows: [ThreadRow]) -> [String] { rows.map(\.thread.id) }

    private func rows(
        _ threads: [String: ThreadInfo], _ query: String = "", _ sort: ThreadSort = .recent,
        activeOnly: Bool = false, expanded: Set<String> = [], project: ProjectInfo? = nil
    ) -> [ThreadRow] {
        hubThreadRows(project ?? p, threads, query: query, sort: sort, activeOnly: activeOnly, expanded: expanded)
    }

    func testRecentActivityOrderWithChildrenFoldedByDefault() {
        let folded = rows(all)
        XCTAssertEqual(ids(folded), ["a", "b", "d", "e"])
        XCTAssertEqual(folded[1].hidden, 1)

        let open = rows(all, expanded: ["b"])
        XCTAssertEqual(ids(open), ["a", "b", "c", "d", "e"])
        XCTAssertEqual(open.map(\.depth), [0, 0, 1, 0, 0])

        // New activity in a later thread or a subthread lifts it (and its parent), folded or not.
        var updated = all
        updated["d"] = makeThread("d", "background panel", 60, unseen: true)
        updated["c"] = makeThread("c", "Child of b", 70, parent: "b")
        XCTAssertEqual(ids(rows(updated)), ["b", "d", "a", "e"])
        let reordered = rows(updated, expanded: ["b"])
        XCTAssertEqual(ids(reordered), ["b", "c", "d", "a", "e"])
        XCTAssertEqual(reordered.map(\.depth), [0, 1, 0, 0, 0])
    }

    func testSiblingsWithTheSameActivityKeepTheMacsOrder() {
        let tree = byId([
            makeThread("p", "Parent", 10),
            makeThread("k1", "One", 5, parent: "p"),
            makeThread("k2", "Two", 5, parent: "p"),
            makeThread("k3", "Three", 5, parent: "p"),
        ])
        let project = makeProject("/p", "p", "k3", "k1", "k2")
        for _ in 0..<10 {
            XCTAssertEqual(ids(threadRows(project, tree)), ["p", "k3", "k1", "k2"])
        }
    }

    func testSearchMatchesTitleBranchAndModelAndFlattens() {
        XCTAssertEqual(ids(rows(all, "GZ74")), ["a"])
        XCTAssertEqual(ids(rows(all, "opus")), ["b"])
        let child = rows(all, "child")
        XCTAssertEqual(child.map { "\($0.thread.id)\($0.depth)" }, ["c0"])
    }

    func testActiveOnlyKeepsWaitingRunningAndUnseen() {
        XCTAssertEqual(ids(rows(all, activeOnly: true)), ["a", "b", "d"])
    }

    func testSortsOrderAsNamed() {
        XCTAssertEqual(ids(rows(all, "", .needsInput)), ["a", "c", "b", "d", "e"])
        XCTAssertEqual(ids(rows(all, "", .runningFirst)), ["b", "a", "c", "d", "e"])
        XCTAssertEqual(ids(rows(all, "", .name)), ["b", "d", "c", "a", "e"])
    }

    func testNeedsInputAcrossProjectsNewestFirst() {
        var more = all
        more["x"] = makeThread("x", "Site copy", 70, project: "/w", needsInput: true)
        more["y"] = makeThread("y", "Quiet", 80, project: "/w")
        let waiting = needsInputThreads([p, makeProject("/w", "x", "y")], more)
        XCTAssertEqual(waiting.map { "\($0.0.id)\($0.1.path)" }, ["x/w", "a/p"])
    }

    func testBackgroundWorkShowsWhenIdleOnly() {
        XCTAssertFalse(hasBackgroundWork(makeThread("t", "Idle", 10)))
        XCTAssertTrue(hasBackgroundWork(makeThread("t", "Idle", 10, bgCommands: 1)))
        XCTAssertTrue(hasBackgroundWork(makeThread("t", "Idle", 10, unseen: true, bgAgents: 1)))
        XCTAssertFalse(hasBackgroundWork(makeThread("t", "Busy", 10, running: true, bgAgents: 1, bgCommands: 1)))
    }

    func testSubthreadsFoldExceptBusyOnesAndUnfoldOneByOne() {
        let tree = byId([
            makeThread("a", "Parent A", 80),
            makeThread("a1", "Child A1", 70, parent: "a"),
            makeThread("a2", "Child A2", 60, parent: "a"),
            makeThread("a21", "Grandchild A21", 50, parent: "a2"),
            makeThread("a22", "Grandchild A22", 40, parent: "a2"),
            makeThread("b", "Parent B", 30),
            makeThread("b1", "Child B1", 20, parent: "b"),
        ])
        let project = makeProject("/p", "a", "b")
        func summary(_ rows: [ThreadRow]) -> [String] { rows.map { "\($0.thread.id):\($0.subthreads):\($0.hidden)" } }

        let folded = rows(tree, project: project)
        XCTAssertEqual(summary(folded), ["a:4:4", "b:1:1"])
        XCTAssertTrue(folded[0].isFolded)

        let openA = rows(tree, expanded: ["a"], project: project)
        XCTAssertEqual(summary(openA), ["a:4:0", "a1:0:0", "a2:2:2", "b:1:1"])
        XCTAssertFalse(openA[0].isFolded)
        XCTAssertTrue(openA[2].isFolded)

        let openAll = rows(tree, expanded: ["a", "a2", "b"], project: project)
        XCTAssertEqual(openAll.count, 7)
        XCTAssertEqual(summary(openAll)[2], "a2:2:0")

        // A running or waiting grandchild stays in sight with its ancestors,
        // each counting what's still hidden under it.
        var running = tree
        running["a21"] = makeThread("a21", "Grandchild A21", 50, parent: "a2", running: true)
        XCTAssertEqual(summary(rows(running, project: project)), ["a:4:2", "a2:2:1", "a21:0:0", "b:1:1"])
        var waiting = tree
        waiting["a21"] = makeThread("a21", "Grandchild A21", 50, parent: "a2", needsInput: true)
        XCTAssertEqual(summary(rows(waiting, project: project)), ["a:4:2", "a2:2:1", "a21:0:0", "b:1:1"])

        XCTAssertEqual(summary(rows(tree, "Grandchild", project: project)), ["a21:0:0", "a22:0:0"])
    }

    func testUnfoldingAlsoUnfoldsAncestorsAndForgetsGoneThreads() {
        let tree = byId([
            makeThread("a", "Parent A", 80),
            makeThread("a2", "Child A2", 60, parent: "a"),
            makeThread("a21", "Grandchild A21", 50, parent: "a2"),
            makeThread("b", "Parent B", 30),
        ])
        let open = updateExpandedThreads(["stale"], id: "a2", expand: true, threads: tree)
        XCTAssertEqual(open, ["a", "a2"])
        XCTAssertEqual(updateExpandedThreads(open, id: "a", expand: false, threads: tree), ["a2"])
        let loop = byId([makeThread("x", "X", 10, parent: "y"), makeThread("y", "Y", 10, parent: "x")])
        XCTAssertEqual(updateExpandedThreads([], id: "x", expand: true, threads: loop), ["x", "y"])
    }

    func testAThreadsProjectIsItsOwnElseTheFolderHoldingIt() {
        let projects = [makeProject("/repo/hal"), makeProject("/repo/hal/mobile"), makeProject("/repo/site")]
        func project(_ project: String, _ cwd: String) -> String? {
            resolveProjectForThread(makeThread("t", nil, 0, project: project, cwd: cwd), projects)
        }
        XCTAssertEqual(project("/repo/site", "/elsewhere"), "/repo/site")
        XCTAssertEqual(project("", "/repo/hal/.hal/worktrees/x"), "/repo/hal")
        XCTAssertEqual(project("", "/repo/hal/mobile/android"), "/repo/hal/mobile")
        XCTAssertEqual(project("", "/repo/site/"), "/repo/site")
        XCTAssertNil(resolveProjectForThread(nil, projects))
        XCTAssertNil(project("", "/repo/halicarnassus"))
        XCTAssertNil(project("/gone", ""))
        XCTAssertNil(resolveProjectForThread(makeThread("t", nil, 0, project: "/repo/hal"), []))
    }

    func testAgesShortenUntilAWeek() {
        let now: Int64 = 1_000_000
        XCTAssertEqual(shortAge(now - 5, now: now), "now")
        XCTAssertEqual(shortAge(now + 30, now: now), "now")
        XCTAssertEqual(shortAge(now - 12 * 60, now: now), "12m")
        XCTAssertEqual(shortAge(now - 2 * 3600 - 59, now: now), "2h")
        XCTAssertEqual(shortAge(now - 6 * 86_400, now: now), "6d")
        XCTAssertNil(shortAge(now - 7 * 86_400, now: now))
    }

    func testTranscriptTimeMatchesDesktopShortForms() {
        // 2026-11-23 14:32:00 UTC, a Monday.
        let nowSec: Int64 = 1_795_444_320
        let now = Date(timeIntervalSince1970: TimeInterval(nowSec))
        var utc = Calendar(identifier: .gregorian)
        utc.timeZone = TimeZone(secondsFromGMT: 0)!
        let gb = Locale(identifier: "en_GB")

        XCTAssertEqual(transcriptTime(nowSec - 60, now: now, calendar: utc, locale: gb), "14:31")
        XCTAssertEqual(transcriptTime(nowSec - 86_400, now: now, calendar: utc, locale: gb), "Yesterday 14:32")
        XCTAssertEqual(transcriptTime(nowSec - 3 * 86_400, now: now, calendar: utc, locale: gb), "Fri 14:32")
        XCTAssertEqual(transcriptTime(nowSec - 30 * 86_400, now: now, calendar: utc, locale: gb), "24 Oct, 14:32")
        XCTAssertEqual(transcriptTime(nowSec - 365 * 86_400, now: now, calendar: utc, locale: gb), "23 Nov 2025, 14:32")

        // Local midnight decides the day: 14:32 UTC is 01:32 next day at UTC+11;
        // 23:00 UTC the day before is 10:00 there, so it's yesterday.
        var plus11 = Calendar(identifier: .gregorian)
        plus11.timeZone = TimeZone(secondsFromGMT: 11 * 3600)!
        XCTAssertEqual(
            transcriptTime(nowSec - 15 * 3600 - 32 * 60, now: now, calendar: plus11, locale: gb),
            "Yesterday 10:00"
        )
        XCTAssertEqual(transcriptTime(nowSec, now: now, calendar: plus11, locale: gb), "1:32")

        // 12-hour locale (en_US) uses AM/PM clock.
        let us = Locale(identifier: "en_US")
        let usToday = transcriptTime(nowSec - 60, now: now, calendar: utc, locale: us)
        XCTAssertTrue(usToday.hasPrefix("2:31") && usToday.hasSuffix("PM"), "unexpected 12h time: \(usToday)")

        // Weekday/date boundaries (days == 2, 6, 7), future clock skew across midnight (days == -1),
        // year boundary within 6 days, and midnight-less DST spring-forward (America/Havana).
        XCTAssertEqual(transcriptTime(nowSec - 2 * 86_400, now: now, calendar: utc, locale: gb), "Sat 14:32")
        XCTAssertEqual(transcriptTime(nowSec - 6 * 86_400, now: now, calendar: utc, locale: gb), "Tue 14:32")
        XCTAssertEqual(transcriptTime(nowSec - 7 * 86_400, now: now, calendar: utc, locale: gb), "16 Nov, 14:32")
        XCTAssertEqual(transcriptTime(nowSec + 10 * 3600, now: now, calendar: utc, locale: gb), "24 Nov, 0:32")

        let jan2 = utc.date(from: DateComponents(year: 2027, month: 1, day: 2, hour: 10, minute: 0))!
        let dec30 = utc.date(from: DateComponents(year: 2026, month: 12, day: 30, hour: 14, minute: 32))!
        XCTAssertEqual(
            transcriptTime(Int64(dec30.timeIntervalSince1970), now: jan2, calendar: utc, locale: gb),
            "Wed 14:32"
        )

        var havana = Calendar(identifier: .gregorian)
        havana.timeZone = TimeZone(identifier: "America/Havana")!
        let dstDay = havana.date(from: DateComponents(year: 2026, month: 3, day: 8, hour: 12, minute: 0))!
        let afterDst = havana.date(from: DateComponents(year: 2026, month: 3, day: 9, hour: 9, minute: 0))!
        XCTAssertEqual(
            transcriptTime(Int64(dstDay.timeIntervalSince1970), now: afterDst, calendar: havana, locale: gb),
            "Yesterday 12:00"
        )
    }

    func testInitialsAndSeriesFollowTheDesktop() {
        XCTAssertEqual(projectInitials("halicarnassus"), "HA")
        XCTAssertEqual(projectInitials("my-site"), "MS")
        XCTAssertEqual(projectInitials("FakeMac"), "FM")
        XCTAssertEqual(projectInitials("…"), "?")
        XCTAssertTrue((0..<7).contains(projectSeriesIndex("halicarnassus")))
        XCTAssertEqual(projectSeriesIndex("halicarnassus"), projectSeriesIndex("halicarnassus"))
    }

    func testNewThreadButtonExpandsAtTopAndCollapsesOnceScrolledPastThreshold() {
        XCTAssertTrue(isNewThreadButtonExpanded(scrollOffsetY: -20))
        XCTAssertTrue(isNewThreadButtonExpanded(scrollOffsetY: 0))
        XCTAssertTrue(isNewThreadButtonExpanded(scrollOffsetY: newThreadCollapseThreshold - 1))
        XCTAssertFalse(isNewThreadButtonExpanded(scrollOffsetY: newThreadCollapseThreshold))
        XCTAssertFalse(isNewThreadButtonExpanded(scrollOffsetY: 200))
    }
}

/// What each thread's live subthreads are doing, as the desktop's sidebar rolls them up.
final class SubthreadRollupTests: XCTestCase {
    func testDirectChildrenCountTowardTheirParent() {
        let all = byId([
            makeThread("p", "Parent", 10),
            makeThread("c1", "One", 20, parent: "p", running: true),
            makeThread("c2", "Two", 30, parent: "p", running: true),
            makeThread("c3", "Idle", 40, parent: "p"),
        ])
        XCTAssertEqual(subthreadRollup(for: "p", in: all), SubthreadRollup(working: 2))
        XCTAssertEqual(subthreadRollup(for: "c1", in: all), .none)
    }

    func testGrandchildrenRollUpToEveryAncestor() {
        let all = byId([
            makeThread("g", "Grandparent", 10),
            makeThread("p", "Parent", 20, parent: "g"),
            makeThread("c", "Child", 30, parent: "p", running: true),
            makeThread("w", "Waiting", 40, parent: "p", needsInput: true),
        ])
        let rollups = subthreadRollups(all)
        let expected = SubthreadRollup(working: 1, needsInput: 1, pendingQuestion: false)
        XCTAssertEqual(rollups["p"], expected)
        XCTAssertEqual(rollups["g"], expected)
        XCTAssertNil(rollups["c"])
    }

    func testAParentLoopEndsAndCountsEachThreadOnce() {
        let all = byId([
            makeThread("a", "A", 10, parent: "b", running: true),
            makeThread("b", "B", 20, parent: "a"),
            makeThread("s", "Self", 30, parent: "s", running: true),
        ])
        let rollups = subthreadRollups(all)
        XCTAssertEqual(rollups["b"], SubthreadRollup(working: 1))
        // A thread is never its own subthread, even through the loop.
        XCTAssertNil(rollups["a"])
        XCTAssertNil(rollups["s"])
    }

    func testAQuestionWinsOverAPermissionPrompt() {
        let all = byId([
            makeThread("p", "Parent", 10),
            makeThread("x", "Permission", 20, parent: "p", needsInput: true),
            makeThread("y", "Question", 30, parent: "p", needsInput: true, pendingQuestion: true),
        ])
        XCTAssertEqual(subthreadRollup(for: "p", in: all), SubthreadRollup(needsInput: 2, pendingQuestion: true))
        let permissionOnly = all.filter { $0.key != "y" }
        XCTAssertEqual(subthreadRollup(for: "p", in: permissionOnly), SubthreadRollup(needsInput: 1))
    }

    func testIdleOrMissingSubthreadsRollUpToNothing() {
        let all = byId([
            makeThread("p", "Parent", 10),
            makeThread("c", "Idle", 20, parent: "p", unseen: true),
            makeThread("o", "Orphan", 30, parent: "gone", running: true),
        ])
        XCTAssertEqual(subthreadRollup(for: "p", in: all), .none)
        XCTAssertFalse(SubthreadRollup.none.hasActivity)
        // A parent that isn't known still gets the count, harmlessly.
        XCTAssertEqual(subthreadRollup(for: "gone", in: all), SubthreadRollup(working: 1))
    }

    private let all = byId([
        makeThread("p", "Parent", 50),
        makeThread("c", "Child", 40, parent: "p", running: true),
        makeThread("q", "Quiet", 30),
    ])
    private let project = makeProject("/p", "p", "q")

    private func rollups(_ rows: [ThreadRow]) -> [String: SubthreadRollup] {
        Dictionary(uniqueKeysWithValues: rows.map { ($0.thread.id, $0.subthreadsRollup) })
    }

    func testRowsCarryTheRollupFoldedOrFlat() {
        let working = SubthreadRollup(working: 1)
        for expanded in [Set<String>(), ["p"]] {
            let tree = hubThreadRows(project, all, query: "", sort: .recent, activeOnly: false, expanded: expanded)
            XCTAssertEqual(rollups(tree)["p"], working)
            XCTAssertEqual(rollups(tree)["q"], SubthreadRollup.none)
        }
        for sort in ThreadSort.allCases {
            let flat = hubThreadRows(project, all, query: "", sort: sort, activeOnly: false)
            XCTAssertEqual(rollups(flat)["p"], working, "\(sort)")
        }
        let searched = hubThreadRows(project, all, query: "parent", sort: .recent, activeOnly: false)
        XCTAssertEqual(searched.map(\.thread.id), ["p"])
        XCTAssertEqual(searched.first?.subthreadsRollup, working)
    }

    func testSortsPutAThreadsOwnStateBeforeItsSubthreads() {
        let all = byId([
            makeThread("idle", "Idle", 90),
            makeThread("own-wait", "Own wait", 10, needsInput: true),
            makeThread("own-run", "Own run", 20, running: true),
            makeThread("sub-wait", "Sub wait", 30),
            makeThread("sub-run", "Sub run", 40),
            makeThread("w", "Waiting child", 50, parent: "sub-wait", needsInput: true),
            makeThread("r", "Running child", 60, parent: "sub-run", running: true),
        ])
        let project = makeProject("/p", "idle", "own-wait", "own-run", "sub-wait", "sub-run")
        func order(_ sort: ThreadSort) -> [String] {
            hubThreadRows(project, all, query: "", sort: sort, activeOnly: true).map(\.thread.id)
        }
        XCTAssertEqual(order(.needsInput), ["w", "own-wait", "sub-wait", "r", "sub-run", "own-run"])
        XCTAssertEqual(order(.runningFirst), ["r", "own-run", "w", "own-wait", "sub-run", "sub-wait"])
    }

    func testActiveOnlyKeepsAnIdleParentWithBusySubthreads() {
        for sort in ThreadSort.allCases {
            let active = hubThreadRows(project, all, query: "", sort: sort, activeOnly: true)
            XCTAssertEqual(Set(active.map(\.thread.id)), ["p", "c"], "\(sort)")
        }
        var quiet = all
        quiet["c"] = makeThread("c", "Child", 40, parent: "p")
        let none = hubThreadRows(project, quiet, query: "", sort: .recent, activeOnly: true)
        XCTAssertEqual(none.map(\.thread.id), [])
    }
}
