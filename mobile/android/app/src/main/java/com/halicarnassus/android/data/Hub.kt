package com.halicarnassus.android.data

import android.app.Application
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Uri
import android.net.nsd.NsdManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import coil3.SingletonImageLoader
import com.halicarnassus.android.notifications.HalNotifications
import com.halicarnassus.android.notifications.MacLinkState
import com.halicarnassus.android.notifications.NotificationPrefs
import com.halicarnassus.android.notifications.NotificationService
import com.halicarnassus.android.notifications.ServiceStatus
import com.halicarnassus.android.notifications.summarizeServiceStatus
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ImageData
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.OpenUrl
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.lanAddrOk
import com.halicarnassus.core.mdnsIdKey
import com.halicarnassus.core.mdnsService
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * A message or new thread on its way: `thread` for a message, `project` for
 * a new thread. Kept in memory only: it's gone if the app is closed.
 */
data class PendingSend(val op: String, val thread: String?, val project: String?, val text: String)

/** Apply `Changes.held` (`null` = no change, empty = clear) to the map of op -> sent. */
fun applyHeldOps(current: Map<String, Boolean>, held: List<com.halicarnassus.core.HeldOp>?): Map<String, Boolean> =
    held?.associate { it.op to it.sent } ?: current

/** Whether the core currently reports [op] as held locally and not yet sent. */
fun isHeldUnsent(heldOps: Map<String, Boolean>, op: String): Boolean = heldOps[op] == false

/**
 * A send's text, back as a draft. `warning`: it may have been sent anyway
 * (it went out, then its reply was lost), to show above the composer.
 */
data class ReturnedDraft(val text: String, val warning: String?)

/** The key a thread's returned draft goes by. */
fun draftKey(thread: String) = "thread:$thread"

/** The key a new thread's returned prompt goes by: its draft's id. */
fun newThreadDraftKey(draftId: String) = "$NEW_THREAD_DRAFT$draftId"

/** The draft id a [newThreadDraftKey] is for, or `null` for another kind of key. */
fun newThreadDraftId(key: String): String? = key.takeIf { it.startsWith(NEW_THREAD_DRAFT) }?.removePrefix(NEW_THREAD_DRAFT)

private const val NEW_THREAD_DRAFT = "new:"

/** A random op for one user action: 128 bits from SecureRandom, in hex. */
fun newOp(): String = java.util.UUID.randomUUID().toString().replace("-", "")

/** A paired Mac, as the screens see it: no token. */
data class PairedMac(
    val macId: String,
    val deviceId: String,
    val hostName: String,
    /** The Mac offers a Tailscale path (so turning Tailscale on can help). */
    val hasTailnet: Boolean,
    /** Last known local-network address (`ip:port`), if the Mac advertises one. */
    val lan: String? = null,
    /** Tailscale host (`name.ts.net:port`), if the Mac advertises one. */
    val tailnet: String? = null,
)

/** Where a pairing being tried goes, to show: its local address, else its Tailscale name. */
fun PairingInfo.label(): String = paths.lan ?: paths.tailnet ?: paths.macId

/** Delay before pausing full connections after the app leaves the foreground. */
internal const val PAUSE_AFTER_MS = 10_000L

/** Pause immediately when the screen turns off; keep a short grace window for app switches / photo picker. */
internal fun pauseDelayMs(isInteractive: Boolean): Long =
    if (isInteractive) PAUSE_AFTER_MS else 0L

/**
 * Browse mDNS/NSD only while the UI is visible on a LAN and either pairing is
 * active or at least one paired Mac may still upgrade to or find a LAN path
 * (not connected yet, or Tailscale is up so a connected Mac may be on Tailscale).
 */
internal fun shouldBrowseLan(
    visible: Boolean,
    onLan: Boolean,
    onTailnet: Boolean,
    isPairing: Boolean,
    connections: Collection<ConnectionState>,
): Boolean = visible && onLan && (
    isPairing || (connections.isNotEmpty() && (onTailnet || connections.any { it !is ConnectionState.Connected }))
)

