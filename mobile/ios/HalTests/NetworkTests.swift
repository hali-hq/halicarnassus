import Network
import XCTest

@testable import Hal

/// Addresses from Bonjour reach the core in the form it checks, and
/// Tailscale's addresses are told apart (Android's `NetworkTest`).
final class NetworkTests: XCTestCase {
    private func canonical(_ text: String) -> String {
        canonicalIpv6(Array(IPv6Address(text)!.rawValue))
    }

    func testIpv6IsWrittenAsRfc5952() {
        XCTAssertEqual(canonical("fd00:0:0:0:0:0:0:1"), "fd00::1")
        XCTAssertEqual(canonical("FD12:3456:789A:0001:0000:0000:0000:0042"), "fd12:3456:789a:1::42")
        // The longest zero run is compressed, the first if tied; a single zero isn't.
        XCTAssertEqual(canonical("fd00:0:1:0:0:0:0:1"), "fd00:0:1::1")
        XCTAssertEqual(canonical("fd00:0:0:1:0:0:0:1"), "fd00:0:0:1::1")
        XCTAssertEqual(canonical("fd00:0:0:1:0:0:1:1"), "fd00::1:0:0:1:1")
        XCTAssertEqual(canonical("fd00:1:2:3:4:5:6:7"), "fd00:1:2:3:4:5:6:7")
        XCTAssertEqual(canonical("fd00:0:2:3:4:5:6:7"), "fd00:0:2:3:4:5:6:7")
        XCTAssertEqual(canonical("::"), "::")
    }

    func testAddressesAreWhatTheCoreTakes() {
        XCTAssertEqual(addrOf([192, 168, 1, 20], port: 7841), "192.168.1.20:7841")
        let v6 = addrOf(Array(IPv6Address("fd00::1")!.rawValue), port: 7841)
        XCTAssertEqual(v6, "[fd00::1]:7841")
        XCTAssertTrue(lanAddrOk(addr: "192.168.1.20:7841"))
        XCTAssertTrue(lanAddrOk(addr: v6!))
        XCTAssertNil(addrOf([1, 2, 3], port: 1))
    }

    func testTailscaleAddresses() {
        XCTAssertTrue(isTailnetAddress([100, 64, 0, 1]))
        XCTAssertTrue(isTailnetAddress([100, 114, 117, 113]))
        XCTAssertTrue(isTailnetAddress([100, 127, 255, 255]))
        XCTAssertFalse(isTailnetAddress([100, 128, 0, 1]))
        XCTAssertFalse(isTailnetAddress([100, 63, 0, 1]))
        XCTAssertFalse(isTailnetAddress([10, 0, 0, 6]))
        XCTAssertTrue(isTailnetAddress(Array(IPv6Address("fd7a:115c:a1e0::1")!.rawValue)))
        XCTAssertFalse(isTailnetAddress(Array(IPv6Address("fd7a:115c:a1e1::1")!.rawValue)))
    }
}
