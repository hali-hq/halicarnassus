import Darwin
import Foundation
import Network
import dnssd

/// What the phone's networks allow, for the core to pick a path (Android's
/// `NetworkWatch`): whether it's on a local network (Wi-Fi or Ethernet) and
/// whether Tailscale is up. Every interface counts, not just the one the
/// default route takes: with Tailscale on, that's the VPN's, and the Wi-Fi
/// under it still reaches the Mac directly.
///
/// Reports on the main actor, only when something changed, and nothing
/// before the first answer (reporting "none" first would flash the Mac as
/// unreachable at every start).
final class NetworkWatch: @unchecked Sendable {
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "hal-network")
    private let onChange: @MainActor (_ onLan: Bool, _ onTailnet: Bool) -> Void
    /// Main actor only.
    private var last: (Bool, Bool)?

    init(onChange: @escaping @MainActor (_ onLan: Bool, _ onTailnet: Bool) -> Void) {
        self.onChange = onChange
    }

    func start() {
        guard monitor.queue == nil else { return }
        monitor.pathUpdateHandler = { [weak self] path in
            let up = path.status == .satisfied
            let onLan = up && path.availableInterfaces.contains { $0.type == .wifi || $0.type == .wiredEthernet }
            // On the monitor's queue: reading the interfaces is quick, but not
            // for the main thread to wait on.
            let onTailnet = up && hasTailnetAddress()
            Task { @MainActor [weak self] in self?.report(onLan, onTailnet) }
        }
        monitor.start(queue: queue)
    }

    @MainActor private func report(_ onLan: Bool, _ onTailnet: Bool) {
        if let last, last == (onLan, onTailnet) { return }
        last = (onLan, onTailnet)
        onChange(onLan, onTailnet)
    }
}

/// Whether an interface that's up has a Tailscale address (100.64.0.0/10 or
/// fd7a:115c:a1e0::/48): any VPN won't do, the tailnet's names only resolve,
/// and its Macs only answer, on Tailscale's. On iOS, Tailscale is a VPN with
/// a `utun` interface carrying that address.
func hasTailnetAddress() -> Bool {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0, let first = list else { return false }
    defer { freeifaddrs(list) }
    for entry in sequence(first: first, next: { $0.pointee.ifa_next }) {
        let flags = Int32(entry.pointee.ifa_flags)
        guard flags & IFF_UP != 0, let addr = entry.pointee.ifa_addr else { continue }
        if let bytes = addressBytes(addr), isTailnetAddress(bytes) { return true }
    }
    return false
}

/// The raw address in a `sockaddr` (4 bytes for IPv4, 16 for IPv6), else nil.
func addressBytes(_ addr: UnsafePointer<sockaddr>) -> [UInt8]? {
    switch Int32(addr.pointee.sa_family) {
    case AF_INET:
        return addr.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { sin in
            withUnsafeBytes(of: sin.pointee.sin_addr) { Array($0) }
        }
    case AF_INET6:
        return addr.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { sin6 in
            withUnsafeBytes(of: sin6.pointee.sin6_addr) { Array($0) }
        }
    default:
        return nil
    }
}

/// Whether `bytes` (an IPv4 or IPv6 address) is in Tailscale's ranges.
func isTailnetAddress(_ bytes: [UInt8]) -> Bool {
    switch bytes.count {
    case 4: bytes[0] == 100 && bytes[1] & 0xC0 == 0x40
    case 16: bytes.starts(with: [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0])
    default: false
    }
}

/// Canonical `<ip>:<port>`, as the core checks it (IPv6 in brackets, RFC 5952).
func addrOf(_ bytes: [UInt8], port: UInt16) -> String? {
    switch bytes.count {
    case 4: "\(bytes.map(String.init).joined(separator: ".")):\(port)"
    case 16: "[\(canonicalIpv6(bytes))]:\(port)"
    default: nil
    }
}

/// An IPv6 address as RFC 5952 writes it (and Rust's `Ipv6Addr` prints it):
/// lowercase, no leading zeros, the longest run of two or more zero groups
/// as `::` (the first such run on a tie).
func canonicalIpv6(_ bytes: [UInt8]) -> String {
    precondition(bytes.count == 16)
    let groups = (0..<8).map { UInt16(bytes[2 * $0]) << 8 | UInt16(bytes[2 * $0 + 1]) }
    var best = (start: -1, length: 0)
    var i = 0
    while i < 8 {
        guard groups[i] == 0 else {
            i += 1
            continue
        }
        var j = i
        while j < 8 && groups[j] == 0 { j += 1 }
        if j - i > best.length { best = (i, j - i) }
        i = j
    }
    func hex(_ range: Range<Int>) -> String { range.map { String(groups[$0], radix: 16) }.joined(separator: ":") }
    if best.length < 2 { return hex(0..<8) }
    return "\(hex(0..<best.start))::\(hex((best.start + best.length)..<8))"
}

