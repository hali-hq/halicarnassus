import Foundation
import Network

/// TCP socket transport for a `HalClient`: the iOS side of the core's
/// `Platform.openSocket`, `sendBytes` and `closeSocket` (Android's
/// `SocketTransport.kt`).
///
/// Each connection runs on a serial queue of its own. Reads go to the core a
/// chunk at a time, and a read that finds nothing for the idle time tells the
/// core so it can ping the Mac and notice a dead connection. Writes go out in
/// order and are reported with `HalClient.onWritten`, which paces what the
/// core hands over; a peer that stops reading for `writeTimeout` is hung up on.
final class SocketTransport: @unchecked Sendable {
    private let client: HalClient
    private let label: String
    private let idle: DispatchTimeInterval
    /// The most to read at once (the core's `socketReadChunk`).
    private let readChunk = Int(socketReadChunk())
    private let lock = NSLock()
    /// Closes asked for and not yet carried out on their connection's queue.
    private let closing = DispatchGroup()
    private var connections: [UInt64: Connection] = [:]
    private var closed = false

    init(client: HalClient, label: String = "hal", idleMs: UInt32 = socketIdleMs()) {
        self.client = client
        self.label = label
        idle = .milliseconds(Int(idleMs))
    }

    func open(conn: UInt64, host: String, port: UInt16) {
        let connection: Connection? = lock.withLock {
            if closed { return nil }
            let connection = Connection(
                transport: self, conn: conn, host: host, port: port)
            connections[conn] = connection
            return connection
        }
        connection?.start()
    }

    func send(conn: UInt64, bytes: Data) {
        lock.withLock { connections[conn] }?.write(bytes)
    }

    func close(conn: UInt64) {
        lock.withLock { connections.removeValue(forKey: conn) }?.close()
    }

    /// Close every connection, and open no more.
    func closeAll() {
        let all: [Connection] = lock.withLock {
            closed = true
            defer { connections.removeAll() }
            return Array(connections.values)
        }
        all.forEach { $0.close() }
    }

    /// Call `done` on the main queue once every close asked for so far has
    /// been carried out (the connections cancelled, their FIN on its way).
    func whenClosed(_ done: @escaping @Sendable () -> Void) {
        closing.notify(queue: .main, execute: done)
    }

    /// The connection ended by itself: stop tracking it, unless `conn` has
    /// already been reused for another.
    fileprivate func ended(_ connection: Connection) {
        lock.withLock {
            if connections[connection.conn] === connection {
                connections.removeValue(forKey: connection.conn)
            }
        }
    }

