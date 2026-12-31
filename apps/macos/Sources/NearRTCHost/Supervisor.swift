import Foundation
import NearRTCWires

/// The Python supervisor (`resumption.py sender --avcc`) as a child process:
/// access units go in as records, IDR requests come back as `K` lines and
/// bitrate targets from its rate controller as `B <kbps>` lines.
final class Supervisor {
    private let process = Process()
    private let input = Pipe()
    private let output = Pipe()
    private let errors = Pipe()
    private let queue = DispatchQueue(label: "neartc.supervisor")
    private var running = false
    var onKeyframeRequest: (() -> Void)?
    var onBitrate: ((Int) -> Void)?
    var onExit: ((Int32) -> Void)?
    private(set) var sentFrames = 0
    private(set) var sentBytes = 0

    /// `extra`: more sender options after `--avcc`, e.g. `--shape …` / `--arm …`.
    init(python: String, script: String, directory: String, local: String, keyHex: String, extra: [String] = []) throws {
        process.executableURL = URL(fileURLWithPath: python)
        process.arguments = ["-B", script, "sender", directory, "--local", local, "--avcc"] + extra
        var environment = ProcessInfo.processInfo.environment
        environment["NEARRTC_PAIR_KEY"] = keyHex
        process.environment = environment
        process.standardInput = input
        process.standardOutput = output
        process.standardError = errors
        process.terminationHandler = { [weak self] process in self?.onExit?(process.terminationStatus) }
    }

    func start() throws {
        try process.run()
        running = true
        let out = output.fileHandleForReading
        let err = errors.fileHandleForReading
        queue.async { [self] in
            var buffer = Data()
            while true {
                let data = out.availableData
                if data.isEmpty { break }
                buffer.append(data)
                while let newline = buffer.firstIndex(of: 0x0A) {
                    let line = buffer[buffer.startIndex ..< newline]
                    buffer.removeSubrange(buffer.startIndex ... newline)
                    let text = String(decoding: line, as: UTF8.self).prefix(while: { $0 != "\r" })
                    if Wire.keyframeRequest(in: text) {
                        DispatchQueue.main.async { [weak self] in self?.onKeyframeRequest?() }
                    } else if let kbps = Wire.bitrate(in: text) {
                        DispatchQueue.main.async { [weak self] in self?.onBitrate?(kbps) }
                    }
                }
            }
        }
        // Not the records queue: its reader never returns, and on one serial
        // queue this one would never start (the pipe would fill and stall the supervisor).
        DispatchQueue(label: "neartc.supervisor-stderr", qos: .utility).async {
            while true {
                let data = err.availableData
                if data.isEmpty { break }
                log("supervisor: " + String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines))
            }
        }
    }

    func send(key: Bool, _ unit: Data) {
        guard running else { return }
        let record = Wire.record(key: key, unit)
        do {
            try input.fileHandleForWriting.write(contentsOf: record)
            sentFrames += 1
            sentBytes += record.count
        } catch {
            log("supervisor stdin closed: \(error.localizedDescription)")
            running = false
        }
    }

    func stop() {
        guard running, process.isRunning else { return }
        process.terminate()
        DispatchQueue.global().asyncAfter(deadline: .now() + 1) { [process] in
            if process.isRunning { process.interrupt() }
        }
    }
}
