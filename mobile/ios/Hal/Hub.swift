import Foundation
import Observation
import UIKit

/// The app's Macs (Android's `Hub`): one `Machine` (its own core and
/// connection) per paired Mac, which one the drawer shows, and pairing
/// another. It hands every Mac the phone's networks, what Bonjour found and
/// the app's comings and goings, and keeps the pairings.
@MainActor
@Observable
final class Hub: MachineOwner {
    enum Phase {
        /// Reading the store.
        case loading
        /// The store couldn't be read just now: `locked`, because the
        /// device is; otherwise the Keychain failed.
        case unreadable(locked: Bool)
        case ready
    }

    private(set) var phase: Phase = .loading
    /// Every paired Mac, in the order they were paired.
    private(set) var machines: [Machine] = []
    /// The Mac the drawer shows (its id); nil only when none is paired.
    private(set) var active: String?
    /// A Mac being paired, on a connection of its own: a new one, or a paired one again.
    private(set) var pairer: Machine?
    /// How many pairings have finished: a screen that started one notes it
    /// and closes once it's passed.
    private(set) var pairedSeq = 0
    /// Whether the phone's network has a Tailscale address.
    private(set) var tailscaleOn = false
    /// A plugin view asked to open something (a conversation, a web page's
    /// panel): the navigation takes it and clears it.
    var openRequest: OpenRequest?

    enum OpenRequest: Equatable {
        case thread(hostId: String, threadId: String)
        /// A computer's projects, in the drawer: a notice about no thread
        /// (an approval waiting on that computer).
        case computer(hostId: String)
        /// A web page with a phone panel: the navigation picks its project.
        case link(hostId: String, panel: LinkPanel, url: String)

        /// What a tapped notification opens: its thread, or its computer's
        /// projects when it names none.
        static func notification(hostId: String, threadId: String) -> OpenRequest {
            threadId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? .computer(hostId: hostId) : .thread(hostId: hostId, threadId: threadId)
        }
    }

    @ObservationIgnored private var registry = MachineRegistry<Machine> { $0.hostId }
    @ObservationIgnored private let store: CredentialStore
    /// Saves and clears of the pairings, one at a time and in order.
    @ObservationIgnored private let storeQueue = DispatchQueue(label: "hal-store")
    @ObservationIgnored private var networkWatch: NetworkWatch?
    @ObservationIgnored private var discovery: LanDiscovery?
    /// The phone's networks as last reported (on a LAN, on Tailscale), for new Macs.
    @ObservationIgnored private var network: (Bool, Bool)?
    @ObservationIgnored private var started = false
    /// On screen: Bonjour browses only then.
    @ObservationIgnored private var visible = true
    @ObservationIgnored private var paused = false
    /// Pauses the connections a while after the app went to the background.
    @ObservationIgnored private var pauseTask: Task<Void, Never>?
    /// Keeps the app running until then (iOS suspends it soon otherwise).
    @ObservationIgnored private var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    @ObservationIgnored private let deviceName = UIDevice.current.name
    /// The appearance plugin views are drawn in, dark and the theme's
    /// variant (nil until the screen says).
    @ObservationIgnored private var appearance: (dark: Bool, variant: HalVariant)?

    /// Thread notifications: what they're wanted for, posting and tapping them.
    let notifications: HalNotifications
    /// The conversation on screen (host, thread), if one is: its
    /// notifications are left out, and cleared when it shows.
    @ObservationIgnored private var onScreenThread: (hostId: String, threadId: String)?

    init(store: CredentialStore = .standard(), notificationPrefs: NotificationPrefs? = nil) {
        self.store = store
        notifications = HalNotifications(prefs: notificationPrefs ?? NotificationPrefs())
        notifications.isThreadOnScreen = { [weak self] hostId, threadId in
            guard let self, visible, let shown = onScreenThread else { return false }
            return shown.hostId == hostId && shown.threadId == threadId
        }
        notifications.onOpen = { [weak self] hostId, threadId in
            self?.requestOpenThread(hostId: hostId, threadId: threadId)
        }
    }

    /// The paired Macs and the one being paired (always a connection of its own).
    private var everyMachine: [Machine] { registry.items + [pairer].compactMap { $0 } }

    func machine(_ hostId: String) -> Machine? { registry[hostId] }

