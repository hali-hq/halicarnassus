package com.halicarnassus.android.data

import android.app.Application
import android.os.Looper
import android.os.SystemClock
import com.halicarnassus.android.R
import com.halicarnassus.core.HalClient
import com.halicarnassus.core.socketIdleMs
import com.halicarnassus.core.socketReadChunk
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executor
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Serializes tasks in FIFO order onto a shared [Executor] without allocating a
 * dedicated OS thread per connection.
 */
internal class SerialExecutor(private val executor: Executor) {
    private val lock = Any()
    private val tasks = ArrayDeque<Runnable>()
    private var active = false
    private var closed = false

    fun execute(task: Runnable): Boolean {
        val startDrain = synchronized(lock) {
            if (closed) return false
            tasks.addLast(task)
            if (active) {
                false
            } else {
                active = true
                true
            }
        }
        if (startDrain) drain()
        return true
    }

    fun shutdown() {
        synchronized(lock) {
            closed = true
            tasks.clear()
        }
    }

    private fun drain() {
        try {
            executor.execute {
                while (true) {
                    val next = synchronized(lock) {
                        if (closed || tasks.isEmpty()) {
                            active = false
                            return@execute
                        }
                        tasks.removeFirst()
                    }
                    next.run()
                }
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                active = false
            }
        }
    }
}

/** Close [socket] on [ioExecutor] if called on the main thread, else close inline. */
internal fun closeSocketOffMain(
    socket: Socket,
    ioExecutor: Executor,
    isMainThread: () -> Boolean = { Looper.myLooper() == Looper.getMainLooper() },
) {
    if (isMainThread()) {
        ioExecutor.execute { val _ = runCatching { socket.close() } }
    } else {
        val _ = runCatching { socket.close() }
    }
}

/**
 * TCP socket transport for a [HalClient] (shared by full [Machine] connections
 * and lightweight background [NotificationClient] connections).
 *
 * Each connection reads on a thread of its own and writes, in order, on
 * another. Reads go to the core a chunk at a time, and an idle read tells the
 * core so it can ping the Mac and notice a dead connection. Writes are paced
 * by [HalClient.onWritten]; a peer that stops reading for [WRITE_TIMEOUT_MS]
 * is hung up on.
 */
internal class SocketTransport(
    private val app: Application,
    private val client: HalClient,
    private val threadPrefix: String = "hal",
    private val idleMs: Int = socketIdleMs().toInt(),
) {
    private val sockets = ConcurrentHashMap<ULong, Connection>()
    private val lock = Any()
    private var closed = false

    fun open(conn: ULong, host: String, port: Int) {
        val connection = synchronized(lock) {
            if (closed) return
            Connection(conn, host, port).also { sockets[conn] = it }
        }
        connection.start()
    }

    fun send(conn: ULong, bytes: ByteArray) {
        sockets[conn]?.write(bytes)
    }

    fun close(conn: ULong) {
        sockets.remove(conn)?.close()
    }

    fun closeAll() {
        val toClose = synchronized(lock) {
            closed = true
            sockets.values.toList().also { sockets.clear() }
        }
        toClose.forEach(Connection::close)
    }

    private inner class Connection(
        private val conn: ULong,
        private val host: String,
        private val port: Int,
    ) {
        private val socket = Socket()
        private val writer = SerialExecutor(sharedIo)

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
            Thread(::run, "$threadPrefix-read-$conn").apply { isDaemon = true }.start()
        }

        private fun run() {
            val error = try {
                socket.tcpNoDelay = true
                socket.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
                socket.soTimeout = idleMs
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
                val _ = runCatching { client.onClosed(conn, failure.get() ?: error) }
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
            writer.shutdown()
            closeSocketOffMain(socket, sharedIo)
        }
    }

    private fun describe(t: Throwable): String = when (t) {
        is UnknownHostException -> app.getString(R.string.error_unknown_host)
        is ConnectException -> app.getString(R.string.error_not_answering)
        is SocketTimeoutException -> app.getString(R.string.error_timed_out)
        else -> t.message ?: t.javaClass.simpleName
    }

    private companion object {
        const val CONNECT_TIMEOUT_MS = 10_000

        /**
         * Shared bounded I/O pool for serialized socket writes and off-main socket closes.
         * Scales down to 0 threads after 30 s idle so background reconnects never leak threads.
         */
        private val ioThreadSeq = AtomicInteger()
        val sharedIo: Executor = ThreadPoolExecutor(
            4,
            4,
            30L,
            TimeUnit.SECONDS,
            LinkedBlockingQueue(),
        ) { task ->
            Thread(task, "hal-io-${ioThreadSeq.incrementAndGet()}").apply { isDaemon = true }
        }.apply {
            allowCoreThreadTimeOut(true)
        }

        /**
         * Bytes handed over and not yet written: the core keeps it under a
         * MiB and a message (it waits for [HalClient.onWritten]), so past
         * this something is wrong, and the connection is given up on.
         */
        const val MAX_PENDING_WRITES = 4L * 1024 * 1024

        /** How long one write may make no progress before the Mac counts as not reading. */
        const val WRITE_TIMEOUT_MS = 30_000L
    }
}
