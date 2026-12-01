import Foundation
import Observation

/// What a `MacConnection` tells the app about.
@MainActor
protocol MacConnectionOwner: AnyObject {
    /// Pairing worked: keep it.
    func paired(_ connection: MacConnection, pairing: Pairing)
    /// The paired Mac's paths changed: keep these.
    func pathsChanged(_ connection: MacConnection, paths: MacPaths)
}

/// One Mac: its own Rust core (`HalClient`) plus what it needs from iOS (TCP
/// sockets, a timer). Android's `Machine`, so far only as much as pairing
/// and the project list need.
///
/// The core calls `wake` when something changed; one task takes the changes
/// off the main actor (the core parses markdown there) and applies them on
/// it, at most once a frame however fast a reply streams.
@MainActor
@Observable
final class MacConnection {
    private(set) var connection: ConnectionState = .notPaired
    private(set) var projects: [ProjectInfo] = []
    /// The Mac's name and id once paired (never the token).
    private(set) var pairing: Pairing?
    /// Something the user should know that isn't the connection.
    var problem: String?

    /// The pairing link being tried, while pairing.
    private(set) var pairingWith: PairingInfo?

    @ObservationIgnored private weak var owner: MacConnectionOwner?
    @ObservationIgnored private let platform: PlatformBridge
    /// Internal for the tests (a disposed connection lets go of its core).
    @ObservationIgnored let client: HalClient
    @ObservationIgnored private let transport: SocketTransport
    @ObservationIgnored private var started = false
    @ObservationIgnored private var disposed = false
    /// Takes and applies the changes each wake announces.
    @ObservationIgnored private var changesTask: Task<Void, Never>?

    init(owner: MacConnectionOwner, deviceName: String, saved: Pairing?) {
        self.owner = owner
        pairing = saved
        platform = PlatformBridge()
        #if DEBUG
            // Debug builds also take test hosts outside the tailnet's rules
            // (the Simulator reaches the fake host on loopback).
            let anyHost = true
        #else
            let anyHost = false
        #endif
        client = HalClient(
            platform: platform, deviceName: deviceName, notificationsOnly: false, anyHost: anyHost)
        transport = SocketTransport(client: client)
        // Conflated: a wake while a take is under way makes one more take.
        let (wakes, wake) = AsyncStream.makeStream(of: Void.self, bufferingPolicy: .bufferingNewest(1))
        platform.attach(self, client: client, transport: transport, wake: wake)
        changesTask = Task { @MainActor [weak self, client] in
            for await _ in wakes {
                // Off the main actor: it parses changed messages' markdown.
                let changes = await Task.detached { client.takeChanges() }.value
                guard let self, !self.disposed else { return }
                self.apply(changes)
                try? await Task.sleep(for: .milliseconds(16))
            }
        }
    }

    /// The Mac's id: the saved one, else the one being paired with.
    var hostId: String { pairing?.paths.macId ?? pairingWith?.paths.macId ?? "" }

    func networkChanged(onLan: Bool, onTailnet: Bool) {
        guard !disposed else { return }
        client.networkChanged(onLan: onLan, onTailnet: onTailnet)
    }

    /// The app came on screen.
    func resume() {
        guard !disposed else { return }
        if !started, let saved = pairing {
            started = true
            client.setServer(
                paths: saved.paths,
                credentials: .device(deviceId: saved.deviceId, token: Secret(text: saved.token)))
        } else {
            client.resume()
        }
    }

    /// The app left the screen.
    func pause() {
        guard !disposed else { return }
        client.pause()
    }

    /// Pair with the Mac a pairing link names.
    func pair(_ link: PairingInfo) {
        guard !disposed else { return }
        pairingWith = link
        started = true
        client.setServer(paths: link.paths, credentials: .pairingCode(code: link.code))
    }

    /// The user compared the pairing codes on both screens.
    func confirmPairing(_ matches: Bool) {
        guard !disposed else { return }
        client.confirmPairing(matches: matches)
    }

    func retry() {
        guard !disposed else { return }
        client.retryNow()
    }

