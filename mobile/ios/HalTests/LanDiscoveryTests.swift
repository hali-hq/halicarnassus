import XCTest
import dnssd

@testable import Hal

/// Bonjour discovery end to end: a service advertised here (as a Mac
/// advertises its local-network path) is browsed, its TXT record's id
/// matched, and resolved to an address the core takes. The Simulator uses
/// the Mac's own mDNS, so the address is one of the Mac's.
@MainActor
final class LanDiscoveryTests: XCTestCase {
    func testFindsAWantedMacAndResolvesIt() throws {
        let id = "test\(UInt32.random(in: 0...UInt32.max))"
        var txt = TXTRecordRef()
        TXTRecordCreate(&txt, 0, nil)
        defer { TXTRecordDeallocate(&txt) }
        TXTRecordSetValue(&txt, mdnsIdKey(), UInt8(id.utf8.count), id)
        var registration: DNSServiceRef?
        let port: UInt16 = 47_841
        let error = DNSServiceRegister(
            &registration, 0, 0, "Hal test \(id)", mdnsService(), nil, nil, port.bigEndian,
            TXTRecordGetLength(&txt), TXTRecordGetBytesPtr(&txt), nil, nil)
        XCTAssertEqual(error, DNSServiceErrorType(kDNSServiceErr_NoError))
        let ref = try XCTUnwrap(registration)
        DNSServiceSetDispatchQueue(ref, .main)
        defer { DNSServiceRefDeallocate(ref) }

        let found = expectation(description: "found")
        var addresses: [String] = []
        let discovery = LanDiscovery(
            serviceType: mdnsService(), idKey: mdnsIdKey(), lanAddrOk: { lanAddrOk(addr: $0) },
            found: { macId, addr in
                XCTAssertEqual(macId, id)
                addresses.append(addr)
                if addresses.count == 1 { found.fulfill() }
            },
            lost: { _ in })
        discovery.update(browse: true, macIds: [id])
        wait(for: [found], timeout: 20)
        XCTAssertTrue(addresses[0].hasSuffix(":\(port)"), addresses[0])
        XCTAssertEqual(discovery.addressOf(id), addresses[0])
        discovery.update(browse: false, macIds: [])
        XCTAssertNil(discovery.addressOf(id))
    }
}
