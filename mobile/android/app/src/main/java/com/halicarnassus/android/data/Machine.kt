package com.halicarnassus.android.data

import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.SystemClock
import android.provider.OpenableColumns
import com.halicarnassus.android.BuildConfig
import com.halicarnassus.android.R
import com.halicarnassus.android.ui.SceneData
import com.halicarnassus.android.ui.toSceneData
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ArchiveOutcome
import com.halicarnassus.core.ArchivedPage
import com.halicarnassus.core.ArchivedTranscript
import com.halicarnassus.core.CapabilityNotice
import com.halicarnassus.core.Changes
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.Credentials
import com.halicarnassus.core.FileLines
import com.halicarnassus.core.HalClient
import com.halicarnassus.core.HeldOp
import com.halicarnassus.core.ImageData
import com.halicarnassus.core.InputEvent
import com.halicarnassus.core.LinkPanel
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.MessageMention
import com.halicarnassus.core.NewThreadOptions
import com.halicarnassus.core.SentMessage
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.OpenUrl
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.Platform
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.Secret
import com.halicarnassus.core.TerminalScreen
import com.halicarnassus.core.ThreadInfo
import com.halicarnassus.core.UiCommand
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiRow
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.ViewUpdate
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Live state of a single mounted plugin view on a [Machine]. */
sealed interface MountedViewState {
    data object Loading : MountedViewState
    data class Ready(val tree: UiTree) : MountedViewState
    data class Gone(val reason: String, val waiting: Boolean = false) : MountedViewState
}

/** What a [Machine] tells the [Hub] that owns it. Called on the main thread. */
interface MachineOwner {
    /** `machine` paired (or paired again) with the Mac: keep `pairing`. */
    fun paired(machine: Machine, pairing: Pairing)

    /** Where the paired Mac can be reached changed: keep it. */
    fun pathsChanged(machine: Machine, paths: MacPaths)

    /** The user asked to forget this Mac. */
    fun unpair(machine: Machine)

    /**
     * A send or new thread didn't go: its text waits under [key] for [Machine.takeDraft].
     * Called on the main thread, screen or no screen.
     */
    fun draftReturned(machine: Machine, key: String) {}

    /** A thread notification arrived on this Mac's full connection. */
    fun notify(machine: Machine, info: NotificationInfo)

    /** A thread notification was withdrawn by the Mac. */
    fun withdrawNotify(machine: Machine, threadId: String)

    /** A plugin panel action asked to open this conversation on the phone. */
    fun openThread(machine: Machine, threadId: String) {}

    /** The Mac, connected, no longer lists these threads (archived, deleted, or gone while away). */
    fun threadsGone(machine: Machine, threadIds: List<String>) {}

    /**
     * A plugin panel action opened this web page on the phone: in [OpenUrl.panel]
     * (a plugin's phone panel claims the link) or else the browser.
     */
    fun openUrl(machine: Machine, open: OpenUrl) {}

    /** Connection state changed (e.g. Connected <-> Waiting), so [Hub] can scope LAN discovery. */
    fun connectionChanged(machine: Machine) {}
}

/** Insert [key] -> [value] into an LRU-ordered map, evicting the oldest entries past [maxEntries]. */
internal fun <V> putBoundedLru(
    current: Map<String, V>,
    key: String,
    value: V,
    maxEntries: Int,
): Map<String, V> {
    val next = LinkedHashMap<String, V>(current)
    next.remove(key)
    next[key] = value
    while (next.size > maxEntries) {
        val oldest = next.keys.firstOrNull() ?: break
        next.remove(oldest)
    }
    return next
}

/**
 * Bounded vector scene and built-in icon caches for a [Machine].
 *
 * On pause, built-in icons are cleared (screens re-fetch them on demand when resumed),
 * while plugin vector scenes are kept because the Rust core skips resending already-emitted
 * `(plugin, name, version)` scenes after resume.
 */
internal class MachineCaches(
    private val maxScenes: Int = Machine.MAX_CACHED_SCENES,
    private val maxIcons: Int = Machine.MAX_CACHED_ICONS,
) {
    val loadingIcons = HashSet<String>()

    /** Icons asked for again while a fetch was in flight: fetched once more when it lands. */
    private val staleIcons = HashSet<String>()

    private val _scenes = MutableStateFlow<Map<String, SceneData>>(emptyMap())
    val scenes: StateFlow<Map<String, SceneData>> = _scenes.asStateFlow()

    private val _icons = MutableStateFlow<Map<String, SceneData>>(emptyMap())
    val icons: StateFlow<Map<String, SceneData>> = _icons.asStateFlow()

    fun putScenes(entries: List<Pair<String, SceneData>>) {
        if (entries.isEmpty()) return
        val next = LinkedHashMap(_scenes.value)
        for ((key, scene) in entries) {
            next.remove(key)
            next[key] = scene
        }
        while (next.size > maxScenes) {
            val oldest = next.keys.firstOrNull() ?: break
            next.remove(oldest)
        }
        _scenes.value = next
    }

    fun putIcon(name: String, scene: SceneData) {
        _icons.value = putBoundedLru(_icons.value, name, scene, maxIcons)
    }

    /** The plugin icons held (`<plugin id>/<name>`), to ask for again: they change with their plugin. */
    fun pluginIconNames(): List<String> = _icons.value.keys.filter { '/' in it }

    /**
     * Whether to fetch icon [name] now. Not while a fetch of it is in flight: a [refetch] then
     * marks it, so it's asked again once that one lands (its answer may be from before the change).
     */
    fun startIconFetch(name: String, refetch: Boolean): Boolean {
        if (loadingIcons.add(name)) return true
        if (refetch) staleIcons.add(name)
        return false
    }

    /**
     * A fetch of icon [name] landed: keep [scene] (none: the old one stays). True when it was
     * asked for again meanwhile, so fetch it once more.
     */
    fun finishIconFetch(name: String, scene: SceneData?): Boolean {
        loadingIcons.remove(name)
        if (scene != null) putIcon(name, scene)
        return staleIcons.remove(name)
    }

    /** The connection came back: no fetch is in flight any more. */
    fun onReconnect() {
        loadingIcons.clear()
        staleIcons.clear()
    }

    fun onPause() {
        loadingIcons.clear()
        staleIcons.clear()
        _icons.value = emptyMap()
    }

    fun clearAll() {
        loadingIcons.clear()
        staleIcons.clear()
        _scenes.value = emptyMap()
        _icons.value = emptyMap()
    }
}

