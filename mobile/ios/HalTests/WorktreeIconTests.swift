import SwiftUI
import XCTest

@testable import Hal

/// The worktree branch icon's look for each state.
final class WorktreeIconTests: XCTestCase {
    func testMergedIsTheGreenMergeArrow() {
        let style = WorktreeStyle(.merged)
        XCTAssertEqual(style.symbol, "arrow.triangle.merge")
        XCTAssertEqual(style.tint, HalColors.success)
        XCTAssertEqual(style.label, Strings.worktreeMerged)
    }

    func testUnmergedIsTheAmberBranchArrow() {
        let style = WorktreeStyle(.unmerged)
        XCTAssertEqual(style.symbol, "arrow.triangle.branch")
        XCTAssertEqual(style.tint, HalColors.warning)
        XCTAssertEqual(style.label, Strings.worktreeUnmerged)
    }

    func testFreshIsTheFaintBranchArrow() {
        let style = WorktreeStyle(.fresh)
        XCTAssertEqual(style.symbol, "arrow.triangle.branch")
        XCTAssertEqual(style.tint, HalColors.textFaint)
        XCTAssertEqual(style.label, Strings.worktreeFresh)
    }

    func testUnknownIsFaintAndUnlabelled() {
        let style = WorktreeStyle(nil)
        XCTAssertEqual(style.symbol, "arrow.triangle.branch")
        XCTAssertEqual(style.tint, HalColors.textFaint)
        XCTAssertNil(style.label)
    }

    func testStatesLookDistinct() {
        XCTAssertNotEqual(WorktreeStyle(.merged).tint, WorktreeStyle(.unmerged).tint)
        XCTAssertNotEqual(WorktreeStyle(.unmerged).tint, WorktreeStyle(.fresh).tint)
        XCTAssertNotEqual(WorktreeStyle(.merged).symbol, WorktreeStyle(.unmerged).symbol)
    }

    func testThreadInfoDefaultsToUnknown() {
        XCTAssertNil(makeThread("a", "A", 1, branch: "t-ab12").worktreeStatus)
    }
}
