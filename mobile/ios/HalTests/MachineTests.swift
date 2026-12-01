import XCTest

@testable import Hal

/// A disposed `Machine` lets go of its core: the core holds the platform
/// bridge, so a bridge still holding the core (or the transport, which
/// holds it too) would keep both alive for good.
@MainActor
final class MachineTests: XCTestCase {
    private final class Owner: MachineOwner {
        func paired(_ machine: Machine, pairing: Pairing) {}
        func pathsChanged(_ machine: Machine, paths: MacPaths) {}
        func unpair(_ machine: Machine) {}
    }

    func testDisposedMachineFreesItsCore() async throws {
        let owner = Owner()
        weak var machine: Machine?
        weak var client: HalClient?
        do {
            let live = Machine(owner: owner, deviceName: "test", saved: nil)
            machine = live
            client = live.client
            // Something for the core to do: it changes state and wakes the bridge.
            live.networkChanged(onLan: true, onTailnet: false)
            live.lanFound("10.0.0.2:7841")
            live.dispose()
        }
        // The changes task ends once the wakes stream is finished.
        for _ in 0..<50 where machine != nil || client != nil {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertNil(machine, "the disposed machine is still alive")
        XCTAssertNil(client, "the disposed machine's core is still alive")
    }

    func testEachMachineIsANewInstance() {
        let owner = Owner()
        let a = Machine(owner: owner, deviceName: "test", saved: nil)
        let b = Machine(owner: owner, deviceName: "test", saved: nil)
        XCTAssertNotEqual(a.instanceId, b.instanceId)
        a.dispose()
        b.dispose()
    }
}
