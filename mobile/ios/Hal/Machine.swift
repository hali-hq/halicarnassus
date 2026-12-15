import Foundation
import Observation
import UIKit

/// What a `Machine` tells the `Hub` that owns it. On the main actor.
@MainActor
protocol MachineOwner: AnyObject {
    /// `machine` paired (or paired again) with the Mac: keep `pairing`.
    func paired(_ machine: Machine, pairing: Pairing)
    /// Where the paired Mac can be reached changed: keep it.
    func pathsChanged(_ machine: Machine, paths: MacPaths)
    /// The user asked to forget this Mac.
    func unpair(_ machine: Machine)
    /// A send or new thread didn't go: its text waits under `key` for
    /// `Machine.takeDraft`, screen or no screen.
    func draftReturned(_ machine: Machine, key: String)
    /// A plugin view's tap opened this conversation: show it.
    func openThread(_ machine: Machine, threadId: String)
    /// A plugin view's tap (or a link in one) opened this web page: in its
    /// panel, else the browser.
    func openUrl(_ machine: Machine, _ open: OpenUrl)
    /// A thread finished, needs input or failed: tell the user.
    func notify(_ machine: Machine, _ info: NotificationInfo)
    /// That thread's notification no longer holds (answered, a new turn, gone).
    func withdrawNotify(_ machine: Machine, threadId: String)
}

extension MachineOwner {
    func notify(_ machine: Machine, _ info: NotificationInfo) {}
    func withdrawNotify(_ machine: Machine, threadId: String) {}
    func draftReturned(_ machine: Machine, key: String) {}
    func openThread(_ machine: Machine, threadId: String) {}
    func openUrl(_ machine: Machine, _ open: OpenUrl) {}
}

/// A paired Mac, as the screens see it: no token.
struct PairedMac: Equatable {
    var macId: String
    var hostName: String
    /// The Mac offers a Tailscale path (so turning Tailscale on can help).
    var hasTailnet: Bool
    /// Its last known local-network address (`ip:port`), if it offers one.
    var lan: String?
    /// Its Tailscale host (`name.ts.net:port`), if it offers one.
    var tailnet: String?

    init(_ pairing: Pairing) {
        macId = pairing.paths.macId
        hostName = pairing.hostName
        hasTailnet = pairing.paths.tailnet != nil
        lan = pairing.paths.lan
        tailnet = pairing.paths.tailnet
    }
}

/// One Mac: its own Rust core (`HalClient`) plus what it needs from iOS (TCP
/// sockets, a timer; Bonjour comes from the `Hub`, shared by every Mac).
/// Screens showing that Mac's projects and threads read its state and call
/// its actions; the `Hub` keeps one per paired Mac, and one for a Mac being
/// paired. Android's `Machine`, so far as far as the drawer and the project
/// hub need (the thread screen and plugin views add to it).
///
/// The core calls `wake` when something changed; one task takes the changes
/// off the main actor (the core parses markdown there) and applies them on
/// it, at most once a frame however fast a reply streams.
@MainActor
@Observable
final class Machine: Identifiable {
    private(set) var connection: ConnectionState = .notPaired
    private(set) var projects: [ProjectInfo] = []
    /// Every thread the Mac has told of, by id.
    private(set) var threads: [String: ThreadInfo] = [:]
    /// The Mac this is, once paired (no token).
    private(set) var pairing: PairedMac?
    /// Something the user should know that isn't the connection.
    var problem: String?

    /// The pairing link being tried, while pairing.
    private(set) var pairingWith: PairingInfo?
    /// Goes up with every plugin catalog the Mac sends (`projectPanels` reads it).
    private(set) var catalogVersion = 0
    /// The Mac has sent its catalog (or connected without one, being older).
    private(set) var catalogLoaded = false
    /// The Mac takes the archive's calls (`Machine+Archive.swift`): false
    /// until first connected, and with an older Mac; kept while disconnected.
    private(set) var supportsArchive = false
    /// Goes up whenever the Mac's archive changed (or it connected again):
    /// an archived list on screen loads again.
    private(set) var archiveRevision: UInt64 = 0
    /// The thread just archived, for the hub's Undo.
    var archiveUndo: ArchiveUndo?

    /// Which Machine this is: a Mac paired again gets a new one with the same `hostId`.
    @ObservationIgnored let instanceId: Int
    @ObservationIgnored private(set) weak var owner: MachineOwner?
    /// The pairing, token and all: it never leaves the Machine.
    @ObservationIgnored private var saved: Pairing?
    @ObservationIgnored private let platform: PlatformBridge
    /// Internal for the tests (a disposed machine lets go of its core).
    @ObservationIgnored let client: HalClient
    @ObservationIgnored private let transport: SocketTransport
    @ObservationIgnored private var started = false
    @ObservationIgnored private(set) var disposed = false
    /// Takes and applies the changes each wake announces.
    @ObservationIgnored private var changesTask: Task<Void, Never>?

