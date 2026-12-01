import XCTest

@testable import Hal

/// A disposed `MacConnection` lets go of its core: the core holds the
/// platform bridge, so a bridge still holding the core (or the transport,
/// which holds it too) would keep both alive for good.
@MainActor
final class MacConnectionTests: XCTestCase {
    private final class Owner: MacConnectionOwner {
        func paired(_ connection: MacConnection, pairing: Pairing) {}
        func pathsChanged(_ connection: MacConnection, paths: MacPaths) {}
    }

    func testDisposedConnectionFreesItsCore() async throws {
        let owner = Owner()
        weak var connection: MacConnection?
        weak var client: HalClient?
        do {
            let live = MacConnection(owner: owner, deviceName: "test", saved: nil)
            connection = live
            client = live.client
            // Something for the core to do: it changes state and wakes the bridge.
            live.networkChanged(onLan: true, onTailnet: false)
            live.dispose()
        }
        // The changes task ends once the wakes stream is finished.
        for _ in 0..<50 where connection != nil || client != nil {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertNil(connection, "the disposed connection is still alive")
        XCTAssertNil(client, "the disposed connection's core is still alive")
    }
}
