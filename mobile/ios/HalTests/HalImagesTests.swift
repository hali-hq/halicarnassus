import XCTest

@testable import Hal

@MainActor
final class HalImagesTests: XCTestCase {
    func testThumbnailsAreAskedForInAFewSizes() {
        XCTAssertEqual(HalImages.asked(360, true), 512)
        XCTAssertEqual(HalImages.asked(200, true), 256)
        XCTAssertEqual(HalImages.asked(1024, true), 1024)
        // Past the largest, or not a thumbnail: the whole picture.
        XCTAssertNil(HalImages.asked(1500, true))
        XCTAssertNil(HalImages.asked(200, false))
    }

    func testAThumbnailIsCachedApartFromTheWholePicture() {
        let whole = HalImages.file("f:1", hostId: "mac", maxPx: nil)
        let small = HalImages.file("f:1", hostId: "mac", maxPx: 512)
        XCTAssertNotNil(whole)
        XCTAssertNotEqual(whole, small)
        XCTAssertEqual(whole?.deletingLastPathComponent(), small?.deletingLastPathComponent())
    }
}