    /// Each project's phone panels from the current catalog, as asked for.
    @ObservationIgnored private var panelCache: [String: [PanelInfo]] = [:]
    @ObservationIgnored private var appPanelCache: [PanelInfo]?
    /// Its mounted plugin views, their scenes and icons.
    @ObservationIgnored let plugins: PluginStore

    @ObservationIgnored private static var instances = 0

    // Threads (`Machine+Threads.swift`). Sends and new threads belong to the
    // Machine, not the screen that made them: the core holds them while
    // disconnected, whether or not that screen is still open.

    /// Sent but not yet answered: waiting for the connection, or on the way.
    var pending: [PendingSend] = []
    /// Held ops as the core last reported them (`Changes.held`), keyed by `op`:
    /// `false` while waiting locally (cancellable), `true` once sealed and sent.
    var heldOps: [String: Bool] = [:]
    /// Goes up each time a send's text comes back (`takeDraft`).
    var returnedSeq = 0
    /// Something to tell the user that belongs to no screen in particular.
    var notice: MachineNotice?
    @ObservationIgnored var transcripts: [String: TranscriptState] = [:]
    /// Whether the Mac sends items cut short whole (kept through a dropped
    /// connection, as the archive's).
    @ObservationIgnored private(set) var supportsDetail = false
    @ObservationIgnored var returnedDrafts: [String: ReturnedDraft] = [:]
    /// Active `ThreadModel`s ready to merge returned sends into their composers.
    @ObservationIgnored var openDraftReceivers: [String: () -> Bool] = [:]

