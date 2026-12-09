package com.halicarnassus.android.data

import android.app.Application
import android.os.Handler
import android.os.SystemClock
import com.halicarnassus.android.BuildConfig
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.Credentials
import com.halicarnassus.core.HalClient
import com.halicarnassus.core.MacPaths
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.Platform
import com.halicarnassus.core.Secret
import com.halicarnassus.core.notificationsSocketIdleMs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Lightweight background connection (`Mode::Notifications`) to one paired Mac:
 * receives only thread notifications and withdraw events while the app's full
 * [Machine] connections are paused in the background.
 */
internal class NotificationClient(
    app: Application,
    private val main: Handler,
    deviceName: String,
    private var pairing: Pairing,
    private val onNotify: (hostId: String, hostName: String, info: NotificationInfo) -> Unit,
    private val onWithdraw: (hostId: String, threadId: String) -> Unit,
    private val onPathsChanged: (paths: MacPaths) -> Unit,
) : Platform {
    val hostId: String get() = pairing.paths.macId
    val hostName: String get() = pairing.hostName

    private val client = HalClient(this, deviceName, true, BuildConfig.DEBUG, secretRequests = true)
    private val transport = SocketTransport(
        app,
        client,
        threadPrefix = "hal-notify",
        idleMs = notificationsSocketIdleMs().toInt(),
    )
    private val timerToken = Any()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val wakes = Channel<Unit>(Channel.CONFLATED)
    private val worker = Dispatchers.Default.limitedParallelism(1)

    @Volatile
    private var disposed = false

    private val _connection = MutableStateFlow<ConnectionState>(ConnectionState.Connecting(0u))
    val connection: StateFlow<ConnectionState> = _connection.asStateFlow()

    init {
        scope.launch {
            while (!disposed) {
                wakes.receive()
                val changes = withContext(worker) { orNull { client.takeChanges() } } ?: break
                changes.connection?.let { _connection.value = it }
                for (thread in changes.withdrawnNotifications) {
                    onWithdraw(hostId, thread)
                }
                for (info in changes.notifications) {
                    onNotify(hostId, hostName, info)
                }
            }
        }
    }

    fun start(onLan: Boolean?, onTailnet: Boolean?) {
        if (onLan != null && onTailnet != null) {
            quietly { client.networkChanged(onLan, onTailnet) }
        }
        quietly {
            client.setServer(
                pairing.paths,
                Credentials.Device(pairing.deviceId, Secret(pairing.token)),
            )
        }
    }

    fun networkChanged(onLan: Boolean, onTailnet: Boolean) {
        quietly { client.networkChanged(onLan, onTailnet) }
    }

    fun updatePairing(next: Pairing) {
        if (next == pairing) return
        val reconnect = next.deviceId != pairing.deviceId ||
            next.token != pairing.token ||
            next.paths != pairing.paths
        pairing = next
        if (reconnect) {
            quietly {
                client.setServer(
                    next.paths,
                    Credentials.Device(next.deviceId, Secret(next.token)),
                )
            }
        }
    }

    fun dispose() {
        if (disposed) return
        disposed = true
        val _ = runCatching { client.forget() }
        main.removeCallbacksAndMessages(timerToken)
        scope.cancel()
        transport.closeAll()
        val _ = runCatching { client.close() }
    }

    override fun openSocket(conn: ULong, host: String, port: UShort) {
        if (!disposed) transport.open(conn, host, port.toInt())
    }

    override fun sendBytes(conn: ULong, bytes: ByteArray) {
        if (!disposed) transport.send(conn, bytes)
    }

    override fun closeSocket(conn: ULong) {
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
        // Background notification clients only connect with existing device credentials.
    }

    override fun pathsChanged(paths: MacPaths) {
        main.post {
            if (disposed || pairing.paths.macId != paths.macId) return@post
            pairing = pairing.copy(paths = paths)
            onPathsChanged(paths)
        }
    }

    override fun wake() {
        wakes.trySend(Unit)
    }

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
}
