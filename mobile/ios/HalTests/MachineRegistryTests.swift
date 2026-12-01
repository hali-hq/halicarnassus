import XCTest

@testable import Hal

/// The Hub's bookkeeping (Android's `MachineRegistryTest`).
final class MachineRegistryTests: XCTestCase {
    /// A stand-in for a Machine: an id, and which object it is.
    private final class Mac {
        let id: String
        init(_ id: String) { self.id = id }
    }

    private var registry = MachineRegistry<Mac> { $0.id }

    private var ids: [String] { registry.items.map(\.id) }

    func testPairedMacsGoLastAndAreChosen() {
        registry.put(Mac("a"))
        registry.put(Mac("b"))
        XCTAssertEqual(ids, ["a", "b"])
        XCTAssertEqual(registry.active, "b")
    }

    func testTheSameMacAgainTakesItsPlaceAndHandsBackTheOld() {
        let old = Mac("a")
        registry.put(old)
        registry.put(Mac("b"))
        let again = Mac("a")
        XCTAssertTrue(registry.put(again) === old)
        XCTAssertEqual(ids, ["a", "b"])
        XCTAssertTrue(registry["a"] === again)
        XCTAssertEqual(registry.active, "a")
        XCTAssertNil(registry.put(again), "itself again replaces nothing")
    }

    func testChoosingOnlyTakesPairedMacs() {
        registry.put(Mac("a"))
        registry.put(Mac("b"))
        XCTAssertTrue(registry.select("a"))
        XCTAssertEqual(registry.active, "a")
        XCTAssertFalse(registry.select("z"))
        XCTAssertEqual(registry.active, "a")
    }

    func testRemovingTheChosenMacChoosesTheNextOne() {
        ["a", "b", "c"].forEach { registry.put(Mac($0)) }
        registry.select("b")
        registry.remove("b")
        XCTAssertEqual(ids, ["a", "c"])
        XCTAssertEqual(registry.active, "c")
        registry.remove("c")
        XCTAssertEqual(registry.active, "a")
        registry.remove("a")
        XCTAssertNil(registry.active)
        XCTAssertNil(registry.remove("a"))
    }

    func testResetKeepsTheChosenOneIfThere() {
        registry.reset([Mac("a"), Mac("b"), Mac("a")], chosen: "b")
        XCTAssertEqual(ids, ["a", "b"])
        XCTAssertEqual(registry.active, "b")
        registry.reset([Mac("a")], chosen: "gone")
        XCTAssertEqual(registry.active, "a")
        registry.reset([], chosen: "a")
        XCTAssertNil(registry.active)
    }
}
