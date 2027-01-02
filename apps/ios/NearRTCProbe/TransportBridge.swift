import CNearRTCProbe
import Foundation
import NearRTCWires

/// The Rust viewer (`crates/nearrtc-probe`) behind its C ABI: pairing, the
/// receiver, decryption and the keyframe gate run in-process. Frames are
/// polled on their own thread and handed over like the supervisor's records:
/// a keyframe bit and the access unit.
final class TransportBridge {
    /// Called on the poll thread in decode order.
    var onFrame: ((Bool, Data) -> Void)?
    private(set) var receivedBytes = 0
    private var thread: Thread?
    private var running = false

    func start(keyHex: String, directory: String, local: String, conceal: Bool = false) throws {
        nearrtc_probe_set_conceal(conceal ? 1 : 0)
        let code = keyHex.withCString { key in
            directory.withCString { at in
                local.withCString { mine in nearrtc_probe_start(key, at, mine) }
            }
        }
        guard code == 0 else { throw Failure("transport start \(code): \(status())") }
        running = true
        let thread = Thread { [weak self] in self?.poll() }
        thread.name = "neartc.poll"
        self.thread = thread
        thread.start()
    }

    private func poll() {
        // A record is at most MAX_FRAME; the Rust side says -2 rather than overflow.
        var buffer = [UInt8](repeating: 0, count: 2 * 1024 * 1024 + 64)
        while running {
            let count = nearrtc_probe_poll(&buffer, UInt(buffer.count), 250)
            if count == -1 { break }
            guard count > 0 else { continue }
            // `index u32 ‖ flags u8 ‖ access unit`: the supervisor's record without its length.
            let flags = buffer[4]
            receivedBytes += Int(count)
            onFrame?(flags & 1 != 0, Data(buffer[5 ..< Int(count)]))
        }
    }

    func stats() -> String { text(nearrtc_probe_stats) }
    func status() -> String { text(nearrtc_probe_status) }

    private func text(_ query: (UnsafeMutablePointer<UInt8>?, UInt) -> Int64) -> String {
        var buffer = [UInt8](repeating: 0, count: 16 * 1024)
        let length = query(&buffer, UInt(buffer.count))
        guard length > 0 else { return "" }
        return String(decoding: buffer[..<Int(length)], as: UTF8.self)
    }

    func stop() {
        running = false
        nearrtc_probe_stop()
    }
}
