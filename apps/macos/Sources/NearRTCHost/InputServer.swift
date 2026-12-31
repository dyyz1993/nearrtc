import AppKit
import ApplicationServices
import Foundation
import NearRTCWires
import Network

/// Takes the viewer's keyboard / mouse events over TCP and posts them as
/// CGEvents. Needs Accessibility (trust) for the posting process; without it
/// the video keeps running and injection is refused with a logged reason.
final class InputServer {
    private var listener: NWListener?
    private var connections: [NWConnection] = []
    /// Pixel size of the captured screen, for normalised coordinates.
    var screenSize: () -> (Int, Int) = { (0, 0) }
    private(set) var trusted = AXIsProcessTrusted()
    private(set) var injected = 0
    /// Synthetic source: left button downs go to `onVirtualClick` instead of the desktop.
    var virtualClicks = false
    var onVirtualClick: (() -> Void)?

    func start(port: UInt16) throws {
        let parameters = NWParameters.tcp
        parameters.allowLocalEndpointReuse = true
        let listener = try NWListener(using: parameters, on: NWEndpoint.Port(rawValue: port)!)
        let queue = DispatchQueue(label: "neartc.input")
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { return }
            self.connections.append(connection)
            connection.start(queue: queue)
            self.receive(connection, buffer: Data())
        }
        listener.stateUpdateHandler = { state in
            if case let .failed(error) = state { log("input listener failed: \(error)") }
        }
        listener.start(queue: queue)
        self.listener = listener
        log("input server on port \(port), accessibility trusted=\(trusted)\(virtualClicks ? ", clicks flip the synthetic source" : "")")
    }

    private func receive(_ connection: NWConnection, buffer input: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            var buffer = input
            if let data { buffer.append(data) }
            while let event = InputEvent(buffer) {
                self.inject(event)
                buffer.removeFirst(InputEvent.size)
            }
            if isComplete || error != nil {
                self.connections.removeAll { $0 === connection }
                return
            }
            self.receive(connection, buffer: buffer)
        }
    }

    private func inject(_ event: InputEvent) {
        if virtualClicks || !trusted {
            // Nothing is posted: a left button down goes to `onVirtualClick`
            // (the synthetic source, or the probe window flipped in process).
            if event.kind == .button, event.button == 0, event.down != 0 { onVirtualClick?() }
            return
        }
        let (width, height) = screenSize()
        let point = CGPoint(x: CGFloat(event.x) * CGFloat(width), y: CGFloat(event.y) * CGFloat(height))
        var posted: CGEvent?
        switch event.kind {
        case .move:
            posted = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: .left)
        case .button:
            let button: CGMouseButton = [CGMouseButton.left, .right, .center][Int(event.button) % 3]
            let type: CGEventType = event.down != 0
                ? [.leftMouseDown, .rightMouseDown, .otherMouseDown][Int(event.button) % 3]
                : [.leftMouseUp, .rightMouseUp, .otherMouseUp][Int(event.button) % 3]
            posted = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: button)
            if type == .otherMouseDown || type == .otherMouseUp { posted?.setIntegerValueField(.mouseEventButtonNumber, value: 2) }
        case .wheel:
            posted = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                             wheel1: Int32(event.dy), wheel2: Int32(event.dx), wheel3: 0)
        case .key:
            posted = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(event.keycode), keyDown: event.down != 0)
            posted?.flags = CGEventFlags(rawValue: UInt64(event.flags))
        }
        guard let posted else { return }
        posted.post(tap: .cghidEventTap)
        injected += 1
    }

    func stop() {
        listener?.cancel()
        connections.forEach { $0.cancel() }
    }
}