/// Finds the paired Macs on the local network with Bonjour (Android's
/// `LanDiscovery`): one browse for every Mac (the Hub's), for the core's
/// service type, reading each answer's TXT record for the Mac's id, and
/// resolving the answers of Macs it wants to an address the core takes
/// (`lan_addr_ok`; the core checks again, so a forged answer can't point the
/// app elsewhere).
///
/// Runs only while asked to (the app on screen): browsing costs battery.
/// Browsing is also what asks for Local Network access the first time; while
/// the user hasn't answered (or said no), the browser waits and finds
/// nothing, and nothing here treats that as an error.
@MainActor
final class LanDiscovery {
    private let serviceType: String
    private let idKey: String
    private let lanAddrOk: (String) -> Bool
    /// A wanted Mac (by id) answered at `addr`.
    private let found: (_ macId: String, _ addr: String) -> Void
    /// The wanted Mac's answer went away.
    private let lost: (_ macId: String) -> Void

    private var wanted: Set<String> = []
    private var browser: NWBrowser?
    /// Every answer while browsing, by its endpoint: the Mac id its TXT
    /// record gave and, once resolved, its usable address (nil: not yet, or
    /// none the core takes).
    private var seen: [NWEndpoint: (id: String, addr: String?)] = [:]
    private var resolving: [NWEndpoint: BonjourResolve] = [:]

    init(
        serviceType: String, idKey: String, lanAddrOk: @escaping (String) -> Bool,
        found: @escaping (_ macId: String, _ addr: String) -> Void,
        lost: @escaping (_ macId: String) -> Void
    ) {
        self.serviceType = serviceType
        self.idKey = idKey
        self.lanAddrOk = lanAddrOk
        self.found = found
        self.lost = lost
    }

    /// Browse (when `browse`, for any of `macIds`) or stop. A Mac newly
    /// wanted that already answered is reported at once, or resolved now.
    func update(browse: Bool, macIds: Set<String>) {
        let added = macIds.subtracting(wanted)
        wanted = macIds
        guard browse, !macIds.isEmpty else { return stop() }
        guard browser != nil else { return start() }
        for id in added {
            if let addr = addressOf(id) { found(id, addr) }
        }
        for (endpoint, answer) in seen where added.contains(answer.id) && answer.addr == nil {
            resolve(endpoint)
        }
    }

    /// Where Mac `macId` last answered, if it has while browsing.
    func addressOf(_ macId: String) -> String? {
        seen.values.first { $0.id == macId && $0.addr != nil }?.addr
    }

    private func start() {
        let browser = NWBrowser(
            for: .bonjourWithTXTRecord(type: serviceType, domain: nil), using: .tcp)
        browser.stateUpdateHandler = { [weak self, weak browser] state in
            // Waiting (no network, or Local Network access not granted yet)
            // sorts itself out. Failed: start again on the next update.
            guard case .failed = state else { return }
            MainActor.assumeIsolated {
                guard let self, let browser, self.browser === browser else { return }
                browser.cancel()
                self.browser = nil
                self.forgetAll()
            }
        }
        browser.browseResultsChangedHandler = { [weak self, weak browser] _, changes in
            MainActor.assumeIsolated {
                guard let self, let browser, self.browser === browser else { return }
                self.apply(changes)
            }
        }
        self.browser = browser
        browser.start(queue: .main)
    }

    private func stop() {
        browser?.cancel()
        browser = nil
        forgetAll()
    }

    private func forgetAll() {
        resolving.values.forEach { $0.cancel() }
        resolving.removeAll()
        seen.removeAll()
    }

    private func apply(_ changes: Set<NWBrowser.Result.Change>) {
        for change in changes {
            switch change {
            case .added(let result):
                add(result)
            case .changed(old: let old, new: let new, flags: _):
                // A new TXT record (another Mac on the same name, say): start over.
                if old.endpoint != new.endpoint || old.metadata != new.metadata {
                    remove(old.endpoint)
                    add(new)
                }
            case .removed(let result):
                remove(result.endpoint)
            case .identical:
                break
            @unknown default:
                break
            }
        }
    }

    private func add(_ result: NWBrowser.Result) {
        guard case .bonjour(let txt) = result.metadata, let id = txt[idKey], !id.isEmpty else { return }
        seen[result.endpoint] = (id, nil)
        if wanted.contains(id) { resolve(result.endpoint) }
    }

    private func remove(_ endpoint: NWEndpoint) {
        resolving.removeValue(forKey: endpoint)?.cancel()
        guard let (id, addr) = seen.removeValue(forKey: endpoint) else { return }
        if addr != nil && wanted.contains(id) && addressOf(id) == nil { lost(id) }
    }

    private func resolve(_ endpoint: NWEndpoint) {
        guard resolving[endpoint] == nil,
            case .service(let name, let type, let domain, let interface) = endpoint
        else { return }
        let resolve = BonjourResolve(
            name: name, type: type, domain: domain, interfaceIndex: interface.map { UInt32($0.index) } ?? 0,
            usable: lanAddrOk
        ) { [weak self] addr in
            self?.resolved(endpoint, addr: addr)
        }
        resolving[endpoint] = resolve
        resolve.start()
    }