    /// Call `done` on the main queue once the sockets closed so far are
    /// closed (`pause` closes them on their own queues).
    func whenClosed(_ done: @escaping @Sendable () -> Void) {
        transport.whenClosed(done)
    }

    /// Hang up for good and let go of the core.
    func dispose() {
        guard !disposed else { return }
        disposed = true
        client.forget()
        platform.detach()
        changesTask?.cancel()
        changesTask = nil
        transport.closeAll()
    }

    /// Saving the pairing failed: say so (it's kept for this run).
    func pairingNotSaved(_ why: String) {
        problem = "\(Strings.pairingNotSaved) \(why)"
    }

    // What the platform bridge hands over, on the main actor.

    fileprivate func apply(_ changes: Changes) {
        guard !disposed else { return }
        if let state = changes.connection { connection = state }
        if let projects = changes.projects { self.projects = projects }
    }

    fileprivate func didPair(_ pairing: Pairing) {
        guard !disposed else { return }
        self.pairing = pairing
        pairingWith = nil
        owner?.paired(self, pairing: pairing)
    }

    fileprivate func didChangePaths(_ paths: MacPaths) {
        guard !disposed, var now = pairing, now.paths.macId == paths.macId else { return }
        now.paths = paths
        pairing = now
        owner?.pathsChanged(self, paths: paths)
    }
}

/// What the core asks of the app (`Platform`). Its calls come on whichever
/// thread called into the core, and none may call back into it before
/// returning: these hand everything to a queue, a timer or the main actor.
private final class PlatformBridge: Platform, @unchecked Sendable {
    private let lock = NSLock()
    private weak var owner: MacConnection?
    private var client: HalClient?
    private var transport: SocketTransport?
    private var timer: DispatchWorkItem?
    private var wakes: AsyncStream<Void>.Continuation?
    private var detached = false

    func attach(
        _ owner: MacConnection, client: HalClient, transport: SocketTransport,
        wake: AsyncStream<Void>.Continuation
    ) {
        lock.withLock {
            self.owner = owner
            self.client = client
            self.transport = transport
            wakes = wake
        }
    }

    /// Nothing more reaches the core or the owner. Breaks the cycles through
    /// the core, which holds this bridge: bridge → client, and bridge →
    /// transport → client.
    func detach() {
        let wake: AsyncStream<Void>.Continuation? = lock.withLock {
            detached = true
            timer?.cancel()
            timer = nil
            client = nil
            transport = nil
            defer { wakes = nil }
            return wakes
        }
        wake?.finish()
    }

    private var live: (HalClient, SocketTransport)? {
        lock.withLock {
            guard !detached, let client, let transport else { return nil }
            return (client, transport)
        }
    }

    // Only ever an address that passed the core's checks (a pairing link, a
    // Bonjour answer, the paired Mac's Tailscale name). A plain TCP
    // connection: the core speaks WebSocket over it, encrypted end to end.
    func openSocket(conn: UInt64, host: String, port: UInt16) {
        live?.1.open(conn: conn, host: host, port: port)
    }

    func sendBytes(conn: UInt64, bytes: Data) {
        live?.1.send(conn: conn, bytes: bytes)
    }

    func closeSocket(conn: UInt64) {
        live?.1.close(conn: conn)
    }

    func setTimer(timer id: UInt64, delayMs: UInt64) {
        let item = DispatchWorkItem { [weak self] in self?.live?.0.onTimer(timer: id) }
        lock.withLock {
            guard !detached else { return }
            timer?.cancel()
            timer = item
        }
        DispatchQueue.main.asyncAfter(
            deadline: .now() + .milliseconds(Int(clamping: delayMs)), execute: item)
    }

    func paired(paths: MacPaths, deviceId: String, token: Secret, hostName: String) {
        let pairing = Pairing(
            paths: paths, deviceId: deviceId, token: token.reveal(), hostName: hostName)
        Task { @MainActor [weak self] in self?.lock.withLock { self?.owner }?.didPair(pairing) }
    }

    func pathsChanged(paths: MacPaths) {
        Task { @MainActor [weak self] in
            self?.lock.withLock { self?.owner }?.didChangePaths(paths)
        }
    }

    func wake() {
        _ = lock.withLock { wakes }?.yield(())
    }
}
