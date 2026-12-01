import Foundation
import Security

/// What `CredentialStore.load` found.
enum Stored {
    /// Every paired Mac, in the order they were paired, and the one last chosen.
    case found(pairings: [Pairing], active: String?)
    /// It's there but couldn't be read just now: kept, try again. The error
    /// is a `VaultError`: `.later` while the device is locked, `.failed` for
    /// anything else the Keychain said.
    case unreadable(Error)
}

/// A Mac this device is paired with, and where it can be reached.
struct Pairing: CustomStringConvertible, CustomDebugStringConvertible {
    var paths: MacPaths
    var deviceId: String
    var token: String
    var hostName: String

    /// Never the token: this may end up in a log or a crash report.
    var description: String {
        "Pairing(paths: \(paths), deviceId: \(deviceId), hostName: \(hostName))"
    }
    var debugDescription: String { description }
}

/// Plain key/value storage: the app's defaults, or a dictionary in tests.
protocol KeyValues {
    func get(_ key: String) -> String?
    /// Sets (or, for nil, removes) every key at once.
    func write(_ changes: [String: String?])
    func clearAll()
}

/// Where the device tokens live: the Keychain, or a dictionary in tests.
protocol TokenVault {
    /// The token kept for `macId`, if any. Throws `VaultError.later` while
    /// the device is locked, and `VaultError.failed` for any other refusal.
    func read(macId: String) throws -> Data?
    func write(macId: String, data: Data) throws
    func delete(macId: String)
    func deleteAll()
}

enum VaultError: Error {
    /// It can't be read now (the device is locked): keep it, try again.
    case later(OSStatus)
    /// The Keychain refused for another reason. Reading, it may still work
    /// later (it fails now and then on real devices), so it's kept too.
    case failed(OSStatus)
}

/// Keeps the pairings, one per Mac (by its id), plus which one was last
/// chosen, in the same layout as Android's `CredentialStore`. Each device
/// token is in the Keychain, readable only on this device once it has been
/// unlocked since it started (so it isn't in backups, nor moved to another
/// phone); the rest is plain defaults. The token's Keychain entry also
/// holds its device id: a token that doesn't match its Mac's device id
/// (defaults restored from a backup onto a phone that paired again since)
/// is dropped, as Android's AAD check does.
final class CredentialStore: @unchecked Sendable {
    private let prefs: KeyValues
    private let vault: TokenVault

    init(prefs: KeyValues, vault: TokenVault) {
        self.prefs = prefs
        self.vault = vault
    }

    /// The app's store: its own defaults suite and the Keychain.
    static func standard() -> CredentialStore {
        CredentialStore(
            prefs: DefaultsKeyValues(suite: "pairing"),
            vault: KeychainVault(service: "com.halicarnassus.ios.device-token"))
    }

    /// Off the main thread: the Keychain can be slow.
    func load() -> Stored {
        let ids = hostIds()
        if ids.isEmpty { return .found(pairings: [], active: nil) }
        var found: [Pairing] = []
        var broken: [String] = []
        for id in ids {
            switch read(id) {
            case .ok(let pairing): found.append(pairing)
            case .broken: broken.append(id)
            case .later(let error): return .unreadable(error)
            }
        }
        broken.forEach(remove)
        let active =
            prefs.get(Key.active).flatMap { id in found.contains { $0.paths.macId == id } ? id : nil }
            ?? found.first?.paths.macId
        return .found(pairings: found, active: active)
    }

    private enum Read {
        case ok(Pairing)
        /// It will never open: dropped.
        case broken
        /// A hiccup: keep it, try again.
        case later(Error)
    }

    private func read(_ macId: String) -> Read {
        guard let deviceId = prefs.get(Key.of(macId, Key.deviceId)) else { return .broken }
        let data: Data?
        do {
            data = try vault.read(macId: macId)
        } catch {
            // Kept either way: the Keychain fails now and then on a real device
            // (errSecMissingEntitlement, errSecNotAvailable early after launch
            // or under memory pressure), and deleting the item would lose a
            // good pairing for good. The screen offers to forget it instead.
            return .later(error)
        }
        guard let data, let sealed = try? JSONDecoder().decode(SealedToken.self, from: data),
            sealed.deviceId == deviceId
        else { return .broken }
        let paths = MacPaths(
            macId: macId, tailnet: prefs.get(Key.of(macId, Key.tailnet)),
            lan: prefs.get(Key.of(macId, Key.lan)))
        return .ok(
            Pairing(
                paths: paths, deviceId: deviceId, token: sealed.token,
                hostName: prefs.get(Key.of(macId, Key.hostName)) ?? macId))
    }