    private func resolved(_ endpoint: NWEndpoint, addr: String?) {
        resolving[endpoint] = nil
        guard let answer = seen[endpoint] else { return }
        seen[endpoint] = (answer.id, addr)
        if let addr, wanted.contains(answer.id) { found(answer.id, addr) }
    }
}

/// One Bonjour answer resolved to an address the core takes, with the
/// system's DNS-SD API (Network has no resolve that doesn't connect): the
/// service's host and port, then the host's addresses as they come. A host
/// has several (link-local and global IPv6 ones, which the core refuses,
/// among them), and they come in any order: it waits for one `usable` says
/// the core takes, preferring IPv4 among those that came together. Calls
/// back once on the main queue, with that address, or nil when none came
/// before the timeout, unless cancelled.
@MainActor
final class BonjourResolve {
    private let name: String
    private let type: String
    private let domain: String
    private let interfaceIndex: UInt32
    private let usable: (String) -> Bool
    private var done: ((String?) -> Void)?
    private var service: DNSServiceRef?
    private var addrInfo: DNSServiceRef?
    private var port: UInt16 = 0
    /// The usable addresses so far: it finishes once a batch brings one.
    private var batch: [[UInt8]] = []
    /// Keeps this alive while a query may still call back into it.
    private var keepAlive: Unmanaged<BonjourResolve>?

    init(
        name: String, type: String, domain: String, interfaceIndex: UInt32,
        usable: @escaping (String) -> Bool, done: @escaping (String?) -> Void
    ) {
        self.usable = usable
        self.name = name
        self.type = type
        self.domain = domain
        self.interfaceIndex = interfaceIndex
        self.done = done
    }

    func start() {
        let context = Unmanaged.passRetained(self)
        keepAlive = context
        var ref: DNSServiceRef?
        let error = DNSServiceResolve(
            &ref, 0, interfaceIndex, name, type, domain,
            { _, _, interfaceIndex, error, _, host, port, _, _, context in
                guard let context else { return }
                let resolve = Unmanaged<BonjourResolve>.fromOpaque(context).takeUnretainedValue()
                let host = host.map { String(cString: $0) }
                MainActor.assumeIsolated {
                    resolve.gotService(error: error, host: host, port: UInt16(bigEndian: port), interfaceIndex: interfaceIndex)
                }
            }, context.toOpaque())
        guard error == kDNSServiceErr_NoError, let ref else { return finish() }
        service = ref
        DNSServiceSetDispatchQueue(ref, .main)
        // A Mac that went quiet mid-answer: give up rather than wait for good.
        DispatchQueue.main.asyncAfter(deadline: .now() + .seconds(10)) { [weak self] in
            MainActor.assumeIsolated { self?.finish() }
        }
    }

    func cancel() {
        done = nil
        finish()
    }

    private func gotService(error: DNSServiceErrorType, host: String?, port: UInt16, interfaceIndex: UInt32) {
        guard done != nil, addrInfo == nil else { return }
        guard error == kDNSServiceErr_NoError, let host else { return finish() }
        self.port = port
        var ref: DNSServiceRef?
        let error = DNSServiceGetAddrInfo(
            &ref, 0, interfaceIndex, DNSServiceProtocol(kDNSServiceProtocol_IPv4 | kDNSServiceProtocol_IPv6), host,
            { _, flags, _, error, _, addr, _, context in
                guard let context else { return }
                let resolve = Unmanaged<BonjourResolve>.fromOpaque(context).takeUnretainedValue()
                // Without the Add flag, an address went away: not one to take.
                let added = flags & DNSServiceFlags(kDNSServiceFlagsAdd) != 0
                let bytes = error == kDNSServiceErr_NoError && added ? addr.flatMap(addressBytes) : nil
                let more = flags & DNSServiceFlags(kDNSServiceFlagsMoreComing) != 0
                MainActor.assumeIsolated { resolve.gotAddress(bytes, more: more) }
            }, keepAlive?.toOpaque())
        guard error == kDNSServiceErr_NoError, let ref else { return finish() }
        addrInfo = ref
        DNSServiceSetDispatchQueue(ref, .main)
    }

    /// `more`: further answers are queued already. Without it, this batch
    /// is all there is for now (but A and AAAA answers may still come apart).
    private func gotAddress(_ bytes: [UInt8]?, more: Bool) {
        if let bytes, let addr = addrOf(bytes, port: port), usable(addr) { batch.append(bytes) }
        if !more && !batch.isEmpty { finish() }
    }

    /// Stop both queries and call back, once.
    private func finish() {
        if let service { DNSServiceRefDeallocate(service) }
        if let addrInfo { DNSServiceRefDeallocate(addrInfo) }
        service = nil
        addrInfo = nil
        let done = done
        self.done = nil
        // No query can call back now: let go.
        keepAlive?.release()
        keepAlive = nil
        // IPv4 first.
        let best = batch.first { $0.count == 4 } ?? batch.first
        done?(best.flatMap { addrOf($0, port: port) })
    }
}
