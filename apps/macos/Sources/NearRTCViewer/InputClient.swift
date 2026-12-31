import Foundation
import NearRTCWires
import Network

/// Sends input events to the host's InputServer; reconnects by itself.
final class InputClient {
    private var connection: NWConnection?
    private let host: NWEndpoint
    private let queue = DispatchQueue(label: "neartc.input-client")
    private(set) var sent = 0
    private(set) var failed = 0
    private var connected = false

    init(address: String) throws {
        let (ip, port) = try splitAddress(address)
        host = NWEndpoint.hostPort(host: NWEndpoint.Host(ip), port: NWEndpoint.Port(rawValue: port)!)
    }

    func start() {
        connect()
    }

    private func connect() {
        let connection = NWConnection(to: host, using: .tcp)
        connection.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            switch state {
            case .ready:
                self.connected = true
                log("input channel ready")
            case .waiting:
                // Nothing listens yet (the host starts after the viewer): a
                // waiting connection only retries on its own schedule, so
                // start a fresh one shortly.
                self.connected = false
                connection.cancel()
                self.queue.asyncAfter(deadline: .now() + 1) { self.connect() }
            case let .failed(error):
                self.connected = false
                log("input channel failed: \(error); retrying in 2 s")
                self.queue.asyncAfter(deadline: .now() + 2) { self.connect() }
            case .cancelled:
                self.connected = false
            default:
                break
            }
        }
        connection.start(queue: queue)
        self.connection = connection
    }

    func send(_ event: InputEvent) {
        connection?.send(content: event.encode(), completion: .contentProcessed { [weak self] error in
            guard let self else { return }
            if error == nil { self.sent += 1 } else { self.failed += 1 }
        })
    }

    var isReady: Bool { connected }

    func stop() {
        connection?.cancel()
    }
}