    /// Keep `pairing`: the same Mac again replaces its entry where it is, a
    /// new one goes last. Either way it becomes the chosen one.
    func save(_ pairing: Pairing) throws {
        let macId = pairing.paths.macId
        guard Self.validId(macId) else { throw StoreError.notAMacId }
        let sealed = try JSONEncoder().encode(
            SealedToken(deviceId: pairing.deviceId, token: pairing.token))
        try vault.write(macId: macId, data: sealed)
        let ids = hostIds()
        var changes = pathChanges(pairing.paths)
        changes[Key.of(macId, Key.deviceId)] = pairing.deviceId
        changes[Key.of(macId, Key.hostName)] = pairing.hostName
        changes[Key.hosts] = (ids.contains(macId) ? ids : ids + [macId]).joined(separator: Key.separator)
        changes[Key.active] = macId
        prefs.write(changes)
    }

    /// Where a paired Mac can be reached now (not secret: it changes).
    func savePaths(_ paths: MacPaths) {
        guard hostIds().contains(paths.macId) else { return }
        prefs.write(pathChanges(paths))
    }

    /// Remember which Mac the user chose (if it's paired).
    func setActive(_ macId: String) {
        if hostIds().contains(macId) { prefs.write([Key.active: macId]) }
    }

    /// Forget one Mac; the others stay, and if it was the chosen one the next
    /// along is. Forgetting the last clears everything.
    func remove(_ macId: String) {
        let ids = hostIds()
        guard let index = ids.firstIndex(of: macId) else { return }
        let rest = ids.filter { $0 != macId }
        if rest.isEmpty { return clear() }
        vault.delete(macId: macId)
        var changes: [String: String?] = [:]
        for field in Key.fields { changes[Key.of(macId, field)] = .some(nil) }
        changes[Key.hosts] = rest.joined(separator: Key.separator)
        if prefs.get(Key.active) == macId {
            changes[Key.active] = index < rest.count ? rest[index] : rest.last
        }
        prefs.write(changes)
    }

    /// Forget every Mac.
    func clear() {
        prefs.clearAll()
        vault.deleteAll()
    }

    private func hostIds() -> [String] {
        var seen = Set<String>()
        return (prefs.get(Key.hosts) ?? "").split(separator: Key.separator).map(String.init)
            .filter { !$0.isEmpty && seen.insert($0).inserted }
    }

    private func pathChanges(_ paths: MacPaths) -> [String: String?] {
        [Key.of(paths.macId, Key.tailnet): paths.tailnet, Key.of(paths.macId, Key.lan): paths.lan]
    }

    /// Ids are what the core checked (hex); nothing that could break the list or the keys.
    static func validId(_ macId: String) -> Bool {
        !macId.isEmpty && macId.allSatisfy { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" }
    }

    enum StoreError: Error {
        case notAMacId
    }

    /// What the Keychain holds per Mac.
    private struct SealedToken: Codable {
        var deviceId: String
        var token: String
    }

    enum Key {
        static let hosts = "hosts"
        static let active = "active"
        static let separator = ","
        static let tailnet = "tailnet"
        static let lan = "lan"
        static let deviceId = "device_id"
        static let hostName = "host_name"
        static let fields = [tailnet, lan, deviceId, hostName]

        static func of(_ macId: String, _ field: String) -> String { "mac/\(macId)/\(field)" }
    }
}

/// `KeyValues` in a `UserDefaults` suite of the app's own.
final class DefaultsKeyValues: KeyValues {
    private let suite: String
    private let defaults: UserDefaults

    init(suite: String) {
        self.suite = suite
        defaults = UserDefaults(suiteName: suite) ?? .standard
    }

    func get(_ key: String) -> String? { defaults.string(forKey: key) }

    func write(_ changes: [String: String?]) {
        for (key, value) in changes {
            if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        }
    }

    func clearAll() { defaults.removePersistentDomain(forName: suite) }
}

/// `TokenVault` in the Keychain: one generic password per Mac.
final class KeychainVault: TokenVault {
    private let service: String

    init(service: String) { self.service = service }

    private func query(_ macId: String?) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
        ]
        if let macId { query[kSecAttrAccount as String] = macId }
        return query
    }

    func read(macId: String) throws -> Data? {
        var query = query(macId)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        switch status {
        case errSecSuccess: return result as? Data
        case errSecItemNotFound: return nil
        // Locked since it started (or another time it may not be read).
        case errSecInteractionNotAllowed: throw VaultError.later(status)
        default: throw VaultError.failed(status)
        }
    }

    func write(macId: String, data: Data) throws {
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        var status = SecItemUpdate(query(macId) as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query(macId).merging(attributes) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw VaultError.failed(status) }
    }

    func delete(macId: String) {
        SecItemDelete(query(macId) as CFDictionary)
    }

    func deleteAll() {
        SecItemDelete(query(nil) as CFDictionary)
    }
}