    /// One TCP connection. Everything but `write`'s hand-off happens on `queue`.
    fileprivate final class Connection: @unchecked Sendable {
        let conn: UInt64
        // Strong: the transport drops the connection when it ends (`ended`, `close`).
        private let transport: SocketTransport
        private let queue: DispatchQueue
        private let connection: NWConnection
        private var client: HalClient { transport.client }

        /// Bytes handed to `write` and not yet written.
        private var pending = 0
        /// Writes handed to the network and not yet done.
        private var inFlight = 0
        /// When the oldest write in flight started; nil when none is.
        private var writingSince: DispatchTime?
        private var idleTimer: DispatchSourceTimer?
        /// Up: reads and writes may go to the core.
        private var connected = false
        /// Closed by the core: nothing more is reported.
        private var closedByCore = false
        /// `onClosed` went to the core (or must never).
        private var finished = false
        /// The first thing that went wrong, to report rather than what it caused.
        private var failure: String?

        init(transport: SocketTransport, conn: UInt64, host: String, port: UInt16) {
            self.transport = transport
            self.conn = conn
            queue = DispatchQueue(label: "\(transport.label)-\(conn)")
            let tcp = NWProtocolTCP.Options()
            tcp.noDelay = true
            tcp.connectionTimeout = connectTimeoutSeconds
            let parameters = NWParameters(tls: nil, tcp: tcp)
            // Never through a proxy: the core speaks to the Mac itself.
            parameters.preferNoProxies = true
            connection = NWConnection(
                host: NWEndpoint.Host(host),
                port: NWEndpoint.Port(rawValue: port) ?? .any,
                using: parameters)
        }

        func start() {
            connection.stateUpdateHandler = { [weak self] state in self?.changed(state) }
            connection.start(queue: queue)
        }

        private func changed(_ state: NWConnection.State) {
            switch state {
            case .ready:
                guard !connected, !finished else { return }
                connected = true
                client.onConnected(conn: conn)
                startIdle()
                read()
            case .waiting(let error):
                // NWConnection would wait for the network to change and try
                // again; the core decides about retries, so this is a failure.
                finish(describe(error, path: connection.currentPath))
            case .failed(let error):
                finish(describe(error, path: connection.currentPath))
            case .cancelled:
                finish(nil)
            default:
                break
            }
        }

        private func read() {
            connection.receive(minimumIncompleteLength: 1, maximumLength: transport.readChunk) {
                [weak self] data, _, isComplete, error in
                guard let self, !self.finished else { return }
                if let data, !data.isEmpty {
                    self.checkWrites()
                    guard !self.finished else { return }
                    self.restartIdle()
                    self.client.onData(conn: self.conn, data: data)
                }
                if let error {
                    self.finish(describe(error, path: self.connection.currentPath))
                } else if isComplete {
                    // The Mac closed its side.
                    self.finish(nil)
                } else {
                    self.read()
                }
            }
        }

        /// Nothing read for the idle time: tell the core (again each time it
        /// passes). One timer for the connection, pushed back by every read.
        private func startIdle() {
            let timer = DispatchSource.makeTimerSource(queue: queue)
            timer.setEventHandler { [weak self] in
                guard let self, !self.finished else { return }
                self.checkWrites()
                guard !self.finished else { return }
                self.client.onIdle(conn: self.conn)
            }
            idleTimer = timer
            restartIdle()
            timer.resume()
        }

        private func restartIdle() {
            idleTimer?.schedule(deadline: .now() + transport.idle, repeating: transport.idle)
        }

        /// Hang up on a peer whose writes have stalled.
        private func checkWrites() {
            guard let since = writingSince else { return }
            if DispatchTime.now().uptimeNanoseconds - since.uptimeNanoseconds
                > writeTimeoutSeconds * 1_000_000_000
            {
                fail(Strings.notReading)
            }
        }

        /// Write after everything handed over before; any thread.
        func write(_ bytes: Data) {
            queue.async { [self] in
                guard !finished else { return }
                pending += bytes.count
                if pending > maxPendingWrites {
                    fail(Strings.notReading)
                    return
                }
                if inFlight == 0 { writingSince = .now() }
                inFlight += 1
                connection.send(
                    content: bytes,
                    completion: .contentProcessed { [weak self] error in
                        guard let self, !self.finished else { return }
                        self.inFlight -= 1
                        // The next one in line starts now.
                        self.writingSince = self.inFlight > 0 ? .now() : nil
                        if let error {
                            self.fail(describe(error, path: self.connection.currentPath))
                            return
                        }
                        self.pending -= bytes.count
                        self.client.onWritten(conn: self.conn, bytes: UInt64(bytes.count))
                    })
            }
        }

        /// Give up on the connection for `why` (unless something else came first).
        private func fail(_ why: String) {
            if failure == nil { failure = why }
            finish(nil)
        }

        /// The core closed it: hang up, and report nothing.
        func close() {
            transport.closing.enter()
            queue.async { [self] in
                closedByCore = true
                finish(nil)
                transport.closing.leave()
            }
        }

        /// Hang up, and tell the core why (once), unless it closed it.
        private func finish(_ error: String?) {
            guard !finished else { return }
            finished = true
            idleTimer?.cancel()
            idleTimer = nil
            connection.stateUpdateHandler = nil
            connection.cancel()
            transport.ended(self)
            if !closedByCore {
                client.onClosed(conn: conn, error: failure ?? error)
            }
        }
    }
}

private let connectTimeoutSeconds = 10

/// Bytes handed over and not yet written: the core keeps it under a MiB and
/// a message (it waits for `onWritten`), so past this something is wrong and
/// the connection is given up on.
private let maxPendingWrites = 4 * 1024 * 1024

/// How long one write may make no progress before the Mac counts as not reading.
private let writeTimeoutSeconds: UInt64 = 30

/// What went wrong, in the user's words. `path`: the connection's, which
/// says when iOS's Local Network privacy setting stopped it.
private func describe(_ error: NWError, path: NWPath?) -> String {
    if path?.unsatisfiedReason == .localNetworkDenied {
        return Strings.localNetworkDenied
    }
    switch error {
    case .dns(let code) where code == DNSServiceErrorType(kDNSServiceErr_PolicyDenied):
        // How the denial shows when the path doesn't say.
        return Strings.localNetworkDenied
    case .dns:
        return Strings.unknownHost
    case .posix(let code):
        switch code {
        case .ECONNREFUSED, .EHOSTUNREACH, .ENETUNREACH, .EHOSTDOWN:
            return Strings.notAnswering
        case .ETIMEDOUT:
            return Strings.timedOut
        default:
            return error.localizedDescription
        }
    default:
        return error.localizedDescription
    }
}