/**
 * One Mac: its own Rust core ([HalClient]) plus what it needs from Android
 * (TCP sockets, a timer, Bonjour). Screens showing that Mac's projects,
 * threads and conversations read its flows and call its actions; the [Hub]
 * keeps one per paired Mac (and one for a Mac being paired).
 *
 * The core calls [wake] when something changed; one coroutine takes the
 * changes off the main thread (parsing markdown there) and applies them on
 * it, at most once a frame, however fast a reply streams.
 */
class Machine internal constructor(
    private val app: Application,
    private val owner: MachineOwner,
    private val main: Handler,
    deviceName: String,
    /** The phone's Tailscale state, shared by every Mac. */
    val tailscaleOn: StateFlow<Boolean>,
    saved: Pairing?,
) : Platform, ArchiveApi {
    private val timerToken = Any()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val wakes = Channel<Unit>(Channel.CONFLATED)
    private val worker = Dispatchers.Default.limitedParallelism(1)
    private val transcripts = HashMap<String, TranscriptState>()
    private val mountedViews = HashMap<ULong, MutableStateFlow<MountedViewState>>()
    private val viewRows = HashMap<ULong, MutableStateFlow<Map<String, Map<String, UiRow>>>>()
    private val viewCommands = HashMap<ULong, MutableStateFlow<List<UiCommand>>>()
    private val viewRefused = HashMap<ULong, MutableStateFlow<CapabilityNotice?>>()
    private val viewTerminalTicks = HashMap<ULong, MutableStateFlow<Map<String, Long>>>()
    private val viewInputFlushers = HashMap<ULong, MutableMap<String, () -> Unit>>()
    private val emptyRows: StateFlow<Map<String, Map<String, UiRow>>> = MutableStateFlow(emptyMap())
    private val emptyCommands: StateFlow<List<UiCommand>> = MutableStateFlow(emptyList())
    private val emptyRefused: StateFlow<CapabilityNotice?> = MutableStateFlow(null)
    private val emptyTerminalTicks: StateFlow<Map<String, Long>> = MutableStateFlow(emptyMap())
    private val caches = MachineCaches()

    /** Vector scenes delivered by the Mac for mounted plugin views, keyed by `UiScene.key`. */
    val scenes: StateFlow<Map<String, SceneData>> = caches.scenes

    /** Built-in Mac icons fetched on demand as vector scenes, keyed by icon name. */
    val icons: StateFlow<Map<String, SceneData>> = caches.icons

    // Debug builds also take test hosts outside the tailnet's rules (see `HalClient::new`).
    private val client = HalClient(this, deviceName, false, BuildConfig.DEBUG, secretRequests = true)
    private val transport = SocketTransport(app, client, threadPrefix = "hal")
    private var started = false

    /**
     * Closed: the Mac was unpaired, replaced or its pairing given up. Set on
     * the main thread; read anywhere (a Coil fetch, a socket thread).
     */
    @Volatile
    private var disposed = false

    /** Which Machine this is: a Mac paired again gets a new one with the same [hostId]. */
    val instanceId: Long = nextInstance.incrementAndGet()

    /** The pairing, token and all: never leaves the Machine. */
    private var saved: Pairing? = saved

    /** A pairing link being tried with this client. */
    private var pairingWith: PairingInfo? = null

    private val _connection = MutableStateFlow<ConnectionState>(ConnectionState.NotPaired)
    val connection: StateFlow<ConnectionState> = _connection.asStateFlow()

    private val _projects = MutableStateFlow<List<ProjectInfo>>(emptyList())
    val projects: StateFlow<List<ProjectInfo>> = _projects.asStateFlow()

    private val _threads = MutableStateFlow<Map<String, ThreadInfo>>(emptyMap())
    val threads: StateFlow<Map<String, ThreadInfo>> = _threads.asStateFlow()

    /** Whether the Mac sends items cut short whole (kept through a dropped connection, as the archive's). */
    private var supportsDetail = false

    /**
     * The Mac takes the archive's calls (list pages, preview, restore, delete,
     * archive), as it said when last connected. False until then, and with an
     * older Mac.
     */
    private val _supportsArchive = MutableStateFlow(false)
    val supportsArchive: StateFlow<Boolean> = _supportsArchive.asStateFlow()

    /**
     * Goes up each time the Mac's archive changed (a thread archived, restored
     * or deleted, here or anywhere) and on each reconnect: archived lists read
     * again when it moves. Archived threads never enter [threads].
     */
    private val _archiveRevision = MutableStateFlow(0L)
    val archiveRevision: StateFlow<Long> = _archiveRevision.asStateFlow()

    /** Threads this phone archived (or discarded), for the Project Hub to offer Undo. */
    private val _archived = Channel<ArchivedNotice>(capacity = 8, onBufferOverflow = BufferOverflow.DROP_OLDEST)
    val archived: Flow<ArchivedNotice> = _archived.receiveAsFlow()

    /**
     * Each project's opted-in phone panels, for the projects something has
     * asked about: the Project Hub and a thread pushed over it can show
     * different projects' at once.
     */
    private val panelsByProject = HashMap<String, ProjectPanels>()

    /**
     * One project's panel list. A catalog arriving while nothing collects it
     * (its screen is gone, or the app is in the background) only marks it
     * stale; it's read again when something collects it next.
     */
    private inner class ProjectPanels(val project: String) {
        val flow = MutableStateFlow(read())
        var stale = false
        val watch: Job = scope.launch {
            flow.subscriptionCount.collect { n -> if (n > 0 && stale) refresh() }
        }

        fun read(): List<PanelInfo> = orNull { client.panelsFor(project) }.orEmpty()

        fun refresh() {
            stale = false
            flow.value = read()
        }
    }
    private val noPanels: StateFlow<List<PanelInfo>> = MutableStateFlow(emptyList())

    /** App-wide opted-in phone panels, refreshed whenever the Mac sends a new catalog. */
    private val _appPanels = MutableStateFlow<List<PanelInfo>>(emptyList())
    val appPanels: StateFlow<List<PanelInfo>> = _appPanels.asStateFlow()

    /** Whether the Mac has sent a catalog (or connected on an older host without one). */
    private val _catalogLoaded = MutableStateFlow(false)
    val catalogLoaded: StateFlow<Boolean> = _catalogLoaded.asStateFlow()

    /** The Mac this is, once paired (no token). */
    private val _pairing = MutableStateFlow(saved?.let(::macOf))
    val pairing: StateFlow<PairedMac?> = _pairing.asStateFlow()

    /** Something the user should know that isn't the connection (a pairing that couldn't be saved). */
    private val _problem = MutableStateFlow<String?>(null)
    val problem: StateFlow<String?> = _problem.asStateFlow()

    /** The Mac's id: the saved one, else the one being paired with. */
    val hostId: String
        get() = saved?.paths?.macId ?: pairingWith?.paths?.macId.orEmpty()

    init {
        scope.launch {
            while (!disposed) {
                wakes.receive()
                val changes = withContext(worker) { orNull { client.takeChanges() } } ?: break
                apply(changes)
                delay(FRAME_MS)
            }
        }
    }

    /**
     * Calls into the core that may come after [dispose] (a screen still
     * open, a fetch under way): once closed, the core throws
     * [IllegalStateException], which these turn into what a lost
     * connection gives.
     */
    private inline fun <T> live(call: () -> T): T {
        if (disposed) throw ClientException.Disconnected(app.getString(R.string.error_mac_forgotten))
        return try {
            call()
        } catch (e: IllegalStateException) {
            if (!disposed) throw e
            throw ClientException.Disconnected(app.getString(R.string.error_mac_forgotten))
        }
    }

    /** As [live], for calls with nothing to report: after [dispose] they do nothing. */
    private inline fun quietly(call: () -> Unit) {
        orNull(call)
    }

    private inline fun <T> orNull(call: () -> T): T? {
        if (disposed) return null
        return try {
            call()
        } catch (e: IllegalStateException) {
            if (!disposed) throw e
            null
        }
    }

    /** Connect with the saved pairing (once the network and lifecycle are known). */
    internal fun start() {
        if (!started) connectSaved()
    }

    private fun apply(changes: Changes) {
        changes.connection?.let { nextConn ->
            val wasConnected = _connection.value is ConnectionState.Connected
            _connection.value = nextConn
            // Kept through a dropped connection, so the archive's controls don't come and go.
            if (nextConn is ConnectionState.Connected) {
                _supportsArchive.value = orNull { client.supportsArchive() } == true
                supportsDetail = orNull { client.supportsDetail() } == true
                transcripts.values.forEach { it.supportsDetail = supportsDetail }
            }
            if (!wasConnected && nextConn is ConnectionState.Connected) {
                // Whatever changed in the archive while away: read it again.
                _archiveRevision.value++
                caches.onReconnect()
                refetchPluginIcons()
                // Older Macs send no Catalog event: treat Connected as catalog known (empty)
                // until a Catalog event arrives with panels.
                _catalogLoaded.value = true
            }
            owner.connectionChanged(this)
        }
        changes.projects?.let { _projects.value = it }
        if (changes.archiveChanged) _archiveRevision.value++
        changes.held?.let { _heldOps.value = applyHeldOps(_heldOps.value, it) }
        changes.catalog?.let {
            refreshPanels()
            // Plugins loaded or changed: their icons may have too.
            refetchPluginIcons()
            _catalogLoaded.value = true
        }
        // A plugin without phone panels changes no catalog when it loads: its name says so.
        if (changes.pluginsChanged) refetchPluginIcons()
        if (changes.threads.isNotEmpty() || changes.removedThreads.isNotEmpty()) {
            val next = _threads.value.toMutableMap()
            changes.removedThreads.forEach { next.remove(it) }
            changes.threads.forEach { next[it.id] = it }
            _threads.value = next
            if (changes.removedThreads.isNotEmpty() && _connection.value is ConnectionState.Connected) {
                owner.threadsGone(this, changes.removedThreads)
            }
        }
        if (changes.scenes.isNotEmpty()) {
            caches.putScenes(changes.scenes.map { it.key to it.toSceneData() })
        }
        for (update in changes.views) {
            when (update) {
                is ViewUpdate.Tree -> {
                    val viewId = update.tree.view
                    mountedViews[viewId]?.value = MountedViewState.Ready(update.tree)
                    pruneRowsForTree(viewId, update.tree)
                }
                is ViewUpdate.Gone -> {
                    mountedViews[update.view]?.value = MountedViewState.Gone(update.reason, update.waiting)
                    // Core clears rows/commands on ViewGone even when waiting; clear ours so stale
                    // commands or refusal banners never linger across restarts or plugin reloads.
                    viewRows[update.view]?.value = emptyMap()
                    viewCommands[update.view]?.value = emptyList()
                    viewTerminalTicks[update.view]?.value = emptyMap()
                    viewRefused[update.view]?.value = null
                }
            }
        }
        for (batch in changes.rows) {
            val flow = viewRows[batch.view] ?: continue
            val current = flow.value
            val existingList = current[batch.list]
            val merged = LinkedHashMap<String, UiRow>(
                (existingList?.size ?: 0) + batch.rows.size,
            )
            if (existingList != null) merged.putAll(existingList)
            for (row in batch.rows) {
                merged[row.key] = row
            }
            flow.value = current + (batch.list to merged)
        }
        for (entry in changes.commands) {
            viewCommands[entry.view]?.value = entry.commands
        }
        for (notice in changes.refused) {
            val target = notice.view?.let { viewRefused[it] }
            if (target != null && target.subscriptionCount.value > 0) {
                target.value = notice
            } else {
                val fallback = notice.reason.ifBlank {
                    app.getString(R.string.capability_refused_fallback, notice.capability, notice.plugin)
                }
                _notices.tryEmit(fallback)
            }
        }
        changes.openThread?.let { threadId ->
            owner.openThread(this, threadId)
        }
        changes.openUrl?.let { open ->
            owner.openUrl(this, open)
        }
        if (changes.terminals.isNotEmpty()) {
            val byView = changes.terminals.groupBy { it.view }
            for ((viewId, items) in byView) {
                val flow = viewTerminalTicks[viewId] ?: continue
                val next = flow.value.toMutableMap()
                for (tc in items) {
                    next[tc.process] = (next[tc.process] ?: 0L) + 1L
                }
                flow.value = next
            }
        }
        changes.copyText?.let { text ->
            val clip = app.getSystemService(ClipboardManager::class.java)
            clip?.setPrimaryClip(ClipData.newPlainText("Halicarnassus", text))
            // Android 13+ shows its own system clipboard confirmation toast.
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                _notices.tryEmit(app.getString(R.string.action_copied))
            }
        }
        for (patch in changes.transcripts) {
            transcripts[patch.thread]?.apply(patch)
        }
        for (update in changes.details) {
            transcripts[update.thread]?.apply(update)
        }
        for (thread in changes.withdrawnNotifications) {
            owner.withdrawNotify(this, thread)
        }
        for (info in changes.notifications) {
            owner.notify(this, info)
        }
    }

    // -----------------------------------------------------------------------
    // What the Hub fans out to every Mac

    internal fun currentPairing(): Pairing? = saved

    internal fun currentHostName(): String = _pairing.value?.hostName ?: saved?.hostName.orEmpty()

    /** Keep in-memory pairing paths up to date when the background notification client learns newer ones. */
    internal fun updatePaths(paths: MacPaths) {
        val now = saved ?: return
        if (disposed || now.paths.macId != paths.macId || now.paths == paths) return
        saved = now.copy(paths = paths)
        _pairing.value = _pairing.value?.copy(
            hasTailnet = paths.tailnet != null,
            lan = paths.lan,
            tailnet = paths.tailnet,
        )
    }

    internal fun setTheme(tokens: Map<String, UInt>, dark: Boolean) = quietly { client.setTheme(tokens, dark) }

    internal fun networkChanged(onLan: Boolean, onTailnet: Boolean) = quietly { client.networkChanged(onLan, onTailnet) }

    /** The app came on screen. */
    internal fun resume() {
        if (!started && saved != null) {
            connectSaved()
        } else {
            quietly { client.resume() }
        }
    }

    internal fun pause() {
        quietly { client.pause() }
        caches.onPause()
    }

    /** Bonjour (the Hub's, shared by every Mac) found this Mac at `addr`. */
    internal fun lanFound(addr: String) = quietly { client.lanFound(addr) }

    internal fun lanLost() = quietly { client.lanLost() }

    // -----------------------------------------------------------------------
    // Pairing and the connection

    private fun connectSaved() {
        val pairing = saved ?: return
        started = true
        quietly { client.setServer(pairing.paths, Credentials.Device(pairing.deviceId, Secret(pairing.token))) }
    }

    /**
     * Pair with the Mac a pairing link names. Always on a new Machine: one
     * already paired with that Mac is left alone until this succeeds.
     */
    internal fun pair(link: PairingInfo) {
        pairingWith = link
        quietly { client.setServer(link.paths, Credentials.PairingCode(link.code)) }
    }

    internal fun confirmPairing(matches: Boolean) = quietly { client.confirmPairing(matches) }

    /** Forget this Mac: this device must pair with it again. */
    fun unpair() = owner.unpair(this)

    /** Try to connect again now (after a refusal too). */
    fun retry() {
        if (_connection.value is ConnectionState.Refused && saved != null) {
            connectSaved()
        } else {
            quietly { client.retryNow() }
        }
    }

    /** Hang up for good and let go of the core. Nothing it held stays. Main thread. */
    internal fun dispose() {
        if (disposed) return
        transcripts.keys.forEach(client::closeThread)
        transcripts.clear()
        mountedViews.keys.forEach(client::unmountView)
        mountedViews.clear()
        viewRows.clear()
        viewCommands.clear()
        viewRefused.clear()
        viewTerminalTicks.clear()
        viewInputFlushers.clear()
        caches.clearAll()
        panelsByProject.values.forEach { it.flow.value = emptyList() }
        _appPanels.value = emptyList()
        _catalogLoaded.value = false
        _supportsArchive.value = false
        supportsDetail = false
        client.forget()
        disposed = true
        main.removeCallbacksAndMessages(timerToken)
        scope.cancel()
        transport.closeAll()
        returnedDrafts.clear()
        threadNotes.clear()
        _pending.value = emptyList()
        _heldOps.value = emptyMap()
        client.close()
    }

    // -----------------------------------------------------------------------
    // Plugin views

    /**
     * Opted-in phone panels for [project], filtered by the core's `HalClient.panelsFor`
     * and refreshed whenever the Mac sends a new catalog. Main thread only.
     */
    fun panelsFor(project: String): StateFlow<List<PanelInfo>> {
        if (project.isEmpty()) return noPanels
        val entry = panelsByProject.getOrPut(project) { ProjectPanels(project) }
        if (entry.stale) entry.refresh()
        return entry.flow.asStateFlow()
    }

    /**
     * After a new catalog: read again the lists something collects, mark the
     * rest stale, and forget idle ones for projects the Mac no longer lists.
     */
    private fun refreshPanels() {
        val listed = _projects.value.mapTo(HashSet()) { it.path }
        val it = panelsByProject.values.iterator()
        while (it.hasNext()) {
            val entry = it.next()
            when {
                entry.flow.subscriptionCount.value > 0 -> entry.refresh()
                entry.project !in listed -> {
                    entry.watch.cancel()
                    it.remove()
                }
                else -> entry.stale = true
            }
        }
        _appPanels.value = orNull { client.appPanels() }.orEmpty()
    }

    /**
     * The plugin panel a tapped web link opens in on the phone (a Mac plugin
     * claims such links and has a phone panel for them), or `null`: the browser.
     */
    fun linkPanel(url: String): LinkPanel? = orNull { client.linkPanel(url) }

    /** Check the current catalog even if this project has no panel subscribers. */
    fun hasPanel(project: String, show: String): Boolean =
        orNull { client.panelsFor(project).any { it.show == show } } == true

    /**
     * Mount a plugin panel view on the Mac and return its handle plus a
     * [StateFlow] of its rendered trees. Main thread only.
     */
    fun mountView(
        show: String,
        props: String,
        widthDp: Float,
        heightDp: Float = 0f,
        project: String? = null,
        thread: String? = null,
    ): Pair<ULong, StateFlow<MountedViewState>>? {
        val handle = orNull { client.mountView(show, props, widthDp, heightDp, project, thread) } ?: return null
        return track(handle)
    }

    /**
     * Mount the panel in slot [slot] of view [parent] (a `UiKind.Slot` of its
     * tree) and return its handle plus a [StateFlow] of its trees. It goes with
     * its parent. Main thread only.
     */
    fun mountSlot(
        parent: ULong,
        slot: String,
        show: String,
        props: String,
        widthDp: Float,
        heightDp: Float = 0f,
    ): Pair<ULong, StateFlow<MountedViewState>>? {
        val handle = orNull { client.mountSlot(parent, slot, show, props, widthDp, heightDp) } ?: return null
        return track(handle)
    }

    private fun track(handle: ULong): Pair<ULong, StateFlow<MountedViewState>> {
        val flow = MutableStateFlow<MountedViewState>(MountedViewState.Loading)
        mountedViews[handle] = flow
        viewRows[handle] = MutableStateFlow(emptyMap())
        viewCommands[handle] = MutableStateFlow(orNull { client.viewCommands(handle) }.orEmpty())
        viewRefused[handle] = MutableStateFlow(null)
        viewTerminalTicks[handle] = MutableStateFlow(emptyMap())
        return handle to flow.asStateFlow()
    }

    fun resizeView(view: ULong, widthDp: Float, heightDp: Float = 0f) =
        quietly { client.resizeView(view, widthDp, heightDp) }

    fun unmountView(view: ULong) {
        mountedViews.remove(view)
        viewRows.remove(view)
        viewCommands.remove(view)
        viewRefused.remove(view)
        viewTerminalTicks.remove(view)
        viewInputFlushers.remove(view)
        quietly { client.unmountView(view) }
    }

    /** Register a callback that flushes pending debounced edits for [inputId] before actions/commands. */
    fun registerInputFlusher(view: ULong, inputId: String, flush: () -> Unit) {
        viewInputFlushers.getOrPut(view) { LinkedHashMap() }[inputId] = flush
    }

    fun unregisterInputFlusher(view: ULong, inputId: String, flush: () -> Unit) {
        val map = viewInputFlushers[view] ?: return
        if (map[inputId] === flush) {
            map.remove(inputId)
            if (map.isEmpty()) viewInputFlushers.remove(view)
        }
    }

    /** Flush any pending debounced text-input edits on [view] synchronously. */
    fun flushViewInputs(view: ULong) {
        val flushers = viewInputFlushers[view]?.values?.toList() ?: return
        for (flush in flushers) {
            flush()
        }
    }

    fun viewAction(view: ULong, action: String) {
        flushViewInputs(view)
        quietly { client.viewAction(view, action) }
    }

    fun viewInput(view: ULong, input: String, text: String, cursor: UInt, event: InputEvent) =
        quietly { client.viewInput(view, input, text, cursor, event) }

    fun listRows(view: ULong, list: String, start: UInt, count: UInt) =
        quietly { client.listRows(view, list, start, count) }

    /** Cached lazy-list rows for [view], keyed by list id then row key. Main thread only. */
    fun rowsFor(view: ULong): StateFlow<Map<String, Map<String, UiRow>>> =
        viewRows[view]?.asStateFlow() ?: emptyRows

    /** Phone-enabled commands offered by [view]'s plugin (for the ⋮ sheet). Main thread only. */
    fun commandsFor(view: ULong): StateFlow<List<UiCommand>> =
        viewCommands[view]?.asStateFlow() ?: emptyCommands

    fun runViewCommand(view: ULong, command: String) {
        flushViewInputs(view)
        quietly { client.runViewCommand(view, command) }
    }

    /** Most recent capability refusal notice for [view], until dismissed. Main thread only. */
    fun refusedFor(view: ULong): StateFlow<CapabilityNotice?> =
        viewRefused[view]?.asStateFlow() ?: emptyRefused

    fun dismissRefused(view: ULong) {
        viewRefused[view]?.value = null
    }

    /** Per-process output change counters for [view]'s terminals. Main thread only. */
    fun terminalTicksFor(view: ULong): StateFlow<Map<String, Long>> =
        viewTerminalTicks[view]?.asStateFlow() ?: emptyTerminalTicks

    suspend fun terminalScreen(view: ULong, process: String): TerminalScreen =
        live { client.terminalScreen(view, process) }

    suspend fun fileLines(view: ULong, file: UInt, start: ULong, count: UInt): FileLines =
        live { client.fileLines(view, file, start, count) }

    private fun pruneRowsForTree(view: ULong, tree: UiTree) {
        val flow = viewRows[view] ?: return
        val current = flow.value
        if (current.isEmpty()) return
        val activeLists = HashMap<String, Set<String>>()
        for (node in tree.nodes) {
            val lazy = node.kind as? UiKind.LazyList ?: continue
            activeLists[lazy.id] = lazy.items.toHashSet()
        }
        if (activeLists.isEmpty()) {
            flow.value = emptyMap()
            return
        }
        var changed = false
        val pruned = HashMap<String, Map<String, UiRow>>(activeLists.size)
        for ((listId, rows) in current) {
            val allowed = activeLists[listId]
            if (allowed == null) {
                changed = true
                continue
            }
            if (rows.keys.all { it in allowed }) {
                pruned[listId] = rows
            } else {
                changed = true
                val kept = rows.filterKeys { it in allowed }
                if (kept.isNotEmpty()) pruned[listId] = kept
            }
        }
        if (changed) flow.value = pruned
    }

    /** Fetch a Mac icon scene once and publish it in [icons]. Main thread only. */
    fun requestIcon(name: String) {
        if (caches.icons.value.containsKey(name)) return
        fetchIcon(name)
    }

    /**
     * Ask again for every plugin icon held: the Mac answers what the plugin registers now (or the
     * generic icon while it's still loading). The old scene stays until the answer.
     */
    private fun refetchPluginIcons() {
        caches.pluginIconNames().forEach { fetchIcon(it, refetch = true) }
    }

    private fun fetchIcon(name: String, refetch: Boolean = false) {
        if (!caches.startIconFetch(name, refetch)) return
        scope.launch {
            val scene = orNull { client.icon(name) }?.toSceneData()
            if (caches.finishIconFetch(name, scene)) fetchIcon(name)
        }
    }

    // -----------------------------------------------------------------------
    // Threads

    /** Follow a thread's transcript until [closeThread]. Main thread only. */
    fun openThread(thread: String): TranscriptState {
        val state = transcripts.getOrPut(thread) {
            TranscriptState(thread).apply {
                supportsDetail = this@Machine.supportsDetail
                fetchDetail = { item, part -> quietly { client.requestDetail(thread, item, part) } }
            }
        }
        if (state.viewers++ == 0) quietly { client.openThread(thread) }
        return state
    }

    fun closeThread(thread: String) {
        val state = transcripts[thread] ?: return
        if (--state.viewers == 0) {
            transcripts.remove(thread)
            quietly { client.closeThread(thread) }
        }
    }

    fun loadEarlier(thread: String) = quietly { client.loadEarlier(thread) }

    // -----------------------------------------------------------------------
    // The archive: read on demand, never followed like a live thread.

    override suspend fun archivedThreads(project: String, query: String?, limit: UInt, offset: UInt, under: String?): ArchivedPage =
        live { client.archivedThreads(project, query, limit, offset, families = true, under = under) }

    override suspend fun openArchived(thread: String, archiveGen: ULong, last: UInt): ArchivedTranscript =
        live { client.openArchived(thread, archiveGen, last) }

    override suspend fun earlierArchived(thread: String, archiveGen: ULong, before: Long, count: UInt): ArchivedTranscript =
        live { client.earlierArchived(thread, archiveGen, before, count) }

    /**
     * Archive [thread] ([force]: stop it first if it's busy). One archived
     * (or dropped, when empty) is announced on [archived], for the hub's Undo.
     */
    override suspend fun archiveThread(thread: String, force: Boolean): ArchiveOutcome {
        val outcome = live { client.archiveThread(thread, force) }
        _archived.trySend(ArchivedNotice(thread, outcome.takeIf { it.archived }?.archiveGen, SystemClock.elapsedRealtime()))
        return outcome
    }

    override suspend fun unarchiveThread(thread: String, archiveGen: ULong) =
        live { client.unarchiveThread(thread, archiveGen) }

    override suspend fun deleteArchivedThread(thread: String, archiveGen: ULong) =
        live { client.deleteArchivedThread(thread, archiveGen) }

    /** The models a new thread in `cwd` can use; its project's default is marked. */
    suspend fun models(cwd: String?): List<ModelInfo> = live { client.models(cwd) }

    // -----------------------------------------------------------------------
    // Messages and new threads: they belong to the Machine, not the screen
    // that made them, because the core holds them while disconnected (and
    // sends them once the Mac is back) whether or not that screen is still open.

    /** Sent but not yet answered: waiting for the connection, or on the way. */
    private val _pending = MutableStateFlow<List<PendingSend>>(emptyList())
    val pending: StateFlow<List<PendingSend>> = _pending.asStateFlow()

    /** Held ops as the core last reported them (`Changes.held`), keyed by `op`:
     * `false` while waiting locally (cancellable), `true` once sealed and sent. */
    private val _heldOps = MutableStateFlow<Map<String, Boolean>>(emptyMap())
    val heldOps: StateFlow<Map<String, Boolean>> = _heldOps.asStateFlow()

    /** Texts put back after a send failed, by [draftKey], for their screen to take. */
    private val returnedDrafts = HashMap<String, ReturnedDraft>()
    private val _draftReturned = MutableSharedFlow<String>(extraBufferCapacity = 16)
    val draftReturned: SharedFlow<String> = _draftReturned.asSharedFlow()

    /** Things to tell the user that belong to no screen in particular. */
    private val _notices = MutableSharedFlow<String>(extraBufferCapacity = 16)
    val notices: SharedFlow<String> = _notices.asSharedFlow()

    fun supportsMentions() = orNull { client.supportsMentions() } == true

    suspend fun searchIssues(project: String, query: String) = live { client.searchIssues(project, query) }

    /** Send a message (it waits for the connection if there's none). */
    fun send(
        thread: String,
        draft: String,
        message: SentMessage,
        images: List<String>,
        queue: Boolean,
        restoreClosed: (String, String, String) -> Unit,
    ) {
        val pending = PendingSend(newOp(), thread = thread, project = null, text = message.text)
        hold(pending, draftKey(thread), draft, restoreClosed) {
            live {
                if (message.mentions.isEmpty()) client.send(thread, message.text, images, queue, pending.op)
                else client.sendWithMentions(thread, message.text, images, queue, pending.op, message.mentions)
            }
        }
    }

    /**
     * Start a thread (it waits for the connection if there's none); completes with its id.
     * If it doesn't start, its prompt comes back under [newThreadDraftKey] of [draftId].
     */
    fun newThread(options: NewThreadOptions, draftId: String, draft: String, mentions: List<MessageMention>): Deferred<String> {
        val op = newOp()
        val pending = PendingSend(op, thread = null, project = options.cwd, text = options.prompt)
        return hold(pending, newThreadDraftKey(draftId), draft) {
            live {
                if (mentions.isEmpty()) client.newThread(options.copy(op = op))
                else client.newThreadWithMentions(options.copy(op = op), mentions)
            }
        }
    }

    private fun <T> hold(
        pending: PendingSend,
        draft: String,
        original: String,
        restoreClosed: ((String, String, String) -> Unit)? = null,
        call: suspend () -> T,
    ): Deferred<T> {
        _pending.value += pending
        return scope.async {
            try {
                call()
            } catch (e: ClientException) {
                // Not sent: the text goes back where it was written.
                // It went out once and may have run: the screen says so.
                val warning = (e as? ClientException.Unconfirmed)?.message
                val returned = ReturnedDraft(original, warning)
                val thread = pending.thread
                if (thread == null || restoreClosed == null) {
                    returnedDrafts[draft] = returned
                } else {
                    returned.restoreThread(thread in transcripts, { restoreClosed(hostId, thread, it) }) {
                        returnedDrafts[draft] = it
                    }
                }
                _draftReturned.tryEmit(draft)
                owner.draftReturned(this@Machine, draft)
                if (e !is ClientException.Cancelled) _notices.tryEmit(e.message.orEmpty())
                throw e
            } finally {
                _pending.value -= pending
            }
        }
    }

    /** Take back a message or new thread still waiting for the connection. */
    fun cancel(pending: PendingSend) {
        try {
            live { client.cancelHeld(pending.op) }
        } catch (e: ClientException) {
            if (e is ClientException.AlreadySent && _pending.value.any { it.op == pending.op }) {
                // Reconnected and sent between render and tap: keep the draft
                // untouched and show it as sent until the next snapshot.
                _heldOps.value = _heldOps.value + (pending.op to true)
            }
            _notices.tryEmit(e.message.orEmpty())
        }
    }

    /**
     * Restore archived [thread], then [send] to it. One that isn't restored is
     * a notice, and nothing is sent. Done here, so closing the screen mid-call
     * drops neither the message nor the reason.
     */
    fun restoreThenSend(thread: String, archiveGen: ULong, send: () -> Unit): Job = scope.launch {
        val why = restoreForMessage(this@Machine, thread, archiveGen) { thread in threads.value }
        if (why == null) send() else _notices.tryEmit(why)
    }

    /**
     * Clear [thread]'s unseen mark without opening it (At a glance). Done
     * here, so closing the screen mid-call doesn't drop it. A refusal (an
     * older Mac) is a notice.
     */
    fun markSeen(thread: String) {
        scope.launch {
            try {
                live { client.markSeen(thread) }
            } catch (e: ClientException) {
                _notices.tryEmit(e.message.orEmpty())
            }
        }
    }

    /**
     * Undo archiving: restore it here, not on the screen that offered it, so
     * leaving that screen mid-call doesn't drop it. A refusal is a notice.
     */
    fun undoArchive(thread: String, archiveGen: ULong) {
        scope.launch {
            try {
                unarchiveThread(thread, archiveGen)
            } catch (e: ClientException) {
                _notices.tryEmit(e.message.orEmpty())
            }
        }
    }

    /**
     * Tell the user [text] on the Project Hub once it shows again (after a
     * screen over it closes): kept until it's read, unlike [notices].
     */
    fun noticeForHub(text: String) {
        _hubNotices.trySend(text)
    }

    private val _hubNotices = Channel<String>(capacity = 8, onBufferOverflow = BufferOverflow.DROP_OLDEST)
    val hubNotices: Flow<String> = _hubNotices.receiveAsFlow()

    /** Something to say on [thread]'s conversation when it next opens ("Thread restored"). */
    private val threadNotes = HashMap<String, String>()

    fun noteForThread(thread: String, text: String) {
        threadNotes[thread] = text
    }

    /** [noteForThread]'s text for [thread], once. */
    fun takeThreadNote(thread: String): String? = threadNotes.remove(thread)

    /** The text of a failed or cancelled send for this draft, once. */
    fun takeDraft(key: String): ReturnedDraft? = returnedDrafts.remove(key)

    suspend fun stop(thread: String) = live { client.stop(thread) }

    /** Cancel a queued message in a thread's outbox on the Mac. */
    suspend fun unqueue(thread: String, id: Long) = live { client.unqueue(thread, id) }

    /**
     * Switch a thread's model (a [ModelInfo.value] for its folder), and its effort with it.
     * `handover`: the user confirmed handing a started thread to another provider.
     */
    suspend fun setModel(
        thread: String,
        model: String,
        effort: String?,
        handover: Boolean = false,
        account: String? = null,
    ) = live { client.setModel(thread, model, effort, handover, account) }

    suspend fun setEffort(thread: String, effort: String) = live { client.setEffort(thread, effort) }

    /** A folder-gone notice's choice: its own folder makes the worktree again. */
    suspend fun moveThreadToFolder(thread: String, folder: String) =
        live { client.moveThreadToFolder(thread, folder) }

    suspend fun answerPermission(thread: String, item: Long, allow: Boolean, remember: Boolean) =
        live { client.answerPermission(thread, item, allow, remember) }

    suspend fun answerQuestion(thread: String, item: Long, answers: List<AnswerInfo>) =
        live { client.answerQuestion(thread, item, answers) }

    /** The value goes only in this request; null declines. */
    suspend fun answerSecret(thread: String, id: String, value: String?) =
        live { client.answerSecret(thread, id, value) }

    /** [maxPx]: the longest side wanted, for a thumbnail; null for the picture as it is. */
    suspend fun image(ref: String, maxPx: Int? = null): ImageData = live { client.image(ref, maxPx?.toUInt()) }

    /** Shrink a picked photo to a sensible size and hand it to the Mac; returns its ref. */
    suspend fun uploadPhoto(uri: Uri): String {
        val bytes = withContext(Dispatchers.IO) { jpeg(uri) }
        val name = withContext(Dispatchers.IO) { displayName(uri) }
            ?.substringBeforeLast('.')?.let { "$it.jpg" } ?: "photo.jpg"
        return live { client.upload(name, "image/jpeg", bytes) }
    }

    /** The picked file's name, as the picker gives it. */
    private fun displayName(uri: Uri): String? =
        app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) it.getString(0) else null
        }

    private fun jpeg(uri: Uri): ByteArray {
        val source = ImageDecoder.createSource(app.contentResolver, uri)
        val bitmap = ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
            val size = info.size
            val longest = maxOf(size.width, size.height)
            if (longest > MAX_PHOTO_SIDE) {
                val scale = MAX_PHOTO_SIDE.toFloat() / longest
                decoder.setTargetSize((size.width * scale).toInt(), (size.height * scale).toInt())
            }
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        }
        return ByteArrayOutputStream().use { out ->
            bitmap.compress(Bitmap.CompressFormat.JPEG, 85, out)
            bitmap.recycle()
            out.toByteArray()
        }
    }

    // -----------------------------------------------------------------------
    // Platform: what the core asks for. None of these call back into it directly.

    /**
     * Only ever an address that passed the core's checks: one from a pairing
     * link (`PairingLink::parse`), a Bonjour answer (`lan_addr_ok`: private
     * addresses only), or the paired Mac's Tailscale name. A plain TCP
     * connection: the core speaks WebSocket over it with its own limits,
     * and everything inside is encrypted end to end.
     */
    override fun openSocket(conn: ULong, host: String, port: UShort) {
        if (!disposed) transport.open(conn, host, port.toInt())
    }

    override fun sendBytes(conn: ULong, bytes: ByteArray) {
        if (!disposed) transport.send(conn, bytes)
    }

    override fun closeSocket(conn: ULong) {
        // Abandoned: no need for a closing handshake.
        transport.close(conn)
    }

    override fun setTimer(timer: ULong, delayMs: ULong) {
        if (disposed) return
        main.removeCallbacksAndMessages(timerToken)
        main.postAtTime(
            { quietly { client.onTimer(timer) } },
            timerToken,
            SystemClock.uptimeMillis() + delayMs.toLong(),
        )
    }

    override fun paired(paths: MacPaths, deviceId: String, token: Secret, hostName: String) {
        val pairing = Pairing(paths, deviceId, token.reveal(), hostName)
        main.post {
            if (disposed) return@post
            saved = pairing
            pairingWith = null
            _pairing.value = macOf(pairing)
            owner.paired(this, pairing)
        }
    }

    override fun pathsChanged(paths: MacPaths) {
        main.post {
            val now = saved ?: return@post
            if (disposed || now.paths.macId != paths.macId) return@post
            saved = now.copy(paths = paths)
            _pairing.value = _pairing.value?.copy(
                hasTailnet = paths.tailnet != null,
                lan = paths.lan,
                tailnet = paths.tailnet,
            )
            owner.pathsChanged(this, paths)
        }
    }

    override fun wake() {
        wakes.trySend(Unit)
    }

    /** Saving the pairing failed: say so (it's kept for this run). */
    internal fun pairingNotSaved(why: String) {
        _problem.value = app.getString(R.string.error_pairing_not_saved, why)
    }

    private fun macOf(pairing: Pairing) = PairedMac(
        macId = pairing.paths.macId,
        deviceId = pairing.deviceId,
        hostName = pairing.hostName,
        hasTailnet = pairing.paths.tailnet != null,
        lan = pairing.paths.lan,
        tailnet = pairing.paths.tailnet,
    )

    internal companion object {
        val nextInstance = java.util.concurrent.atomic.AtomicLong()
        const val FRAME_MS = 16L
        const val MAX_PHOTO_SIDE = 2048
        const val MAX_CACHED_SCENES = 128
        const val MAX_CACHED_ICONS = 256
    }
}

// An unconfirmed send must stay with its warning until the user sees it.
// A live composer must merge the returned text with any unsaved typing.
internal fun ReturnedDraft.restoreThread(
    threadOpen: Boolean,
    save: (String) -> Unit,
    keep: (ReturnedDraft) -> Unit,
) {
    if (threadOpen || warning != null) keep(this) else save(text)
}
