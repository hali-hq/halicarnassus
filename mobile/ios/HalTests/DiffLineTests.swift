@testable import Hal
import XCTest

final class DiffLineTests: XCTestCase {
    func testAddedAndRemovedLinesAreColouredAndHeadersAreNot() {
        XCTAssertEqual(DiffLine("+Restart after a merge."), .added)
        XCTAssertEqual(DiffLine("-| `all` | Ask first. |"), .removed)
        XCTAssertEqual(DiffLine("+"), .added)
        XCTAssertEqual(DiffLine("-- `db/legacy/`"), .removed)
        XCTAssertEqual(DiffLine("+++ b/AGENTS.md"), .other)
        XCTAssertEqual(DiffLine("--- a/AGENTS.md"), .other)
        XCTAssertEqual(DiffLine("@@ -1,3 +1,3 @@"), .other)
        XCTAssertEqual(DiffLine("# Hunk 1"), .other)
        XCTAssertEqual(DiffLine(" 2. Run the tests."), .other)
        XCTAssertEqual(DiffLine(""), .other)
    }

    func testEveryLineIsKept() {
        let code = "# Hunk 1\n-old\n+new\n\n same"
        XCTAssertEqual(String(DiffLine.text(code).characters), code)
    }
}