    init(owner: MachineOwner, deviceName: String, saved: Pairing?) {
        Self.instances += 1
        instanceId = Self.instances
        self.owner = owner
        self.saved = saved
        pairing = saved.map(PairedMac.init)
        platform = PlatformBridge()
        #if DEBUG
            // Debug builds also take test hosts outside the tailnet's rules
            // (the Simulator reaches the fake host on loopback).
            let anyHost = true
        #else
            let anyHost = false
        #endif
        client = HalClient(
            platform: platform, deviceName: deviceName, notificationsOnly: false, anyHost: anyHost,
            secretRequests: true)
        transport = SocketTransport(client: client)
        plugins = PluginStore(client: client, instanceId: instanceId)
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

    nonisolated var id: ObjectIdentifier { ObjectIdentifier(self) }

    /// The Mac's id: the saved one, else the one being paired with.
    var hostId: String { saved?.paths.macId ?? pairingWith?.paths.macId ?? "" }

    /// What the drawer and top bars call it.
    var displayName: String { pairing?.hostName ?? hostId }

    private func apply(_ changes: Changes) {
        guard !disposed else { return }
        if let state = changes.connection {
            // Older Macs send no catalog: connected, what's known is all there is.
            if state.isConnected && !connection.isConnected {
                // Fetches from before the drop answer nothing: ask afresh.
                plugins.reconnected()
                catalogChanged()
            }
            if state.isConnected { catalogLoaded = true }
            let reconnected = state.isConnected && !connection.isConnected
            connection = state
            // Kept while disconnected (the app in the background, a network
            // change): the Archived view and menus stay; known again once connected.
            if state.isConnected {
                let archive = client.supportsArchive()
                if supportsArchive != archive { supportsArchive = archive }
                supportsDetail = client.supportsDetail()
                for transcript in transcripts.values where transcript.supportsDetail != supportsDetail {
                    transcript.supportsDetail = supportsDetail
                }
            }
            if reconnected { archiveRevision &+= 1 }
        }
        if changes.archiveChanged { archiveRevision &+= 1 }
        applyHeldOps(changes.held)
        if let projects = changes.projects { self.projects = projects }
        if changes.catalog != nil {
            catalogChanged()
            catalogLoaded = true
        }
        // A plugin without phone panels changes no catalog when it loads: its name says so.
        if changes.pluginsChanged { plugins.refetchPluginIcons() }
        if !changes.threads.isEmpty || !changes.removedThreads.isEmpty {
            var next = threads
            for id in changes.removedThreads { next[id] = nil }
            for thread in changes.threads { next[thread.id] = thread }
            threads = next
        }
        for patch in changes.transcripts { transcripts[patch.thread]?.apply(patch) }
        for update in changes.details { transcripts[update.thread]?.apply(update) }
        plugins.apply(changes)
        if let text = changes.copyText {
            UIPasteboard.general.string = text
            Haptics.confirm()
        }
        for thread in changes.withdrawnNotifications { owner?.withdrawNotify(self, threadId: thread) }
        for info in changes.notifications { owner?.notify(self, info) }
        if let thread = changes.openThread { owner?.openThread(self, threadId: thread) }
        if let open = changes.openUrl { owner?.openUrl(self, open) }
    }

    private func catalogChanged() {
        // Plugins loaded or changed (or the Mac is back): their icons may have too.
        plugins.refetchPluginIcons()
        panelCache.removeAll()
        appPanelCache = nil
        catalogVersion += 1
    }

    /// Every phone panel beside `project`'s threads and in its hub (the core
    /// picks them from the Mac's catalog). Cheap to call from a view's body:
    /// it's asked of the core once per catalog.
    private func panels(_ project: String) -> [PanelInfo] {
        _ = catalogVersion
        if let cached = panelCache[project] { return cached }
        guard !disposed, !project.isEmpty else { return [] }
        let panels = client.panelsFor(project: project)
        panelCache[project] = panels
        return panels
    }

    /// The phone panels `project`'s hub offers as tabs.
    func projectPanels(_ project: String) -> [PanelInfo] { panels(project).filter { $0.scope == .project } }

    /// The panels beside a conversation in `project`: the conversation's own.
    func threadPanels(_ project: String) -> [PanelInfo] { panels(project).filter { $0.scope == .thread } }

    /// The app-wide panels, for the drawer, in the Mac's order.
    func appPanels() -> [PanelInfo] {
        _ = catalogVersion
        if let cached = appPanelCache { return cached }
        guard !disposed else { return [] }
        let panels = client.appPanels()
        appPanelCache = panels
        return panels
    }

    /// The app's colors for plugin views' theme tokens.
    func setTheme(_ palette: HalPalette) {
        guard !disposed else { return }
        client.setTheme(tokens: pluginThemeTokens(palette), dark: !palette.isLight)
    }

    /// A web link tapped in a plugin view: its Mac plugin's panel, else the browser.
    func openLink(_ url: URL) {
        guard !disposed else { return }
        owner?.openUrl(self, OpenUrl(url: url.absoluteString, panel: client.linkPanel(url: url.absoluteString)))
    }

    // What the Hub fans out to every Mac

    func networkChanged(onLan: Bool, onTailnet: Bool) {
        guard !disposed else { return }
        client.networkChanged(onLan: onLan, onTailnet: onTailnet)
    }

    /// The app came on screen (or the Mac was loaded while it is).
    func resume() {
        guard !disposed else { return }
        if !started && saved != nil {
            connectSaved()
        } else {
            client.resume()
        }
    }

    /// The app left the screen.
    func pause() {
        guard !disposed else { return }
        client.pause()
    }

    /// Bonjour (the Hub's) found this Mac at `addr`.
    func lanFound(_ addr: String) {
        guard !disposed else { return }
        client.lanFound(addr: addr)
    }

    func lanLost() {
        guard !disposed else { return }
        client.lanLost()
    }

    // Pairing and the connection

    private func connectSaved() {
        guard let saved else { return }
        started = true
        client.setServer(
            paths: saved.paths, credentials: .device(deviceId: saved.deviceId, token: Secret(text: saved.token)))
    }

    /// Pair with the Mac a pairing link names. Always on a new Machine: one
    /// already paired with that Mac is left alone until this succeeds.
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

    /// Forget this Mac: this device must pair with it again.
    func unpair() { owner?.unpair(self) }

    /// Try to connect again now (after a refusal too).
    func retry() {
        guard !disposed else { return }
        if case .refused = connection, saved != nil {
            connectSaved()
        } else {
            client.retryNow()
        }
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
        for thread in transcripts.keys { client.closeThread(thread: thread) }
        transcripts.removeAll()
        returnedDrafts.removeAll()
        openDraftReceivers.removeAll()
        pending = []
        heldOps = [:]
        plugins.dispose()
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

    fileprivate func didPair(_ pairing: Pairing) {
        guard !disposed else { return }
        saved = pairing
        pairingWith = nil
        self.pairing = PairedMac(pairing)
        owner?.paired(self, pairing: pairing)
    }

    fileprivate func didChangePaths(_ paths: MacPaths) {
        guard !disposed, var now = saved, now.paths.macId == paths.macId else { return }
        now.paths = paths
        saved = now
        pairing = PairedMac(now)
        owner?.pathsChanged(self, paths: paths)
    }
}

/// What the core asks of the app (`Platform`). Its calls come on whichever
/// thread called into the core, and none may call back into it before
/// returning: these hand everything to a queue, a timer or the main actor.
private final class PlatformBridge: Platform, @unchecked Sendable {
    private let lock = NSLock()
    private weak var owner: Machine?
    private var client: HalClient?
    private var transport: SocketTransport?
    private var timer: DispatchWorkItem?
    private var wakes: AsyncStream<Void>.Continuation?
    private var detached = false

    func attach(
        _ owner: Machine, client: HalClient, transport: SocketTransport,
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
