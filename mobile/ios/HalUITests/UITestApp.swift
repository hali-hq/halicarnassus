import Network
import XCTest

extension XCUIApplication {
    /// The app as every UI test launches it: in its UI-test mode (debug
    /// builds: the pulsing dots hold still, and test-only accessibility
    /// values are set).
    static func underTest() -> XCUIApplication {
        let app = XCUIApplication()
        app.launchEnvironment["HAL_UI_TEST"] = "1"
        return app
    }
}

extension XCTestCase {
    /// Tell the fake host (`--hold-thread`) to finish `thread`'s held reply.
    func releaseHeldReply(_ thread: String, link: String) throws {
        let lan = try XCTUnwrap(
            link.split(separator: " ").first { $0.hasPrefix("lan=") }.map { String($0.dropFirst(4)) },
            "no lan= in pairing link")
        let parts = lan.split(separator: ":")
        guard parts.count == 2, let port = NWEndpoint.Port(String(parts[1])) else {
            XCTFail("bad lan address \(lan)")
            return
        }
        let conn = NWConnection(host: NWEndpoint.Host(String(parts[0])), port: port, using: .tcp)
        let done = DispatchSemaphore(value: 0)
        var finished = false
        var buffer = Data()
        var failure: String?
        let queue = DispatchQueue(label: "hal.uitest.release")
        let finish: () -> Void = {
            guard !finished else { return }
            finished = true
            done.signal()
        }
        func readMore() {
            conn.receive(minimumIncompleteLength: 1, maximumLength: 1024) { data, _, isComplete, error in
                if let data { buffer.append(data) }
                if isComplete || buffer.count >= 4096 {
                    finish()
                } else if let error {
                    if buffer.isEmpty { failure = "receive failed: \(error)" }
                    finish()
                } else {
                    readMore()
                }
            }
        }
        conn.stateUpdateHandler = { state in
            switch state {
            case .ready:
                let req = Data(
                    "POST /release/\(thread) HTTP/1.1\r\nHost: \(lan)\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .utf8)
                conn.send(content: req, completion: .contentProcessed { error in
                    if let error {
                        failure = "send failed: \(error)"
                        finish()
                        return
                    }
                    readMore()
                })
            case .failed(let error):
                failure = "connect failed: \(error)"
                finish()
            default:
                break
            }
        }
        conn.start(queue: queue)
        defer { conn.cancel() }
        XCTAssertEqual(done.wait(timeout: .now() + 5), .success, "releasing \(thread) timed out")
        // Synchronize with `queue` before reading shared vars after `cancel()`.
        conn.cancel()
        queue.sync {}
        if let failure { XCTFail("releasing \(thread): \(failure)") }
        let reply = String(decoding: buffer, as: UTF8.self)
        let sections = reply.components(separatedBy: "\r\n\r\n")
        let statusLine = sections.first?.components(separatedBy: "\r\n").first ?? ""
        let releasedCount = sections.count >= 2 ? Int(sections[1].trimmingCharacters(in: .whitespacesAndNewlines)) : nil
        XCTAssertTrue(statusLine.hasPrefix("HTTP/1.1 200 "), "releasing \(thread) failed: \(reply)")
        XCTAssertTrue((releasedCount ?? 0) >= 1, "releasing \(thread) didn't release an active hold: \(reply)")
    }
}
