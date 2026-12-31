import Foundation
import NearRTCWires

/// `resumption.py viewer --records` as a child process: framed access units on
/// stdout become (keyframe, unit) callbacks on a reader thread.
final class Supervisor {
    private let process = Process()
    private let output = Pipe()
    private let errors = Pipe()
    private let queue = DispatchQueue(label: "neartc.supervisor", qos: .userInteractive)
    private var running = false
    var onFrame: ((Bool, Data) -> Void)?
    var onExit: ((Int32) -> Void)?
    private(set) var receivedBytes = 0

    init(python: String, script: String, directory: String, local: String, keyHex: String, records: Bool) throws {
        process.executableURL = URL(fileURLWithPath: python)
        process.arguments = ["-B", script, "viewer", directory, "--local", local] + (records ? ["--records"] : [])
        var environment = ProcessInfo.processInfo.environment
        environment["NEARRTC_PAIR_KEY"] = keyHex
        process.environment = environment
        process.standardOutput = output
        process.standardError = errors
        process.terminationHandler = { [weak self] process in self?.onExit?(process.terminationStatus) }
    }

    func start() throws {
        try process.run()
        running = true
        let out = output.fileHandleForReading
        queue.async { [self] in
            var buffer = Data()
            while true {
                let data = out.availableData
                if data.isEmpty { break }
                buffer.append(data)
                while let record = Wire.parseRecord(buffer) {
                    buffer.removeFirst(record.size)
                    receivedBytes += record.size
                    onFrame?(record.key, record.unit)
                }
                // Nothing parses and the buffer is far past any legal unit: the
                // stream is not the record format we expect.
                if buffer.count > 2 * 1024 * 1024, Wire.parseRecord(buffer) == nil {
                    log("supervisor output is not app records")
                    break
                }
            }
            running = false
        }
        // Not the records queue: its reader never returns, and on one serial
        // queue this one would never start (the pipe would fill and stall the supervisor).
        DispatchQueue(label: "neartc.supervisor-stderr", qos: .utility).async { [self] in
            let err = errors.fileHandleForReading
            while true {
                let data = err.availableData
                if data.isEmpty { break }
                log("supervisor: " + String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines))
            }
        }
    }

    /// The directory role too, when the viewer machine also hosts rendezvous.
    static func directory(python: String, script: String, at: String, keyHex: String) throws -> Supervisor {
        let supervisor = try Supervisor(python: python, script: script, directory: at, local: "127.0.0.1:1", keyHex: keyHex, records: false)
        supervisor.process.arguments = ["-B", script, "directory", at]
        return supervisor
    }

    func stop() {
        guard running, process.isRunning else { return }
        process.terminate()
    }
}
