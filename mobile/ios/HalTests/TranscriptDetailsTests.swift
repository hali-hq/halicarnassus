import XCTest

@testable import Hal

@MainActor
final class TranscriptDetailsTests: XCTestCase {
    private func update(_ item: Int64, _ state: DetailState, rev: Int64 = 3) -> DetailUpdate {
        DetailUpdate(thread: "t", item: item, part: .toolOutput, rev: rev, state: state)
    }

    private func transcript(_ asked: @escaping (Int64) -> Void = { _ in }) -> TranscriptState {
        let t = TranscriptState(thread: "t")
        t.supportsDetail = true
        t.fetchDetail = { item, _ in asked(item) }
        return t
    }

    private let key = DetailKey(item: 1, part: .toolOutput)

    func testOnlyDetailsShownAreKept() {
        var asked: [Int64] = []
        let t = transcript { asked.append($0) }
        t.apply(update(1, .ready(text: "old", truncated: false)))
        XCTAssertTrue(t.details.isEmpty, "not asked for here: dropped")
        t.requestDetail(item: 1, part: .toolOutput)
        XCTAssertEqual(asked, [1])
        t.apply(update(1, .loading))
        t.apply(update(1, .ready(text: "whole", truncated: true)))
        XCTAssertEqual(t.details[key], Detail(rev: 3, state: .ready(text: "whole", truncated: true)))
        t.releaseDetail(item: 1, part: .toolOutput)
        t.apply(update(1, .ready(text: "whole", truncated: true)))
        XCTAssertNil(t.details[key], "closed: a late update doesn't bring it back")
    }

    func testOutdatedAndFailedStayForTheirButtons() {
        var asked: [Int64] = []
        let t = transcript { asked.append($0) }
        t.requestDetail(item: 1, part: .toolOutput)
        t.apply(update(1, .failed(reason: "Gone")))
        XCTAssertEqual(t.details[key]?.state, .failed(reason: "Gone"))
        t.requestDetail(item: 1, part: .toolOutput)
        XCTAssertEqual(asked, [1, 1], "retry asks again")
        t.apply(update(1, .outdated, rev: 4))
        XCTAssertEqual(t.details[key], Detail(rev: 4, state: .outdated))
    }

    func testOutputLinesSplitAtEveryLineEnd() {
        XCTAssertEqual(fullOutputPieces("a\r\nb\n\nc\n"), ["a", "b", "", "c"])
        XCTAssertEqual(fullOutputPieces(""), [""])
    }

    func testAnEightMegabyteLineComesInPieces() {
        let line = String(repeating: "x", count: 8 * 1024 * 1024)
        let pieces = fullOutputPieces(line)
        XCTAssertTrue(pieces.allSatisfy { $0.count <= 2_000 })
        XCTAssertEqual(pieces.reduce(0) { $0 + $1.count }, line.count)
    }

    func testAnArchivedTranscriptAsksNothing() {
        let t = TranscriptState(thread: "t")
        t.requestDetail(item: 1, part: .toolOutput)
        t.apply(update(1, .loading))
        XCTAssertTrue(t.details.isEmpty)
    }
}