    /// Read the store and connect to every paired Mac, and start watching the
    /// networks. Once: later calls (a view appearing again) do nothing.
    func start() {
        guard !started else { return }
        started = true
        // Each core picks its path (local network or Tailscale) from these.
        networkWatch = NetworkWatch { [weak self] onLan, onTailnet in
            guard let self else { return }
            tailscaleOn = onTailnet
            network = (onLan, onTailnet)
            everyMachine.forEach { $0.networkChanged(onLan: onLan, onTailnet: onTailnet) }
        }
        networkWatch?.start()
        // One browse for every Mac at once.
        discovery = LanDiscovery(
            serviceType: mdnsService(), idKey: mdnsIdKey(), lanAddrOk: { lanAddrOk(addr: $0) },
            found: { [weak self] macId, addr in
                self?.everyMachine.filter { $0.hostId == macId }.forEach { $0.lanFound(addr) }
            },
            lost: { [weak self] macId in
                self?.everyMachine.filter { $0.hostId == macId }.forEach { $0.lanLost() }
            })
        #if DEBUG
            let arguments = ProcessInfo.processInfo.arguments
            if arguments.contains("-hal-reset") { notifications.prefs.reset() }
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
            registry.items.forEach { $0.dispose() }
            // One per Mac before any connects (the store keeps one per id already).
            var seen = Set<String>()
            let unique = pairings.filter { seen.insert($0.paths.macId).inserted }
            registry.reset(unique.map(newMachine), chosen: activeId)
            // Drafts for Macs no longer paired go.
            DraftStore.shared.retainHosts(Set(seen))
            phase = .ready
            publish()
            registry.items.forEach(replayLan)
        }
    }

    /// Try reading the store again.
    func retryLoad() {
        phase = .loading
        load(reset: false)
    }

    /// Give up on the stored pairings: pair again.
    func forgetAll() {
        HalImages.shared.forgetAll()
        phase = .loading
        load(reset: true)
    }

    private func newMachine(_ saved: Pairing?) -> Machine {
        let machine = Machine(owner: self, deviceName: deviceName, saved: saved)
        if let appearance { machine.setTheme(HalPalette.of(variant: appearance.variant, dark: appearance.dark)) }
        if let (onLan, onTailnet) = network {
            machine.networkChanged(onLan: onLan, onTailnet: onTailnet)
        }
        if !paused && saved != nil { machine.resume() }
        return machine
    }

    /// Tell a Mac where Bonjour last saw it, once it knows which Mac it is.
    private func replayLan(_ machine: Machine) {
        discovery?.addressOf(machine.hostId).map(machine.lanFound)
    }

    /// Browse for every Mac there is while the app is on screen.
    private func discover() {
        discovery?.update(
            browse: visible, macIds: Set(everyMachine.map(\.hostId).filter { !$0.isEmpty }))
    }

    private func publish() {
        machines = registry.items
        active = registry.active
        discover()
    }

    /// Show this Mac in the drawer.
    func select(_ hostId: String) {
        guard registry.active != hostId, registry.select(hostId) else { return }
        publish()
        let store = store
        storeQueue.async { store.setActive(hostId) }
    }

    /// The screen's appearance (light or dark, and the theme's variant):
    /// plugin views come again in its colors.
    func setAppearance(dark: Bool, variant: HalVariant) {
        if let appearance, appearance == (dark, variant) { return }
        appearance = (dark, variant)
        let palette = HalPalette.of(variant: variant, dark: dark)
        for machine in everyMachine { machine.setTheme(palette) }
    }

    // Notifications

    func notify(_ machine: Machine, _ info: NotificationInfo) {
        guard registry[machine.hostId] === machine else { return }
        notifications.post(
            // The live pairing's name, as Android's `currentHostName()`; none
            // (not the Mac's id) when there's none, so the text says the app's.
            hostId: machine.hostId, hostName: machine.pairing?.hostName ?? "", multiMac: registry.items.count > 1,
            info)
    }

    func withdrawNotify(_ machine: Machine, threadId: String) {
        guard registry[machine.hostId] === machine else { return }
        notifications.cancelThread(hostId: machine.hostId, threadId: threadId)
    }

    /// The conversation on screen changed (nil: none is).
    func setOnScreenThread(hostId: String?, threadId: String?) {
        guard let hostId, let threadId else {
            onScreenThread = nil
            return
        }
        onScreenThread = (hostId, threadId)
        if visible { notifications.cancelThread(hostId: hostId, threadId: threadId) }
    }

    /// Delays `becameActive()`'s clearing of `onScreenThread`'s alert by one
    /// main-actor turn so a notification tap (`didReceive`) that arrives right
    /// after `.active` can set `openRequest` first.
    @ObservationIgnored private var clearOnScreenTask: Task<Void, Never>?

    /// A notification was tapped: its thread opens, or its computer's
    /// projects when it names no thread (once the Macs are loaded, when it
    /// launched the app).
    func requestOpenThread(hostId: String, threadId: String) {
        clearOnScreenTask?.cancel()
        clearOnScreenTask = nil
        notifications.cancelThread(hostId: hostId, threadId: threadId)
        openRequest = .notification(hostId: hostId, threadId: threadId)
    }

    func openThread(_ machine: Machine, threadId: String) {
        guard registry[machine.hostId] === machine else { return }
        // No thread: its projects, as a notice with none opens them.
        openRequest = .notification(hostId: machine.hostId, threadId: threadId)
    }

    func openUrl(_ machine: Machine, _ open: OpenUrl) {
        guard registry[machine.hostId] === machine else { return }
        guard let link = open.panel else {
            if let url = URL(string: open.url), ["http", "https"].contains(url.scheme?.lowercased()) {
                UIApplication.shared.open(url)
            }
            return
        }
        openRequest = .link(hostId: machine.hostId, panel: link, url: open.url)
    }

    // Pairing

    /// Pair with the Mac a pairing link names, on a connection of its own:
    /// the paired Macs (that one too, if it's paired already) are left alone
    /// until it succeeds.
    func pair(_ link: PairingInfo) {
        cancelPairing()
        let machine = newMachine(nil)
        pairer = machine
        machine.pair(link)
        discover()
        replayLan(machine)
    }

    func confirmPairing(_ matches: Bool) {
        pairer?.confirmPairing(matches)
    }

    /// Give up on a pairing in progress.
    func cancelPairing() {
        guard let machine = pairer else { return }
        pairer = nil
        machine.dispose()
        discover()
    }

    func paired(_ machine: Machine, pairing: Pairing) {
        // The code is spent: if saving fails, keep the pairing for this run
        // rather than lose it.
        let store = store
        storeQueue.async {
            do {
                try store.save(pairing)
            } catch {
                let why = error.localizedDescription
                Task { @MainActor in machine.pairingNotSaved(why) }
            }
        }
        if pairer === machine { pairer = nil }
        // A Mac paired again: the new connection takes the old one's place.
        registry.put(machine)?.dispose()
        publish()
        pairedSeq += 1
    }

    func pathsChanged(_ machine: Machine, paths: MacPaths) {
        guard registry[paths.macId] === machine else { return }
        let store = store
        storeQueue.async { store.savePaths(paths) }
    }

    /// Forget a Mac: this device must pair with it again.
    func unpair(hostId: String) {
        registry[hostId].map(unpair)
    }

    func unpair(_ machine: Machine) {
        let hostId = machine.hostId
        guard registry[hostId] === machine else { return }
        registry.remove(hostId)
        machine.dispose()
        notifications.cancelHost(hostId)
        DraftStore.shared.forgetHost(hostId)
        // Its pictures go too: they're readable on the phone otherwise.
        HalImages.shared.forget(hostId: hostId)
        publish()
        // After any save in flight (the queue is serial), so a quick unpair
        // can't be saved over.
        let store = store
        storeQueue.async { store.remove(hostId) }
    }

    /// A send or new thread that didn't go: revive a new-thread draft, deliver
    /// to an open conversation's composer, or persist into a closed thread's
    /// saved draft so nothing is lost across multiple returns or a restart.
    func draftReturned(_ machine: Machine, key: String) {
        handleReturnedDraft(machine: machine, key: key, drafts: .shared)
    }

    // The app on and off screen

    /// Back on screen: keep the connections, or pick them up again.
    func becameActive() {
        pauseTask?.cancel()
        pauseTask = nil
        endBackgroundTask()
        visible = true
        discover()
        notifications.refreshPermission()
        // Defer clearing the previously open thread's alert by one turn: iOS
        // can deliver `.active` right before `didReceive` for a tapped
        // notification on another thread.
        clearOnScreenTask?.cancel()
        clearOnScreenTask = Task { @MainActor [weak self] in
            await Task.yield()
            guard let self, !Task.isCancelled, self.visible, self.openRequest == nil,
                let shown = self.onScreenThread
            else { return }
            self.notifications.cancelThread(hostId: shown.hostId, threadId: shown.threadId)
        }
        guard paused else { return }
        paused = false
        everyMachine.forEach {
            $0.resume()
            replayLan($0)
        }
    }

    /// In the background: stop browsing at once (it costs battery), and pause
    /// the connections, but not at once (as Android's Hub): a quick switch to
    /// another app, or a photo picked, shouldn't drop them. Only for the
    /// background: Control Center, the app switcher or a permission alert
    /// (`.inactive`) leave them alone.
    func enteredBackground() {
        clearOnScreenTask?.cancel()
        clearOnScreenTask = nil
        visible = false
        discover()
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
            everyMachine.forEach { $0.pause() }
        }
        let task = backgroundTask
        if expiring || task == .invalid { return endBackgroundTask(task) }
        // Stay awake until the sockets have closed (their own queues do it),
        // so the Mac hears the hang-up rather than a connection gone quiet;
        // but not for long.
        let closed = DispatchGroup()
        for machine in everyMachine {
            closed.enter()
            machine.whenClosed { closed.leave() }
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
