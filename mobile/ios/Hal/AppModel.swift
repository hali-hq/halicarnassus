import Foundation
import Network
import Observation
import UIKit

/// The app's Macs: the paired one it shows, and one being paired. Android's
/// `Hub`, so far for one paired Mac (several come in stage 2; the store
/// already keeps them all).
@MainActor
@Observable
final class AppModel: MacConnectionOwner {
    enum Phase {
        /// Reading the store.
        case loading
        /// The store couldn't be read just now: `locked`, because the
        /// device is; otherwise the Keychain failed.
        case unreadable(locked: Bool)
        case ready
    }

    private(set) var phase: Phase = .loading
    /// The paired Mac shown, if any.
    private(set) var active: MacConnection?
    /// A Mac being paired, on a connection of its own.
    private(set) var pairer: MacConnection?

    @ObservationIgnored private let store: CredentialStore
    @ObservationIgnored private let storeQueue = DispatchQueue(label: "hal-store")
    @ObservationIgnored private let network = NetworkMonitor()
    @ObservationIgnored private var started = false
    @ObservationIgnored private var paused = false
    /// Pauses the connections a while after the app went to the background.
    @ObservationIgnored private var pauseTask: Task<Void, Never>?
    /// Keeps the app running until then (iOS suspends it soon otherwise).
    @ObservationIgnored private var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    @ObservationIgnored private let deviceName = UIDevice.current.name

    init(store: CredentialStore = .standard()) {
        self.store = store
        network.onChange = { [weak self] onLan, onTailnet in
            self?.everyConnection.forEach { $0.networkChanged(onLan: onLan, onTailnet: onTailnet) }
        }
    }

    private var everyConnection: [MacConnection] { [active, pairer].compactMap { $0 } }

    /// Read the store and connect to the chosen Mac. Once: later calls (a
    /// view appearing again) do nothing.
    func start() {
        guard !started else { return }
        started = true
        network.start()
        #if DEBUG
            let arguments = ProcessInfo.processInfo.arguments
            // The UI tests start from nothing paired, and reach the
            // unreadable screen without a locked device.
            load(reset: arguments.contains("-hal-reset"), unreadable: arguments.contains("-hal-unreadable"))
        #else
            load(reset: false)
        #endif
    }

    /// `unreadable`: act as if the store couldn't be read (debug builds' tests).
    private func load(reset: Bool, unreadable: Bool = false) {
        let store = store
        storeQueue.async { [weak self] in
            if reset { store.clear() }
            let stored = unreadable ? .unreadable(VaultError.later(errSecInteractionNotAllowed)) : store.load()
            Task { @MainActor [weak self] in self?.loaded(stored) }
        }
    }

    private func loaded(_ stored: Stored) {
        switch stored {
        case .unreadable(let error):
            if case VaultError.later = error {
                phase = .unreadable(locked: true)
            } else {
                phase = .unreadable(locked: false)
            }
        case .found(let pairings, let activeId):
            phase = .ready
            if let saved = pairings.first(where: { $0.paths.macId == activeId }) {
                let connection = newConnection(saved)
                active = connection
                if !paused { connection.resume() }
            }
        }
    }

    /// Try reading the store again.
    func retryLoad() {
        phase = .loading
        load(reset: false)
    }

    /// Give up on the stored pairings: pair again.
    func forgetAll() {
        phase = .loading
        load(reset: true)
    }

    private func newConnection(_ saved: Pairing?) -> MacConnection {
        let connection = MacConnection(owner: self, deviceName: deviceName, saved: saved)
        if let (onLan, onTailnet) = network.current {
            connection.networkChanged(onLan: onLan, onTailnet: onTailnet)
        }
        return connection
    }

    // Pairing

    /// Pair with the Mac a pairing link names, on a connection of its own:
    /// the paired Mac (that one too, if it's paired already) is left alone
    /// until it succeeds.
    func pair(_ link: PairingInfo) {
        cancelPairing()
        let connection = newConnection(nil)
        pairer = connection
        connection.pair(link)
    }

    func confirmPairing(_ matches: Bool) {
        pairer?.confirmPairing(matches)
    }

    /// Give up on a pairing in progress.
    func cancelPairing() {
        pairer?.dispose()
        pairer = nil
    }

    func paired(_ connection: MacConnection, pairing: Pairing) {
        // The code is spent: if saving fails, keep the pairing for this run
        // rather than lose it.
        let store = store
        storeQueue.async {
            do {
                try store.save(pairing)
            } catch {
                let why = error.localizedDescription
                Task { @MainActor in connection.pairingNotSaved(why) }
            }
        }
        if pairer === connection { pairer = nil }
        // A Mac paired again: the new connection takes the old one's place.
        if active !== connection {
            active?.dispose()
            active = connection
        }
    }

