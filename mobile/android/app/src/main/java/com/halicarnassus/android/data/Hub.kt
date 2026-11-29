package com.halicarnassus.android.data

import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.net.nsd.NsdManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import coil3.SingletonImageLoader
import com.halicarnassus.core.ImageData
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.lanAddrOk
import com.halicarnassus.core.mdnsIdKey
import com.halicarnassus.core.mdnsService
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * A message or new thread on its way: `thread` for a message, `project` for
 * a new thread. Kept in memory only: it's gone if the app is closed.
 */
data class PendingSend(val op: String, val thread: String?, val project: String?, val text: String)

/**
 * A send's text, back as a draft. `warning`: it may have been sent anyway
 * (it went out, then its reply was lost), to show above the composer.
 */
data class ReturnedDraft(val text: String, val warning: String?)

/** The key a thread's returned draft goes by. */
fun draftKey(thread: String) = "thread:$thread"

/** The key the new-thread form's returned prompt goes by, per folder. */
fun newThreadDraftKey(project: String) = "new:$project"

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
class Hub(private val app: Application) : MachineOwner {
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

    /** The phone's networks as last reported (on a LAN, on Tailscale), for new Macs. */
    private var network: Pair<Boolean, Boolean>? = null
    /** The app's current theme tokens (`0xRRGGBBAA`) and dark flag, for new Macs. */
    private var theme: Pair<Map<String, UInt>, Boolean>? = null
    private var visible = false

    private val pause = Runnable { everyMachine().forEach(Machine::pause) }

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

    init {
        loadPairing()
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                main.removeCallbacks(pause)
                visible = true
                everyMachine().forEach(Machine::resume)
                discover()
            }

            override fun onStop(owner: LifecycleOwner) {
                // Not at once: picking a photo or a quick switch shouldn't drop the connection.
                main.postDelayed(pause, PAUSE_AFTER_MS)
                // Browsing costs battery: only while the app is on screen.
                visible = false
                discover()
            }
        })
        // Each core picks its path (local network or Tailscale) from these.
        NetworkWatch(app.getSystemService(ConnectivityManager::class.java), main) { onLan, onTailnet ->
            _tailscaleOn.value = onTailnet
            network = onLan to onTailnet
            everyMachine().forEach { it.networkChanged(onLan, onTailnet) }
        }.start()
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

    /** Browse for every Mac there is, while the app is on screen (browsing costs battery). */
    private fun discover() {
        discovery.update(visible, everyMachine().map { it.hostId }.filter { it.isNotEmpty() }.toSet())
    }

    private fun publish() {
        _machines.value = registry.items
        _active.value = registry.active
        discover()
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
                    val machines = stored.pairings.map { pairing ->
                        newMachine(pairing).also {
                            it.start()
                            replayLan(it)
                        }
                    }
                    registry.reset(machines, stored.active)
                    publish()
                    _startup.value = Startup.Ready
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
        if (!registry.select(hostId)) return
        publish()
        scope.launch(storeIo) { runCatching { store.setActive(hostId) } }
    }

    // -----------------------------------------------------------------------
    // Pairing

    /**
     * Pair with the Mac a pairing link names, on a connection of its own:
     * the paired Macs (that one too, if it's paired already) are left alone
     * until it succeeds.
     */
    fun pair(link: PairingInfo) {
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
        scope.launch(storeIo) { runCatching { store.savePaths(paths) } }
    }

    /** Forget a Mac: this device must pair with it again. Nothing it sent stays. */
    fun unpair(hostId: String) {
        registry[hostId]?.let(::unpair)
    }

    override fun unpair(machine: Machine) {
        val hostId = machine.hostId
        if (registry[hostId] !== machine) return
        registry.remove(hostId)
        machine.dispose()
        publish()
        // After any save in flight, so a quick unpair can't be saved over.
        scope.launch(storeIo) { store.remove(hostId) }
        // Its pictures go too. The cache doesn't say whose each is, so all go:
        // the other Macs' load again.
        val images = SingletonImageLoader.get(app)
        images.memoryCache?.clear()
        scope.launch(Dispatchers.IO) { images.diskCache?.clear() }
    }

    /** An image from the Mac `hostId` hands out by ref. */
    suspend fun image(hostId: String, ref: String): ImageData =
        (registry[hostId] ?: throw IOException("Not paired with that Mac")).image(ref)

    private companion object {
        const val PAUSE_AFTER_MS = 60_000L

        fun deviceName(context: Context): String =
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
                ?.takeIf { it.isNotBlank() }
                ?: "${Build.MANUFACTURER} ${Build.MODEL}"
    }
}
