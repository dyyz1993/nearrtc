import AppKit
import Metal
import NearRTCWires

// NearRTCViewer — the macOS viewing end of the vertical slice: the NearRTC
// receiver behind the Python supervisor, VideoToolbox decode, a Metal window,
// keyboard / mouse back to the host's input port, and a latency probe.
//
//   NearRTCViewer --lab <network-lab/video> --key-file ~/.nearrtc-pair.key \
//                  --directory <ip:port> --local <ip:port> [--input-host <ip:port>]
//                  [--probe 0.7] [--run-seconds 60] [--directory-here] [--width 1280] [--window-corner br] [--log-file <path>]

let options = Options(Array(CommandLine.arguments.dropFirst()))
if let path = options.string("log-file") { LogSink.open(path) }

func fail(_ text: String) -> Never {
    log("NearRTCViewer: \(text)")
    exit(2)
}

let keyHex: String
do {
    let keyFile = try options.required("key-file")
    keyHex = try String(contentsOfFile: keyFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
    guard keyHex.count == 64, keyHex.allSatisfy(\.isHexDigit) else { throw Failure("key file must hold 64 hex characters") }
    _ = try options.required("lab")
    _ = try splitAddress(try options.required("directory"))
    _ = try splitAddress(try options.required("local"))
} catch {
    fail("\(error)")
}

final class ViewerDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private var directory: Supervisor?
    private var supervisor: Supervisor?
    private let decoder = H264Decoder()
    private var view: FrameView?
    private var window: NSWindow?
    private var input: InputClient?
    private var probe: Probe?
    private var stats: Timer?
    private var limit: Timer?
    private var decoded = 0
    private var decodeMs = 0.0
    private var presentMs = 0.0
    private var presents = 0
    private let started = monotonic()

    func applicationDidFinishLaunching(_ notification: Notification) {
        log("viewer pid \(ProcessInfo.processInfo.processIdentifier)")
        do {
            let lab = try options.required("lab")
            let python = options.string("python") ?? "python3"
            let directory = try options.required("directory")
            if options.flags.contains("directory-here") {
                let local = try Supervisor.directory(python: python, script: lab + "/resumption.py", at: directory, keyHex: keyHex)
                try local.start()
                self.directory = local
                Thread.sleep(forTimeInterval: 0.3)
            }
            let supervisor = try Supervisor(
                python: python, script: lab + "/resumption.py", directory: directory,
                local: try options.required("local"), keyHex: keyHex, records: true
            )
            supervisor.onFrame = { [weak self] key, unit in self?.decoder.submit(key: key, unit) }
            supervisor.onExit = { status in log("supervisor exited \(status)") }
            try supervisor.start()
            self.supervisor = supervisor

            guard let device = MTLCreateSystemDefaultDevice() else { fail("no Metal device") }
            let view = try FrameView(device: device)
            let width = options.int("width", 1280)
            let window = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: width, height: width * 9 / 16), styleMask: [.titled, .closable, .resizable],
                backing: .buffered, defer: false
            )
            window.title = "NearRTC viewer"
            window.contentView = view
            window.delegate = self
            if let corner = options.string("window-corner"), let screen = NSScreen.main {
                // Away from the probe target, which sits at the centre.
                let size = window.frame.size, area = screen.visibleFrame
                let margin: CGFloat = 20
                let x = corner.hasSuffix("r") ? area.maxX - size.width - margin : area.minX + margin
                let y = corner.hasSuffix("b") ? area.minY + margin : area.maxY - size.height - margin
                window.setFrameOrigin(NSPoint(x: x, y: y))
            } else {
                window.center()
            }
            window.level = .floating
            window.isReleasedWhenClosed = false
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            self.view = view
            self.window = window

            decoder.onFrame = { [weak self] buffer, _, sequence, decode in
                guard let self else { return }
                self.decoded += 1
                self.decodeMs += decode * 1000
                self.view?.enqueue(buffer, sequence: sequence, arrived: monotonic())
            }
            view.onBeforePresent = { [weak self] buffer, sequence in self?.probe?.observe(buffer, sequence: sequence) }
            view.onPresented = { [weak self] sequence, presented, arrived in
                guard let self else { return }
                // The lab Mac is a VM whose paravirtualized GPU reports no
                // present time: fall back to when the handler ran.
                let shown = presented > 0 ? presented : monotonic()
                if self.presents == 0 { log(String(format: "present-base presented=%.3f fallback=%.3f", presented, shown)) }
                self.presents += 1
                self.presentMs += max(0, shown - arrived) * 1000
                self.probe?.presented(sequence: sequence, at: shown)
            }
            if let address = options.string("input-host") {
                let client = try InputClient(address: address)
                client.start()
                input = client
                view.onInput = { [weak client] event in client?.send(event) }
            }
            if let text = options.string("probe"), let interval = Double(text), interval > 0 {
                let probe = Probe(interval: interval)
                probe.send = { [weak self] event in self?.view?.onInput?(event) }
                probe.ready = { [weak self] in self?.input?.isReady ?? false }
                probe.snapshotDirectory = options.string("snapshot-dir")
                probe.start()
                self.probe = probe
            }
            if let text = options.string("run-seconds"), let seconds = Double(text) {
                limit = Timer.scheduledTimer(withTimeInterval: seconds, repeats: false) { _ in finish() }
            }
        } catch {
            fail("\(error)")
        }
        stats = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in self?.report() }
        report()
        signal(SIGINT) { _ in finish() }
        signal(SIGTERM) { _ in finish() }
    }

    /// One summary line before the process goes away.
    func close() {
        report()
        log("viewer-summary \(probe?.summary ?? "{\"n\":0}")")
        probe?.stop()
        supervisor?.stop()
        directory?.stop()
        input?.stop()
    }

    private func report() {
        let elapsed = monotonic() - started
        log(String(
            format: "viewer-stats decoded=%d presented=%d dropped=%d unpresented=%d nodrawable=%d kbps=%.0f decode_ms=%.2f present_ms=%.2f rejected=%d failures=%d hw_decode=%@ size=%dx%d elapsed=%.1f",
            decoded, presents, view?.dropped ?? 0, view?.unpresented ?? 0, view?.noDrawable ?? 0, Double(supervisor?.receivedBytes ?? 0) * 8 / 1000 / elapsed,
            decoded > 0 ? decodeMs / Double(decoded) : 0, presents > 0 ? presentMs / Double(presents) : 0,
            decoder.rejected, decoder.failures, decoder.hardware ? "yes" : "no", decoder.width, decoder.height, elapsed
        ))
        decoded = 0
        decodeMs = 0
        presents = 0
        presentMs = 0
    }

    func windowWillClose(_ notification: Notification) { finish() }
}

private weak var running: ViewerDelegate?

/// From the run timer, the window close and SIGINT / SIGTERM alike.
func finish() -> Never {
    running?.close()
    exit(0)
}

let app = NSApplication.shared
let delegate = ViewerDelegate()
running = delegate
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
