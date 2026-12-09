import XCTest

@testable import Hal

/// What a tapped notification opens.
final class OpenRequestTests: XCTestCase {
    func testANotificationWithAThreadOpensIt() {
        XCTAssertEqual(
            Hub.OpenRequest.notification(hostId: "mac", threadId: "t1"), .thread(hostId: "mac", threadId: "t1"))
    }

    /// An approval waiting on the computer names no thread: its projects open,
    /// not a thread view with no thread.
    func testANotificationWithNoThreadOpensItsComputer() {
        XCTAssertEqual(Hub.OpenRequest.notification(hostId: "mac", threadId: ""), .computer(hostId: "mac"))
        XCTAssertEqual(Hub.OpenRequest.notification(hostId: "mac", threadId: " "), .computer(hostId: "mac"))
    }
}