/** Watch network changes only while foreground connections or background notifications are active. */
internal fun shouldWatchNetwork(
    visible: Boolean,
    fullPaused: Boolean,
    notificationServiceRunning: Boolean,
    hasBgClients: Boolean,
): Boolean = visible || !fullPaused || notificationServiceRunning || hasBgClients

/** Key identifying the active [Hub] service-status flow subscription so repeated syncs don't churn it. */
internal data class StatusWatchKey(
    val useBg: Boolean,
    val entries: List<Triple<String, String, Boolean>>,
    val flows: List<StateFlow<ConnectionState>>,
)

/** Reading the stored pairings when the app starts. */
sealed interface Startup {
    data object Loading : Startup

    data object Ready : Startup

    /** The Keystore didn't answer; the pairings are kept. */
    data class KeyProblem(val message: String) : Startup
}

/**
 * The app's Macs: one [Machine] (its own core and connection) per paired
 * Mac, which one the drawer shows, and pairing another. It hands each Mac
 * the phone's network and the app's lifecycle, and keeps the pairings.
 */
class Hub(
    private val app: Application,
    val notificationPrefs: NotificationPrefs,
) : MachineOwner {
    private val store = CredentialStore(app)
    private val main = Handler(Looper.getMainLooper())
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    /** Saves and clears of the pairings, one at a time and in order. */
    private val storeIo = Dispatchers.IO.limitedParallelism(1)
    private val deviceName = deviceName(app)
    private val registry = MachineRegistry<Machine> { it.hostId }

    /** Every paired Mac, in the order they were paired. */
    private val _machines = MutableStateFlow<List<Machine>>(emptyList())
    val machines: StateFlow<List<Machine>> = _machines.asStateFlow()

    /** Whether at least one Mac is paired (true even on headless boot before full [Machine]s are created). */
    private val _hasPairedMacs = MutableStateFlow(false)
    val hasPairedMacs: StateFlow<Boolean> = _hasPairedMacs.asStateFlow()

    /** The Mac the drawer shows (its id); null only when none is paired. */
    private val _active = MutableStateFlow<String?>(null)
    val active: StateFlow<String?> = _active.asStateFlow()

    /** Reading the stored pairings at start. */
    private val _startup = MutableStateFlow<Startup>(Startup.Loading)
    val startup: StateFlow<Startup> = _startup.asStateFlow()

    /** The Mac a pairing link is being tried with: a new one, or a paired one again. */
    private val _pairer = MutableStateFlow<Machine?>(null)
    val pairer: StateFlow<Machine?> = _pairer.asStateFlow()

    /** The pairing link being tried. */
    private val _pairingWith = MutableStateFlow<PairingInfo?>(null)
    val pairingWith: StateFlow<PairingInfo?> = _pairingWith.asStateFlow()

    /**
     * How many pairings have finished: a screen that started one notes it
     * and closes once it's passed, even if it was recreated meanwhile.
     */
    private val _pairedSeq = MutableStateFlow(0L)
    val pairedSeq: StateFlow<Long> = _pairedSeq.asStateFlow()

    /** Whether the phone's network has a Tailscale address. */
    private val _tailscaleOn = MutableStateFlow(false)
    val tailscaleOn: StateFlow<Boolean> = _tailscaleOn.asStateFlow()

    /** Live status text for the persistent foreground-service notification. */
    private val _serviceStatus = MutableStateFlow<ServiceStatus>(ServiceStatus.Idle)
    val serviceStatus: StateFlow<ServiceStatus> = _serviceStatus.asStateFlow()

    /**
     * Thread requested by tapping one of our own notifications (`hostId` to `threadId`).
     * A blank `threadId`: the notice named no thread, so that computer's projects open.
     */
    private val _pendingOpenThread = MutableStateFlow<Pair<String, String>?>(null)
    val pendingOpenThread: StateFlow<Pair<String, String>?> = _pendingOpenThread.asStateFlow()

    fun requestOpenThread(hostId: String, threadId: String) {
        _pendingOpenThread.value = hostId to threadId
    }

    fun consumeOpenThread() {
        _pendingOpenThread.value = null
    }

    /**
     * A web link to open in a plugin's phone panel ([Machine.linkPanel]): set by a
     * tapped link or a panel action, taken by the navigation, which shows the panel.
     */
    private val _pendingLink = MutableStateFlow<PendingLink?>(null)
    val pendingLink: StateFlow<PendingLink?> = _pendingLink.asStateFlow()

    fun consumeLink() {
        _pendingLink.value = null
    }

    /**
     * Open [url], tapped while Mac [hostId]'s screens show: in the plugin panel that
     * claims it there, else the browser.
     */
    fun openLink(hostId: String?, url: String) {
        materializeMachines()
        val machine = hostId?.let { registry[it] } ?: active.value?.let { registry[it] }
        if (machine?.linkPanel(url) != null) {
            _pendingLink.value = PendingLink(machine.hostId, url)
        } else {
            openInBrowser(url)
        }
    }

    /** Open [url] in the phone's browser, past any plugin's claim. */
    fun openInBrowser(url: String) {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            app.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            // No browser: nothing to open it with.
        }
    }

    /** The phone's networks as last reported (on a LAN, on Tailscale), for new Macs. */
    private var network: Pair<Boolean, Boolean>? = null
    /** The app's current theme tokens (`0xRRGGBBAA`) and dark flag, for new Macs. */
    private var theme: Pair<Map<String, UInt>, Boolean>? = null
    private var visible = false
    /** Whether full [Machine] connections are paused (backgrounded or cold-booted by service). */
    private var fullPaused = true
    /** The thread currently visible on screen (`hostId` to `threadId`), if any. */
    private var onScreenThread: Pair<String, String>? = null
    /** Lightweight background notification connections, active only while [fullPaused]. */
    private val bgClients = LinkedHashMap<String, NotificationClient>()
    /** Pairings loaded on headless boot, deferred until UI becomes visible so no Mode::Full clients start. */
    private var deferredPairings: Pair<List<Pairing>, String?>? = null
    private var notificationServiceRunning = false
    private var statusJob: Job? = null
    private var statusWatchKey: StatusWatchKey? = null

    val notifications = HalNotifications(app, notificationPrefs) { hostId, threadId ->
        visible && onScreenThread?.let { it.first == hostId && it.second == threadId } == true
    }

    private val pause = Runnable {
        fullPaused = true
        everyMachine().forEach(Machine::pause)
        syncNotifications()
        syncNetworkWatch()
    }

    /** Bonjour for every Mac at once: one browse, one resolve at a time. */
    private val discovery = LanDiscovery(
        app.getSystemService(NsdManager::class.java),
        ::lanAddrOk,
        main,
        mdnsService(),
        mdnsIdKey(),
        found = { macId, addr -> everyMachine().filter { it.hostId == macId }.forEach { it.lanFound(addr) } },
        lost = { macId -> everyMachine().filter { it.hostId == macId }.forEach(Machine::lanLost) },
    )

    /** Watches Wi-Fi, Ethernet, and VPN changes only while foreground or background connections need them. */
    private val networkWatch = NetworkWatch(app.getSystemService(ConnectivityManager::class.java), main) { onLan, onTailnet ->
        _tailscaleOn.value = onTailnet
        network = onLan to onTailnet
        everyMachine().forEach { it.networkChanged(onLan, onTailnet) }
        bgClients.values.forEach { it.networkChanged(onLan, onTailnet) }
        discover()
    }

    init {
        loadPairing()
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                main.removeCallbacks(pause)
                visible = true
                fullPaused = false
                stopBgClients()
                materializeMachines()
                everyMachine().forEach {
                    it.resume()
                    replayLan(it)
                }
                // If launching from a notification tap for another thread, let Navigation open and
                // cancel only that thread instead of clearing the previously open thread's alert.
                if (_pendingOpenThread.value == null) {
                    onScreenThread?.let { (hostId, threadId) ->
                        notifications.cancelThread(hostId, threadId)
                    }
                }
                syncNetworkWatch()
                discover()
                syncNotifications()
            }

            override fun onStop(owner: LifecycleOwner) {
                main.removeCallbacks(pause)
                val interactive = app.getSystemService(PowerManager::class.java)?.isInteractive != false
                val delayMs = pauseDelayMs(interactive)
                if (delayMs == 0L) {
                    // Screen turned off: hand over to NotificationClient right away.
                    main.post(pause)
                } else {
                    // Picking a photo or quick app switch: keep a short grace window.
                    main.postDelayed(pause, delayMs)
                }
                // Browsing costs battery: only while the app is on screen.
                visible = false
                discover()
            }
        })
        syncNetworkWatch()
        scope.launch {
            notificationPrefs.settings.collect {
                syncNotifications()
            }
        }
    }

    /** The paired Macs and the one being paired (always a connection of its own). */
    private fun everyMachine(): List<Machine> =
        registry.items + listOfNotNull(_pairer.value)

    fun machine(hostId: String): Machine? = registry[hostId]

    private fun newMachine(saved: Pairing?): Machine =
        Machine(app, this, main, deviceName, tailscaleOn, saved).also { machine ->
            theme?.let { (tokens, dark) -> machine.setTheme(tokens, dark) }
            network?.let { (onLan, onTailnet) -> machine.networkChanged(onLan, onTailnet) }
            if (visible) machine.resume()
        }

    /** Update the theme token table on every paired Mac (and remember it for new ones). */
    fun setTheme(tokens: Map<String, UInt>, dark: Boolean) {
        val next = tokens to dark
        if (theme == next) return
        theme = next
        everyMachine().forEach { it.setTheme(tokens, dark) }
    }

    /** Tell a Mac where Bonjour last saw it, once it knows which Mac it is. */
    private fun replayLan(machine: Machine) {
        discovery.addressOf(machine.hostId)?.let(machine::lanFound)
    }

    /** Browse for Macs while the app is on screen, on a LAN, and needing discovery or LAN upgrade. */
    private fun discover() {
        val browse = shouldBrowseLan(
            visible = visible,
            onLan = network?.first == true,
            onTailnet = network?.second == true,
            isPairing = _pairer.value != null,
            connections = registry.items.map { it.connection.value },
        )
        discovery.update(browse, everyMachine().map { it.hostId }.filter { it.isNotEmpty() }.toSet())
    }

    private fun syncNetworkWatch() {
        if (shouldWatchNetwork(visible, fullPaused, notificationServiceRunning, bgClients.isNotEmpty())) {
            networkWatch.start()
        } else {
            networkWatch.stop()
        }
    }

    private fun currentPairings(): List<Pairing> =
        deferredPairings?.first ?: registry.items.mapNotNull { it.currentPairing() }

    private fun hasAnyPairedMacs(): Boolean =
        registry.items.isNotEmpty() || deferredPairings?.first?.isNotEmpty() == true

    private fun materializeMachines() {
        val (pairings, activeId) = deferredPairings ?: return
        deferredPairings = null
        val machines = pairings.map { pairing -> newMachine(pairing) }
        registry.reset(machines, activeId)
        _machines.value = registry.items
        _active.value = registry.active
        _hasPairedMacs.value = hasAnyPairedMacs()
    }

    private fun publish() {
        _machines.value = registry.items
        _active.value = registry.active
        _hasPairedMacs.value = hasAnyPairedMacs()
        discover()
        syncNotifications()
    }

    /** Record which thread is currently visible on screen (suppresses alerts for it and clears any stale one). */
    fun setOnScreenThread(hostId: String?, threadId: String?) {
        val next = if (hostId != null && threadId != null) hostId to threadId else null
        onScreenThread = next
        if (next != null && visible && _pendingOpenThread.value == null) {
            notifications.cancelThread(next.first, next.second)
        }
    }

    /** Called by [NotificationService] when it starts or stops. */
    fun setNotificationServiceRunning(running: Boolean) {
        notificationServiceRunning = running
        if (!running) {
            stopBgClients()
        } else if (fullPaused) {
            syncBgClients()
        }
        refreshServiceStatus()
        syncNetworkWatch()
    }

    /** Reconcile the foreground service and background `Mode::Notifications` connections. */
    fun syncNotifications() {
        val enabled = notificationPrefs.settings.value.enabled
        val hasPerm = HalNotifications.hasPermission(app)
        val loaded = _startup.value is Startup.Ready
        val hasMacs = hasAnyPairedMacs()

        if (!enabled || !hasPerm || (loaded && !hasMacs)) {
            stopBgClients()
            if (notificationServiceRunning) {
                NotificationService.stop(app)
            }
            refreshServiceStatus()
            syncNetworkWatch()
            return
        }

        if (hasMacs && !notificationServiceRunning) {
            NotificationService.start(app)
        }

        if (fullPaused && hasMacs && notificationServiceRunning) {
            syncBgClients()
        } else {
            stopBgClients()
        }
        refreshServiceStatus()
        syncNetworkWatch()
    }

    private fun syncBgClients() {
        val wanted = currentPairings().associateBy { it.paths.macId }
        val stale = bgClients.keys - wanted.keys
        for (id in stale) {
            bgClients.remove(id)?.dispose()
        }
        for ((id, pairing) in wanted) {
            val existing = bgClients[id]
            if (existing != null) {
                existing.updatePairing(pairing)
            } else {
                val client = NotificationClient(
                    app = app,
                    main = main,
                    deviceName = deviceName,
                    pairing = pairing,
                    onNotify = { hostId, hostName, info ->
                        notifications.post(hostId, hostName, multiMac = currentPairings().size > 1, info)
                    },
                    onWithdraw = { hostId, threadId ->
                        notifications.cancelThread(hostId, threadId)
                    },
                    onPathsChanged = { paths ->
                        registry[paths.macId]?.updatePaths(paths)
                        deferredPairings?.let { (list, activeId) ->
                            val updated = list.map { p ->
                                if (p.paths.macId == paths.macId) p.copy(paths = paths) else p
                            }
                            deferredPairings = updated to activeId
                        }
                        scope.launch(storeIo) { val _ = runCatching { store.savePaths(paths) } }
                        refreshServiceStatus()
                    },
                )
                bgClients[id] = client
                client.start(network?.first, network?.second)
            }
        }
    }

    private fun stopBgClients() {
        if (bgClients.isEmpty()) return
        bgClients.values.forEach(NotificationClient::dispose)
        bgClients.clear()
    }

    private fun refreshServiceStatus() {
        if (!notificationServiceRunning || !hasAnyPairedMacs()) {
            statusJob?.cancel()
            statusJob = null
            statusWatchKey = null
            _serviceStatus.value = ServiceStatus.Idle
            return
        }
        val useBg = fullPaused && bgClients.isNotEmpty()
        val entries: List<Pair<Triple<String, String, Boolean>, StateFlow<ConnectionState>>> =
            if (useBg) {
                currentPairings().mapNotNull { pairing ->
                    val bg = bgClients[pairing.paths.macId] ?: return@mapNotNull null
                    Triple(pairing.paths.macId, pairing.hostName, pairing.paths.tailnet != null) to bg.connection
                }
            } else {
                registry.items.map { machine ->
                    val pairing = machine.currentPairing()
                    Triple(machine.hostId, machine.currentHostName(), pairing?.paths?.tailnet != null) to machine.connection
                }
            }
        if (entries.isEmpty()) {
            statusJob?.cancel()
            statusJob = null
            statusWatchKey = null
            _serviceStatus.value = ServiceStatus.Idle
            return
        }
        val nextKey = StatusWatchKey(
            useBg = useBg,
            entries = entries.map { it.first },
            flows = entries.map { it.second },
        )
        if (statusJob?.isActive == true && statusWatchKey == nextKey) return
        statusJob?.cancel()
        statusWatchKey = nextKey
        statusJob = scope.launch {
            val flows = entries.map { it.second } + _tailscaleOn
            combine(flows) { values ->
                val tailscale = values.last() as Boolean
                val links = entries.mapIndexed { idx, (meta, _) ->
                    MacLinkState(
                        hostName = meta.second,
                        hasTailnet = meta.third,
                        connection = values[idx] as ConnectionState,
                    )
                }
                summarizeServiceStatus(links, tailscale)
            }.collect { _serviceStatus.value = it }
        }
    }

    // -----------------------------------------------------------------------
    // The stored pairings

    /** Read the stored pairings (off the main thread) and connect to each. */
    fun loadPairing() {
        _startup.value = Startup.Loading
        scope.launch {
            when (val stored = withContext(storeIo) { store.load() }) {
                is Stored.Found -> {
                    registry.items.forEach(Machine::dispose)
                    if (fullPaused && !visible) {
                        // Headless boot: keep lightweight Pairing records for NotificationClient
                        // until the UI actually becomes visible.
                        registry.reset(emptyList(), null)
                        deferredPairings = stored.pairings to stored.active
                    } else {
                        deferredPairings = null
                        val machines = stored.pairings.map { pairing ->
                            newMachine(pairing).also {
                                if (!fullPaused) {
                                    it.start()
                                    replayLan(it)
                                }
                            }
                        }
                        registry.reset(machines, stored.active)
                    }
                    _startup.value = Startup.Ready
                    publish()
                }
                is Stored.Unreadable -> _startup.value =
                    Startup.KeyProblem(stored.error.localizedMessage ?: stored.error.javaClass.simpleName)
            }
        }
    }

    /** Give up on stored pairings that can't be read: pair again. */
    fun forgetStored() {
        scope.launch {
            withContext(storeIo) { store.clear() }
            _startup.value = Startup.Ready
        }
    }

    /** Show this Mac in the drawer. */
    fun select(hostId: String) {
        materializeMachines()
        if (!registry.select(hostId)) return
        publish()
        scope.launch(storeIo) { val _ = runCatching { store.setActive(hostId) } }
    }

    // -----------------------------------------------------------------------
    // Pairing

    /**
     * Pair with the Mac a pairing link names, on a connection of its own:
     * the paired Macs (that one too, if it's paired already) are left alone
     * until it succeeds.
     */
    fun pair(link: PairingInfo) {
        materializeMachines()
        if (_pairer.value != null) cancelPairing()
        val machine = newMachine(null)
        _pairer.value = machine
        _pairingWith.value = link
        machine.pair(link)
        discover()
        replayLan(machine)
    }

    /** The user compared the pairing codes on both screens. */
    fun confirmPairing(matches: Boolean) {
        _pairer.value?.confirmPairing(matches)
    }

    /** Give up on a pairing in progress. */
    fun cancelPairing() {
        val machine = _pairer.value ?: return
        _pairer.value = null
        _pairingWith.value = null
        machine.dispose()
        discover()
    }

    override fun paired(machine: Machine, pairing: Pairing) {
        // The code is spent: if saving fails, keep the pairing for this run
        // rather than lose it.
        scope.launch(storeIo) {
            try {
                store.save(pairing)
            } catch (e: Exception) {
                val why = e.localizedMessage ?: e.javaClass.simpleName
                withContext(Dispatchers.Main) { machine.pairingNotSaved(why) }
            }
        }
        if (_pairer.value === machine) {
            _pairer.value = null
            _pairingWith.value = null
        }
        // A Mac paired again: the new connection takes the old one's place.
        registry.put(machine)?.dispose()
        publish()
        _pairedSeq.value++
    }

    override fun pathsChanged(machine: Machine, paths: MacPaths) {
        if (registry[paths.macId] !== machine) return
        scope.launch(storeIo) { val _ = runCatching { store.savePaths(paths) } }
        if (notificationServiceRunning) refreshServiceStatus()
    }

    override fun connectionChanged(machine: Machine) {
        discover()
    }

    /**
     * Told of a new thread that didn't start, by its draft id, so its draft is
     * listed again even with no screen open (the app may have only the
     * notifications service then). Its text waits in [Machine.takeDraft].
     */
    var onNewThreadDraftReturned: ((machine: Machine, draftId: String) -> Unit)? = null

    override fun draftReturned(machine: Machine, key: String) {
        newThreadDraftId(key)?.let { id -> onNewThreadDraftReturned?.invoke(machine, id) }
    }

    /** Told of each Mac unpaired, after it's gone from [machines]: what the app keeps for it goes too. */
    var onUnpaired: ((hostId: String) -> Unit)? = null

    var onThreadsGone: ((hostId: String, threadIds: List<String>) -> Unit)? = null

    override fun threadsGone(machine: Machine, threadIds: List<String>) {
        onThreadsGone?.invoke(machine.hostId, threadIds)
    }

    /** Forget a Mac: this device must pair with it again. Nothing it sent stays. */
    fun unpair(hostId: String) {
        materializeMachines()
        registry[hostId]?.let(::unpair)
    }

    override fun unpair(machine: Machine) {
        val hostId = machine.hostId
        if (registry[hostId] !== machine) return
        registry.remove(hostId)
        machine.dispose()
        notifications.cancelHost(hostId)
        publish()
        onUnpaired?.invoke(hostId)
        // After any save in flight, so a quick unpair can't be saved over.
        scope.launch(storeIo) { store.remove(hostId) }
        // Its pictures go too. The cache doesn't say whose each is, so all go:
        // the other Macs' load again.
        val images = SingletonImageLoader.get(app)
        images.memoryCache?.clear()
        scope.launch(Dispatchers.IO) { images.diskCache?.clear() }
    }

    override fun notify(machine: Machine, info: NotificationInfo) {
        if (registry[machine.hostId] !== machine) return
        notifications.post(
            hostId = machine.hostId,
            hostName = machine.currentHostName(),
            multiMac = registry.items.size > 1,
            info = info,
        )
    }

    override fun withdrawNotify(machine: Machine, threadId: String) {
        if (registry[machine.hostId] !== machine) return
        notifications.cancelThread(machine.hostId, threadId)
    }

    override fun openThread(machine: Machine, threadId: String) {
        if (registry[machine.hostId] !== machine) return
        requestOpenThread(machine.hostId, threadId)
    }

    override fun openUrl(machine: Machine, open: OpenUrl) {
        if (registry[machine.hostId] !== machine) return
        if (open.panel != null) {
            _pendingLink.value = PendingLink(machine.hostId, open.url)
        } else {
            openInBrowser(open.url)
        }
    }

    /** An image from the Mac `hostId` hands out by ref; [maxPx] as [Machine.image]. */
    suspend fun image(hostId: String, ref: String, maxPx: Int? = null): ImageData {
        materializeMachines()
        return (registry[hostId] ?: throw IOException("Not paired with that computer")).image(ref, maxPx)
    }

    private companion object {
        fun deviceName(context: Context): String =
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
                ?.takeIf { it.isNotBlank() }
                ?: "${Build.MANUFACTURER} ${Build.MODEL}"
    }
}

/** A web link waiting to open in Mac [hostId]'s plugin panel for it ([Hub.pendingLink]). */
data class PendingLink(val hostId: String, val url: String)
