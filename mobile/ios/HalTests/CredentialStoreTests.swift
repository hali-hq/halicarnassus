import Security
import XCTest

@testable import Hal

/// `CredentialStore` over in-memory storage (Android's `CredentialStoreTest`).
final class CredentialStoreTests: XCTestCase {
    private var prefs: MemoryKeyValues!
    private var vault: MemoryVault!
    private var store: CredentialStore!

    override func setUp() {
        prefs = MemoryKeyValues()
        vault = MemoryVault()
        store = CredentialStore(prefs: prefs, vault: vault)
    }

    private func pairing(_ macId: String, device: String = "dev", token: String = "tok") -> Pairing {
        Pairing(
            paths: MacPaths(macId: macId, tailnet: "\(macId).tail.ts.net:7841", lan: "10.0.0.2:7841"),
            deviceId: device, token: token, hostName: "Mac \(macId)")
    }

    private func found() -> ([Pairing], String?) {
        guard case .found(let pairings, let active) = store.load() else {
            XCTFail("unreadable")
            return ([], nil)
        }
        return (pairings, active)
    }

    func testEmpty() {
        let (pairings, active) = found()
        XCTAssertTrue(pairings.isEmpty)
        XCTAssertNil(active)
    }

    func testSavesSeveralInOrderAndTheLastIsActive() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb", token: "secret-b"))
        let (pairings, active) = found()
        XCTAssertEqual(pairings.map(\.paths.macId), ["aa", "bb"])
        XCTAssertEqual(pairings[1].token, "secret-b")
        XCTAssertEqual(pairings[1].paths.lan, "10.0.0.2:7841")
        XCTAssertEqual(active, "bb")
    }

    func testSavingAgainReplacesInPlace() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb"))
        try store.save(pairing("aa", device: "dev2", token: "new"))
        let (pairings, active) = found()
        XCTAssertEqual(pairings.map(\.paths.macId), ["aa", "bb"])
        XCTAssertEqual(pairings[0].deviceId, "dev2")
        XCTAssertEqual(pairings[0].token, "new")
        XCTAssertEqual(active, "aa")
    }

    func testTokensStayOutOfDefaults() throws {
        try store.save(pairing("aa", token: "very-secret"))
        XCTAssertFalse(prefs.values.values.contains { $0.contains("very-secret") })
        XCTAssertFalse(pairing("aa", token: "very-secret").description.contains("very-secret"))
    }

    func testRemoveMovesActiveToTheNext() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb"))
        try store.save(pairing("cc"))
        store.setActive("bb")
        store.remove("bb")
        let (pairings, active) = found()
        XCTAssertEqual(pairings.map(\.paths.macId), ["aa", "cc"])
        XCTAssertEqual(active, "cc")
        XCTAssertNil(vault.tokens["bb"])
    }

    func testRemovingTheLastClearsEverything() throws {
        try store.save(pairing("aa"))
        store.remove("aa")
        XCTAssertTrue(prefs.values.isEmpty)
        XCTAssertTrue(vault.tokens.isEmpty)
    }

    func testMissingTokenIsDropped() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb"))
        vault.tokens["aa"] = nil
        let (pairings, active) = found()
        XCTAssertEqual(pairings.map(\.paths.macId), ["bb"])
        XCTAssertEqual(active, "bb")
    }

    func testTokenForAnotherDeviceIdIsDropped() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb"))
        // Defaults restored from a backup: the device id no longer matches the token.
        prefs.values["mac/aa/device_id"] = "other"
        XCTAssertEqual(found().0.map(\.paths.macId), ["bb"])
    }

    func testLockedKeychainKeepsEverything() throws {
        try store.save(pairing("aa"))
        vault.locked = true
        guard case .unreadable = store.load() else { return XCTFail("should be unreadable") }
        vault.locked = false
        XCTAssertEqual(found().0.map(\.paths.macId), ["aa"])
    }

    func testFailingKeychainKeepsEverything() throws {
        try store.save(pairing("aa"))
        try store.save(pairing("bb"))
        vault.failing = "aa"
        guard case .unreadable(VaultError.failed) = store.load() else {
            return XCTFail("should be unreadable, as a Keychain failure")
        }
        vault.failing = nil
        XCTAssertEqual(found().0.map(\.paths.macId), ["aa", "bb"])
    }

    func testSavePathsOnlyForPairedMacs() throws {
        try store.save(pairing("aa"))
        store.savePaths(MacPaths(macId: "aa", tailnet: nil, lan: "192.168.1.5:7841"))
        store.savePaths(MacPaths(macId: "zz", tailnet: nil, lan: "192.168.1.6:7841"))
        let (pairings, _) = found()
        XCTAssertEqual(pairings[0].paths.lan, "192.168.1.5:7841")
        XCTAssertNil(pairings[0].paths.tailnet)
        XCTAssertNil(prefs.values["mac/zz/lan"])
    }

    func testRejectsIdsThatWouldBreakTheKeys() {
        XCTAssertThrowsError(try store.save(pairing("a,b")))
        XCTAssertThrowsError(try store.save(pairing("a/b")))
        XCTAssertThrowsError(try store.save(pairing("")))
    }
}

private final class MemoryKeyValues: KeyValues {
    var values: [String: String] = [:]

    func get(_ key: String) -> String? { values[key] }

    func write(_ changes: [String: String?]) {
        for (key, value) in changes { values[key] = value }
    }

    func clearAll() { values.removeAll() }
}

private final class MemoryVault: TokenVault {
    var tokens: [String: Data] = [:]
    var locked = false
    /// A Mac whose token read fails (as with errSecMissingEntitlement).
    var failing: String?

    func read(macId: String) throws -> Data? {
        if locked { throw VaultError.later(errSecInteractionNotAllowed) }
        if macId == failing { throw VaultError.failed(errSecMissingEntitlement) }
        return tokens[macId]
    }

    func write(macId: String, data: Data) throws { tokens[macId] = data }

    func delete(macId: String) { tokens[macId] = nil }

    func deleteAll() { tokens.removeAll() }
}
