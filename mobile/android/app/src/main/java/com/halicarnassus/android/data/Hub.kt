package com.halicarnassus.android.data

import android.app.Application
import android.content.Context
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.ConnectivityManager
import android.net.Network
import android.net.LinkProperties
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.OpenableColumns
import android.provider.Settings
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import coil3.SingletonImageLoader
import com.halicarnassus.android.BuildConfig
import com.halicarnassus.android.R
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.Changes
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.Credentials
import com.halicarnassus.core.HalClient
import com.halicarnassus.core.ImageData
import com.halicarnassus.core.ModelInfo
import android.net.nsd.NsdManager
import com.halicarnassus.core.mdnsIdKey
import com.halicarnassus.core.mdnsService
import com.halicarnassus.core.lanAddrOk
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.NewThreadOptions
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.Platform
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.Secret
import com.halicarnassus.core.ThreadInfo
import com.halicarnassus.core.socketIdleMs
import com.halicarnassus.core.socketReadChunk
import java.io.ByteArrayOutputStream
import java.io.IOException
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
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * The app's one connection to the Mac: the Rust core plus what it needs from
 * Android (TCP sockets, a timer, the network and the app's lifecycle).
 * Screens read its flows and call its actions.
 *
 * The core calls [wake] when something changed; one coroutine takes the
 * changes off the main thread (parsing markdown there) and applies them on
 * it, at most once a frame, however fast a reply streams.
 */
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

/** The paired Mac, as the screens see it: no token. */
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

/** Reading the stored pairing when the app starts. */
sealed interface Startup {
    data object Loading : Startup

    data object Ready : Startup

    /** The Keystore didn't answer; the pairing is kept. */
    data class KeyProblem(val message: String) : Startup
}

class Hub(private val app: Application) : Platform {
    private val store = CredentialStore(app)
    private val sockets = ConcurrentHashMap<ULong, Connection>()
    private val main = Handler(Looper.getMainLooper())
    private val timerToken = Any()
    private val connectivity = app.getSystemService(ConnectivityManager::class.java)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val wakes = Channel<Unit>(Channel.CONFLATED)
    private val worker = Dispatchers.Default.limitedParallelism(1)
    private val transcripts = HashMap<String, TranscriptState>()
    /** Saves and clears of the pairing, one at a time and in order. */
    private val storeIo = Dispatchers.IO.limitedParallelism(1)

    // Debug builds also take test hosts outside the tailnet's rules (see `HalClient::new`).
    private val client = HalClient(this, deviceName(app), false, BuildConfig.DEBUG)

    private val _connection = MutableStateFlow<ConnectionState>(ConnectionState.NotPaired)
    val connection: StateFlow<ConnectionState> = _connection.asStateFlow()

    private val _projects = MutableStateFlow<List<ProjectInfo>>(emptyList())
    val projects: StateFlow<List<ProjectInfo>> = _projects.asStateFlow()

    private val _threads = MutableStateFlow<Map<String, ThreadInfo>>(emptyMap())
    val threads: StateFlow<Map<String, ThreadInfo>> = _threads.asStateFlow()

    /** The pairing, token and all: never leaves the Hub. */
    private var saved: Pairing? = null

    /** The Mac this device is paired with, if any (no token). */
    private val _pairing = MutableStateFlow<PairedMac?>(null)
    val pairing: StateFlow<PairedMac?> = _pairing.asStateFlow()

    /** Reading the stored pairing at start. */
    private val _startup = MutableStateFlow<Startup>(Startup.Loading)
    val startup: StateFlow<Startup> = _startup.asStateFlow()

    /** Something the user should know that isn't the connection (a pairing that couldn't be saved). */
    private val _problem = MutableStateFlow<String?>(null)
    val problem: StateFlow<String?> = _problem.asStateFlow()

    /** A pairing link being tried. */
    private val _pairingWith = MutableStateFlow<PairingInfo?>(null)
    val pairingWith: StateFlow<PairingInfo?> = _pairingWith.asStateFlow()

    /** Whether the phone's network has a Tailscale address. */
    private val _tailscaleOn = MutableStateFlow(false)
    val tailscaleOn: StateFlow<Boolean> = _tailscaleOn.asStateFlow()

    private val pause = Runnable { client.pause() }

    /** Bonjour, for the paired (or pairing) Mac on the local network. */
    private val discovery = LanDiscovery(
        app.getSystemService(NsdManager::class.java),
        ::lanAddrOk,
        main,
        mdnsService(),
        mdnsIdKey(),
        found = { client.lanFound(it) },
        lost = { client.lanLost() },
    )
    private var visible = false

    /** Browse for the Mac being talked to, if the app is on screen. */
    private fun discover() {
        val macId = _pairingWith.value?.paths?.macId ?: saved?.paths?.macId
        if (visible && macId != null) discovery.start(macId) else discovery.stop()
    }

    init {
        scope.launch {
            while (true) {
                wakes.receive()
                val changes = withContext(worker) { client.takeChanges() }
                apply(changes)
                delay(FRAME_MS)
            }
        }
        loadPairing()
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                main.removeCallbacks(pause)
                visible = true
                discover()
                client.resume()
            }

            override fun onStop(owner: LifecycleOwner) {
                // Not at once: picking a photo or a quick switch shouldn't drop the connection.
                main.postDelayed(pause, PAUSE_AFTER_MS)
                // Browsing costs battery: only while the app is on screen.
                visible = false
                discovery.stop()
            }
        })
        // The core picks the path (local network or Tailscale) from these.
        NetworkWatch(connectivity, main) { onLan, onTailnet ->
            _tailscaleOn.value = onTailnet
            client.networkChanged(onLan, onTailnet)
        }.start()
    }

    private fun apply(changes: Changes) {
        changes.connection?.let { _connection.value = it }
        changes.projects?.let { _projects.value = it }
        if (changes.threads.isNotEmpty() || changes.removedThreads.isNotEmpty()) {
            val next = _threads.value.toMutableMap()
            changes.removedThreads.forEach { next.remove(it) }
            changes.threads.forEach { next[it.id] = it }
            _threads.value = next
        }
        for (patch in changes.transcripts) {
            transcripts[patch.thread]?.apply(patch)
        }
    }

    // -----------------------------------------------------------------------
    // Pairing and the connection

    /** Read the stored pairing (off the main thread) and connect with it. */
    fun loadPairing() {
        _startup.value = Startup.Loading
        scope.launch {
            when (val stored = withContext(storeIo) { store.load() }) {
                Stored.Nothing -> _startup.value = Startup.Ready
                is Stored.Found -> {
                    use(stored.pairing)
                    _startup.value = Startup.Ready
                }
                is Stored.Unreadable -> _startup.value =
                    Startup.KeyProblem(stored.error.localizedMessage ?: stored.error.javaClass.simpleName)
            }
        }
    }

    /** Give up on a stored pairing that can't be read: pair again. */
    fun forgetStored() {
        scope.launch {
            withContext(storeIo) { store.clear() }
            _startup.value = Startup.Ready
        }
    }

    private fun use(pairing: Pairing) {
        saved = pairing
        _pairing.value = PairedMac(
            macId = pairing.paths.macId,
            deviceId = pairing.deviceId,
            hostName = pairing.hostName,
            hasTailnet = pairing.paths.tailnet != null,
            lan = pairing.paths.lan,
            tailnet = pairing.paths.tailnet,
        )
        discover()
        connectSaved()
    }

    private fun connectSaved() {
        val pairing = saved ?: return
        client.setServer(pairing.paths, Credentials.Device(pairing.deviceId, Secret(pairing.token)))
    }

    /** Pair with the Mac a pairing link names. */
    fun pair(link: PairingInfo) {
        _pairingWith.value = link
        client.setServer(link.paths, Credentials.PairingCode(link.code))
        discover()
    }

    /** The user compared the pairing codes on both screens. */
    fun confirmPairing(matches: Boolean) = client.confirmPairing(matches)

    /** Give up on a pairing in progress, back to the Mac paired before (if any). */
    fun cancelPairing() {
        _pairingWith.value = null
        if (saved != null) connectSaved() else client.forget()
        discover()
    }

    /** Forget the Mac: this device must pair again. Nothing it sent stays. */
    fun unpair() {
        // Close what the screens follow first: their ViewModels are cleared
        // after this, and would find nothing to close.
        transcripts.keys.forEach(client::closeThread)
        transcripts.clear()
        // After any save in flight, so a quick unpair can't be saved over.
        scope.launch(storeIo) { store.clear() }
        saved = null
        discovery.stop()
        _pairing.value = null
        _pairingWith.value = null
        _problem.value = null
        client.forget()
        returnedDrafts.clear()
        val images = SingletonImageLoader.get(app)
        images.memoryCache?.clear()
        scope.launch(Dispatchers.IO) { images.diskCache?.clear() }
    }

    /** Try to connect again now (after a refusal too). */
    fun retry() {
        if (_connection.value is ConnectionState.Refused && saved != null) {
            connectSaved()
        } else {
            client.retryNow()
        }
    }

    // -----------------------------------------------------------------------
    // Threads

    /** Follow a thread's transcript until [closeThread]. Main thread only. */
    fun openThread(thread: String): TranscriptState {
        val state = transcripts.getOrPut(thread) { TranscriptState(thread) }
        if (state.viewers++ == 0) client.openThread(thread)
        return state
    }

    fun closeThread(thread: String) {
        val state = transcripts[thread] ?: return
        if (--state.viewers == 0) {
            transcripts.remove(thread)
            client.closeThread(thread)
        }
    }

    fun loadEarlier(thread: String) = client.loadEarlier(thread)

    /** The models a new thread in `cwd` can use; its project's default is marked. */
    suspend fun models(cwd: String?): List<ModelInfo> = client.models(cwd)

    // -----------------------------------------------------------------------
    // Messages and new threads: they belong to the Hub, not the screen that
    // made them, because the core holds them while disconnected (and sends
    // them once the Mac is back) whether or not that screen is still open.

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
        hold(pending, draftKey(thread)) { client.send(thread, text, images, queue, pending.op) }
    }

    /** Start a thread (it waits for the connection if there's none); completes with its id. */
    fun newThread(options: NewThreadOptions): Deferred<String> {
        val op = newOp()
        val pending = PendingSend(op, thread = null, project = options.cwd, text = options.prompt)
        return hold(pending, newThreadDraftKey(options.cwd)) { client.newThread(options.copy(op = op)) }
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
            client.cancelHeld(pending.op)
        } catch (e: ClientException) {
            _notices.tryEmit(e.message.orEmpty())
        }
    }

    /** The text of a failed or cancelled send for this draft, once. */
    fun takeDraft(key: String): ReturnedDraft? = returnedDrafts.remove(key)

    suspend fun stop(thread: String) = client.stop(thread)

    /** Switch a thread's model (a [ModelInfo.value] for its folder), and its effort with it. */
    suspend fun setModel(thread: String, model: String, effort: String?) =
        client.setModel(thread, model, effort)

    suspend fun setEffort(thread: String, effort: String) = client.setEffort(thread, effort)

    suspend fun answerPermission(thread: String, item: Long, allow: Boolean, remember: Boolean) =
        client.answerPermission(thread, item, allow, remember)

    suspend fun answerQuestion(thread: String, item: Long, answers: List<AnswerInfo>) =
        client.answerQuestion(thread, item, answers)

    suspend fun image(ref: String): ImageData = client.image(ref)

    /** Shrink a picked photo to a sensible size and hand it to the Mac; returns its ref. */
    suspend fun uploadPhoto(uri: Uri): String {
        val bytes = withContext(Dispatchers.IO) { jpeg(uri) }
        val name = withContext(Dispatchers.IO) { displayName(uri) }
            ?.substringBeforeLast('.')?.let { "$it.jpg" } ?: "photo.jpg"
        return client.upload(name, "image/jpeg", bytes)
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
        main.postAtTime({ client.onTimer(timer) }, timerToken, SystemClock.uptimeMillis() + delayMs.toLong())
    }

    override fun paired(paths: MacPaths, deviceId: String, token: Secret, hostName: String) {
        val pairing = Pairing(paths, deviceId, token.reveal(), hostName)
        // The code is spent: if saving fails, keep the pairing for this run
        // rather than lose it (and never let it throw into the core).
        scope.launch(storeIo) {
            try {
                store.save(pairing)
            } catch (e: Exception) {
                val why = e.localizedMessage ?: e.javaClass.simpleName
                _problem.value = app.getString(R.string.error_pairing_not_saved, why)
            }
        }
        main.post {
            saved = pairing
            _pairing.value = PairedMac(
                macId = paths.macId,
                deviceId = deviceId,
                hostName = hostName,
                hasTailnet = paths.tailnet != null,
                lan = paths.lan,
                tailnet = paths.tailnet,
            )
            _pairingWith.value = null
            discover()
        }
    }

    override fun pathsChanged(paths: MacPaths) {
        main.post {
            val now = saved ?: return@post
            if (now.paths.macId != paths.macId) return@post
            saved = now.copy(paths = paths)
            _pairing.value = _pairing.value?.copy(
                hasTailnet = paths.tailnet != null,
                lan = paths.lan,
                tailnet = paths.tailnet,
            )
            scope.launch(storeIo) { runCatching { store.savePaths(paths) } }
        }
    }

    override fun wake() {
        wakes.trySend(Unit)
    }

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
                // core failing): never out of this thread, always reported.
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
        const val PAUSE_AFTER_MS = 60_000L
        const val MAX_PHOTO_SIDE = 2048

        fun deviceName(context: Context): String =
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
                ?.takeIf { it.isNotBlank() }
                ?: "${Build.MANUFACTURER} ${Build.MODEL}"
    }
}