    func pathsChanged(_ connection: MacConnection, paths: MacPaths) {
        guard active === connection else { return }
        let store = store
        storeQueue.async { store.savePaths(paths) }
    }

    /// Forget the shown Mac: it must be paired again.
    func unpair() {
        guard let connection = active else { return }
        let macId = connection.hostId
        active = nil
        connection.dispose()
        let store = store
        storeQueue.async { store.remove(macId) }
    }

    // The app on and off screen

    /// Back on screen: keep the connections, or pick them up again.
    func becameActive() {
        pauseTask?.cancel()
        pauseTask = nil
        endBackgroundTask()
        guard paused else { return }
        paused = false
        everyConnection.forEach { $0.resume() }
    }

    /// In the background: pause the connections, but not at once (as
    /// Android's Hub): a quick switch to another app, or a photo picked,
    /// shouldn't drop them. Only for the background: Control Center, the
    /// app switcher or a permission alert (`.inactive`) leave them alone.
    func enteredBackground() {
        guard pauseTask == nil, !paused else { return }
        // iOS suspends a backgrounded app within seconds unless it asks for
        // time. If what it gives runs out before `pauseAfter`, pause then.
        backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "hal-pause") { [weak self] in
            MainActor.assumeIsolated { self?.pauseNow(expiring: true) }
        }
        pauseTask = Task { [weak self] in
            try? await Task.sleep(for: pauseAfter)
            guard !Task.isCancelled else { return }
            self?.pauseNow(expiring: false)
        }
    }

    /// `expiring`: iOS's background time is up, and the task must end now.
    private func pauseNow(expiring: Bool) {
        pauseTask?.cancel()
        pauseTask = nil
        if !paused {
            paused = true
            everyConnection.forEach { $0.pause() }
        }
        let task = backgroundTask
        if expiring || task == .invalid { return endBackgroundTask(task) }
        // Stay awake until the sockets have closed (their own queues do it),
        // so the Mac hears the hang-up rather than a connection gone quiet;
        // but not for long.
        let closed = DispatchGroup()
        for connection in everyConnection {
            closed.enter()
            connection.whenClosed { closed.leave() }
        }
        closed.notify(queue: .main) { [weak self] in
            MainActor.assumeIsolated { self?.endBackgroundTask(task) }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + closeWait) { [weak self] in
            MainActor.assumeIsolated { self?.endBackgroundTask(task) }
        }
    }

    /// End background task `task` (by default the current one), once.
    private func endBackgroundTask(_ task: UIBackgroundTaskIdentifier? = nil) {
        let task = task ?? backgroundTask
        guard task != .invalid, task == backgroundTask else { return }
        UIApplication.shared.endBackgroundTask(task)
        backgroundTask = .invalid
    }
}

/// How long the app stays connected in the background before its
/// connections pause. Android waits a minute (`PAUSE_AFTER_MS`), but iOS
/// gives a backgrounded app about 30 s: pausing inside that lets the sockets
/// close cleanly. The expiration handler pauses too, should iOS give less.
private let pauseAfter = Duration.seconds(25)

/// The most the app stays awake after pausing, for the sockets to close.
private let closeWait: DispatchTimeInterval = .seconds(2)

/// Which networks the phone is on, for the core's choice of path (Android's
/// `Network.kt`). The local network is Wi-Fi or Ethernet. Tailscale (a VPN)
/// isn't detected yet: that comes with the network paths (stage 2).
final class NetworkMonitor: @unchecked Sendable {
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "hal-network")
    /// On the main actor, on every change.
    var onChange: (@MainActor (Bool, Bool) -> Void)?
    /// The latest (on LAN, on the tailnet), once known. Main actor.
    @MainActor private(set) var current: (Bool, Bool)?

    func start() {
        monitor.pathUpdateHandler = { [weak self] path in
            let onLan =
                path.status == .satisfied
                && (path.usesInterfaceType(.wifi) || path.usesInterfaceType(.wiredEthernet))
            let now = (onLan, false)
            Task { @MainActor [weak self] in
                guard let self, self.current.map({ $0 != now }) ?? true else { return }
                self.current = now
                self.onChange?(now.0, now.1)
            }
        }
        if monitor.queue == nil { monitor.start(queue: queue) }
    }
}
