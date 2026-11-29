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
import com.halicarnassus.core.Changes
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.Credentials
import com.halicarnassus.core.HalClient
import com.halicarnassus.core.ImageData
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.NewThreadOptions
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.Platform
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.Secret
import com.halicarnassus.core.ThreadInfo
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.ViewUpdate
import com.halicarnassus.core.socketIdleMs
import com.halicarnassus.core.socketReadChunk
import java.io.ByteArrayOutputStream
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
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
) : Platform {
    private val sockets = ConcurrentHashMap<ULong, Connection>()
    private val timerToken = Any()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val wakes = Channel<Unit>(Channel.CONFLATED)
    private val worker = Dispatchers.Default.limitedParallelism(1)
    private val transcripts = HashMap<String, TranscriptState>()
    private val mountedViews = HashMap<ULong, MutableStateFlow<MountedViewState>>()
    private val loadingIcons = HashSet<String>()

    /** Vector scenes delivered by the Mac for mounted plugin views, keyed by `UiScene.key`. */
    private val _scenes = MutableStateFlow<Map<String, SceneData>>(emptyMap())
    val scenes: StateFlow<Map<String, SceneData>> = _scenes.asStateFlow()

    /** Built-in Mac icons fetched on demand as vector scenes, keyed by icon name. */
    private val _icons = MutableStateFlow<Map<String, SceneData>>(emptyMap())
    val icons: StateFlow<Map<String, SceneData>> = _icons.asStateFlow()

    // Debug builds also take test hosts outside the tailnet's rules (see `HalClient::new`).
    private val client = HalClient(this, deviceName, false, BuildConfig.DEBUG)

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

    private var panelsProject: String? = null
    private val _panels = MutableStateFlow<List<PanelInfo>>(emptyList())
    private val panelsFlow: StateFlow<List<PanelInfo>> = _panels.asStateFlow()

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
    internal fun start() = connectSaved()

    private fun apply(changes: Changes) {
        changes.connection?.let { nextConn ->
            val wasConnected = _connection.value is ConnectionState.Connected
            _connection.value = nextConn
            if (!wasConnected && nextConn is ConnectionState.Connected) {
                loadingIcons.clear()
                // Older Macs send no Catalog event: treat Connected as catalog known (empty)
                // until a Catalog event arrives with panels.
                _catalogLoaded.value = true
            }
        }
        changes.projects?.let { _projects.value = it }
        changes.catalog?.let {
            refreshPanels()
            _catalogLoaded.value = true
        }
        if (changes.threads.isNotEmpty() || changes.removedThreads.isNotEmpty()) {
            val next = _threads.value.toMutableMap()
            changes.removedThreads.forEach { next.remove(it) }
            changes.threads.forEach { next[it.id] = it }
            _threads.value = next
        }
        if (changes.scenes.isNotEmpty()) {
            val next = LinkedHashMap(_scenes.value)
            for (scene in changes.scenes) {
                next.remove(scene.key)
                next[scene.key] = scene.toSceneData()
            }
            while (next.size > MAX_CACHED_SCENES) {
                val oldest = next.keys.firstOrNull() ?: break
                next.remove(oldest)
            }
            _scenes.value = next
        }
        for (update in changes.views) {
            when (update) {
                is ViewUpdate.Tree -> {
                    mountedViews[update.tree.view]?.value = MountedViewState.Ready(update.tree)
                }
                is ViewUpdate.Gone -> {
                    mountedViews[update.view]?.value = MountedViewState.Gone(update.reason, update.waiting)
                }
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
    }

    // -----------------------------------------------------------------------
    // What the Hub fans out to every Mac

    internal fun setTheme(tokens: Map<String, UInt>, dark: Boolean) = quietly { client.setTheme(tokens, dark) }

    internal fun networkChanged(onLan: Boolean, onTailnet: Boolean) = quietly { client.networkChanged(onLan, onTailnet) }

    /** The app came on screen. */
    internal fun resume() = quietly { client.resume() }

    internal fun pause() = quietly { client.pause() }

    /** Bonjour (the Hub's, shared by every Mac) found this Mac at `addr`. */
    internal fun lanFound(addr: String) = quietly { client.lanFound(addr) }

    internal fun lanLost() = quietly { client.lanLost() }

    // -----------------------------------------------------------------------
    // Pairing and the connection

    private fun connectSaved() {
        val pairing = saved ?: return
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
        loadingIcons.clear()
        _scenes.value = emptyMap()
        _icons.value = emptyMap()
        panelsProject = null
        _panels.value = emptyList()
        _appPanels.value = emptyList()
        _catalogLoaded.value = false
        client.forget()
        disposed = true
        main.removeCallbacksAndMessages(timerToken)
        scope.cancel()
        sockets.values.forEach(Connection::close)
        sockets.clear()
        returnedDrafts.clear()
        _pending.value = emptyList()
        client.close()
    }

    // -----------------------------------------------------------------------
    // Plugin views

    /**
     * Opted-in phone panels for [project], filtered by the core's `HalClient.panelsFor`
     * and refreshed whenever the Mac sends a new catalog. Main thread only.
     */
    fun panelsFor(project: String): StateFlow<List<PanelInfo>> {
        val target = project.takeIf { it.isNotEmpty() }
        if (panelsProject != target) {
            panelsProject = target
            refreshPanels()
        }
        return panelsFlow
    }

    private fun refreshPanels() {
        val target = panelsProject
        _panels.value = if (target == null) emptyList() else orNull { client.panelsFor(target) }.orEmpty()
        _appPanels.value = orNull { client.appPanels() }.orEmpty()
    }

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
        val flow = MutableStateFlow<MountedViewState>(MountedViewState.Loading)
        mountedViews[handle] = flow
        return handle to flow.asStateFlow()
    }

    fun resizeView(view: ULong, widthDp: Float, heightDp: Float = 0f) =
        quietly { client.resizeView(view, widthDp, heightDp) }

    fun unmountView(view: ULong) {
        mountedViews.remove(view)
        quietly { client.unmountView(view) }
    }

    fun viewAction(view: ULong, action: String) =
        quietly { client.viewAction(view, action) }

    /** Fetch a built-in Mac icon scene once and publish it in [icons]. Main thread only. */
    fun requestIcon(name: String) {
        if (_icons.value.containsKey(name) || !loadingIcons.add(name)) return
        scope.launch {
            val scene = orNull { client.icon(name) }?.toSceneData()
            loadingIcons.remove(name)
            if (scene != null) {
                _icons.value = _icons.value + (name to scene)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Threads

    /** Follow a thread's transcript until [closeThread]. Main thread only. */
    fun openThread(thread: String): TranscriptState {
        val state = transcripts.getOrPut(thread) { TranscriptState(thread) }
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

    /** The models a new thread in `cwd` can use; its project's default is marked. */
    suspend fun models(cwd: String?): List<ModelInfo> = live { client.models(cwd) }

    // -----------------------------------------------------------------------
    // Messages and new threads: they belong to the Machine, not the screen
    // that made them, because the core holds them while disconnected (and
    // sends them once the Mac is back) whether or not that screen is still open.

    /** Sent but not yet answered: waiting for the connection, or on the way. */
    private val _pending = MutableStateFlow<List<PendingSend>>(emptyList())
    val pending: StateFlow<List<PendingSend>> = _pending.asStateFlow()

    /** Texts put back after a send failed, by [draftKey], for their screen to take. */
    private val returnedDrafts = HashMap<String, ReturnedDraft>()
    private val _draftReturned = MutableSharedFlow<String>(extraBufferCapacity = 16)
    val draftReturned: SharedFlow<String> = _draftReturned.asSharedFlow()

    /** Things to tell the user that belong to no screen in particular. */
    private val _notices = MutableSharedFlow<String>(extraBufferCapacity = 16)
    val notices: SharedFlow<String> = _notices.asSharedFlow()

    /** Send a message (it waits for the connection if there's none). */
    fun send(thread: String, text: String, images: List<String>, queue: Boolean) {
        val pending = PendingSend(newOp(), thread = thread, project = null, text = text)
        hold(pending, draftKey(thread)) { live { client.send(thread, text, images, queue, pending.op) } }
    }

    /** Start a thread (it waits for the connection if there's none); completes with its id. */
    fun newThread(options: NewThreadOptions): Deferred<String> {
        val op = newOp()
        val pending = PendingSend(op, thread = null, project = options.cwd, text = options.prompt)
        return hold(pending, newThreadDraftKey(options.cwd)) { live { client.newThread(options.copy(op = op)) } }
    }

    private fun <T> hold(pending: PendingSend, draft: String, call: suspend () -> T): Deferred<T> {
        _pending.value += pending
        return scope.async {
            try {
                call()
            } catch (e: ClientException) {
                // Not sent: the text goes back where it was written.
                // It went out once and may have run: the screen says so.
                val warning = (e as? ClientException.Unconfirmed)?.message
                returnedDrafts[draft] = ReturnedDraft(pending.text, warning)
                _draftReturned.tryEmit(draft)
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
            _notices.tryEmit(e.message.orEmpty())
        }
    }

    /** The text of a failed or cancelled send for this draft, once. */
    fun takeDraft(key: String): ReturnedDraft? = returnedDrafts.remove(key)

    suspend fun stop(thread: String) = live { client.stop(thread) }

    /** Cancel a queued message in a thread's outbox on the Mac. */
    suspend fun unqueue(thread: String, id: Long) = live { client.unqueue(thread, id) }

    /** Switch a thread's model (a [ModelInfo.value] for its folder), and its effort with it. */
    suspend fun setModel(thread: String, model: String, effort: String?) =
        live { client.setModel(thread, model, effort) }

    suspend fun setEffort(thread: String, effort: String) = live { client.setEffort(thread, effort) }

    suspend fun answerPermission(thread: String, item: Long, allow: Boolean, remember: Boolean) =
        live { client.answerPermission(thread, item, allow, remember) }

    suspend fun answerQuestion(thread: String, item: Long, answers: List<AnswerInfo>) =
        live { client.answerQuestion(thread, item, answers) }

    suspend fun image(ref: String): ImageData = live { client.image(ref) }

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
        val connection = Connection(conn, host, port.toInt())
        sockets[conn] = connection
        connection.start()
    }

    override fun sendBytes(conn: ULong, bytes: ByteArray) {
        sockets[conn]?.write(bytes)
    }

    override fun closeSocket(conn: ULong) {
        // Abandoned: no need for a closing handshake.
        sockets.remove(conn)?.close()
    }

    override fun setTimer(timer: ULong, delayMs: ULong) {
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

    /**
     * One TCP connection for the core: it connects and reads on a thread of
     * its own and writes, in order, on another. Reads go to the core a chunk
     * at a time (it reads every message out of one before the next comes),
     * and a read that waits [socketIdleMs] tells the core it's idle, so it
     * can ping the Mac and notice a dead connection.
     *
     * Each finished write is reported to the core ([HalClient.onWritten]),
     * which hands over more only as earlier writes finish: about a MiB at
     * most waits here. A peer that stops reading (so a write makes no
     * progress for [WRITE_TIMEOUT_MS]) is hung up on. Whatever goes wrong
     * first is what the core is told.
     */
    private inner class Connection(private val conn: ULong, private val host: String, private val port: Int) {
        private val socket = Socket()
        private val writer: ExecutorService = Executors.newSingleThreadExecutor { task ->
            Thread(task, "hal-write-$conn").apply { isDaemon = true }
        }

        /** Bytes handed to [write] and not yet written. */
        private val pending = AtomicLong()

        /** When the write under way started ([SystemClock.elapsedRealtime]); 0 when none is. */
        private val writingSince = AtomicLong()

        /** Closed by the core: nothing more is reported. */
        @Volatile
        private var closed = false

        /** The first thing that went wrong, to report rather than what it caused. */
        private val failure = AtomicReference<String?>()

        fun start() {
            Thread(::run, "hal-read-$conn").apply { isDaemon = true }.start()
        }

        private fun run() {
            val error = try {
                socket.tcpNoDelay = true
                socket.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
                socket.soTimeout = socketIdleMs().toInt()
                client.onConnected(conn)
                val input = socket.getInputStream()
                val buffer = ByteArray(socketReadChunk().toInt())
                while (true) {
                    val read = try {
                        input.read(buffer)
                    } catch (_: SocketTimeoutException) {
                        checkWrites()
                        client.onIdle(conn)
                        continue
                    }
                    if (read < 0) break
                    checkWrites()
                    client.onData(conn, buffer.copyOf(read))
                }
                null
            } catch (e: Exception) {
                // An I/O failure, and anything else (a refused address, the
                // core failing, or closed after an unpair): never out of
                // this thread, always reported.
                describe(e)
            }
            shutDown()
            sockets.remove(conn, this)
            if (!closed) {
                runCatching { client.onClosed(conn, failure.get() ?: error) }
            }
        }

        /** Hang up on a peer whose writes have stalled. */
        private fun checkWrites() {
            val since = writingSince.get()
            if (since != 0L && SystemClock.elapsedRealtime() - since > WRITE_TIMEOUT_MS) {
                fail(app.getString(R.string.error_not_reading))
            }
        }

        fun write(bytes: ByteArray) {
            if (pending.addAndGet(bytes.size.toLong()) > MAX_PENDING_WRITES) {
                fail(app.getString(R.string.error_not_reading))
                return
            }
            try {
                writer.execute {
                    try {
                        writingSince.set(SystemClock.elapsedRealtime())
                        socket.getOutputStream().apply {
                            write(bytes)
                            flush()
                        }
                        writingSince.set(0)
                        pending.addAndGet(-bytes.size.toLong())
                        client.onWritten(conn, bytes.size.toULong())
                    } catch (e: Exception) {
                        // The read thread wakes on the close and reports this.
                        writingSince.set(0)
                        fail(describe(e))
                    }
                }
            } catch (_: RejectedExecutionException) {
                // Closed already.
            }
        }

        /** Give up on the connection for `why` (unless something else came first). */
        private fun fail(why: String) {
            failure.compareAndSet(null, why)
            shutDown()
        }

        fun close() {
            closed = true
            shutDown()
        }

        private fun shutDown() {
            writer.shutdownNow()
            runCatching { socket.close() }
        }
    }

    private fun describe(t: Throwable): String = when (t) {
        is UnknownHostException -> app.getString(R.string.error_unknown_host)
        is ConnectException -> app.getString(R.string.error_not_answering)
        is SocketTimeoutException -> app.getString(R.string.error_timed_out)
        else -> t.message ?: t.javaClass.simpleName
    }

    private companion object {
        val nextInstance = java.util.concurrent.atomic.AtomicLong()
        const val FRAME_MS = 16L
        const val CONNECT_TIMEOUT_MS = 10_000
        /**
         * Bytes handed over and not yet written: the core keeps it under a
         * MiB and a message (it waits for [HalClient.onWritten]), so past
         * this something is wrong, and the connection is given up on.
         */
        const val MAX_PENDING_WRITES = 4L * 1024 * 1024
        /** How long one write may make no progress before the Mac counts as not reading. */
        const val WRITE_TIMEOUT_MS = 30_000L
        const val MAX_PHOTO_SIDE = 2048
        const val MAX_CACHED_SCENES = 128
    }
}
