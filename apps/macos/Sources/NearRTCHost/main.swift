import AppKit
import NearRTCWires

// NearRTCHost — the macOS end of the vertical slice: capture + VideoToolbox
// encode on this machine, the NearRTC sender behind the Python supervisor,
// keyboard / mouse injection for the viewer, and a probe target window.
//
//   NearRTCHost --lab <network-lab/video> --key-file ~/.nearrtc-pair.key \
//                --directory <ip:port> --local <ip:port> [--input-port 45790]
//                [--kbps 8000] [--fps 30] [--width 1920] [--animate] [--exclude-app NearRTCViewer]
//                [--source synthetic --height 1080 | --source video --video <file>] [--log-file <path>] [--probe-window never]
//                [--shape 'delay=0,loss=1,rate=1000,queue=230'] [--arm quick|replay|latest]   (two-host runs)
//                [--min-idr-ms 500]   forced IDRs no closer than this (the receiver asks often under loss)
//                [--duplicate]   every picture encoded twice, half a frame apart: a decoder that emits a frame only once the next one is in emits it a frame interval sooner
//                [--rate-limit-pct 150]   DataRateLimits: at most this share of the target bitrate per second (0 = off)
//                [--diag-capture]   date every flip at the screen, the capture and the encoder (--capture-lag every second)
//                [--capture-watchdog]   rebuild the capture stream when its frames run > 400 ms behind the screen
//                [--rate-control] [--start-kbps 2500]   the supervisor picks the bitrate from the receiver's reports,
//                                                       up to --kbps, starting here; best with --rate-limit-pct
//
// `--source synthetic` needs no permissions: drawn frames go through the same
// encoder and transport, and viewer clicks flip the probe block in the frames.
// `--source video --video <file>` needs none either: the file's frames, decoded
// on a timer at --fps, go through the same encoder and transport — a recorded
// workload (the remote-desktop benchmark loop) without a screen capture.

let options = Options(Array(CommandLine.arguments.dropFirst()))
if let path = options.string("log-file") { LogSink.open(path) }

func fail(_ text: String) -> Never {
    log("NearRTCHost: \(text)")
    exit(2)
}

func parsed() throws -> (directory: String, local: String, keyHex: String, lab: String, python: String) {
    let directory = try options.required("directory")
    let local = try options.required("local")
    _ = try splitAddress(directory)
    _ = try splitAddress(local)
    let keyFile = try options.required("key-file")
    let keyHex = try String(contentsOfFile: keyFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
    guard keyHex.count == 64, keyHex.allSatisfy(\.isHexDigit) else { throw Failure("key file must hold 64 hex characters") }
    return (directory, local, keyHex, try options.required("lab"), options.string("python") ?? "python3")
}

let settings: (directory: String, local: String, keyHex: String, lab: String, python: String)
do {
    settings = try parsed()
} catch {
    fail("\(error)")
}
if options.string("source") == "video" && options.string("video") == nil {
    fail("--source video needs --video <file>")
}

let synthetic = options.string("source") == "synthetic"
let video: URL? = options.string("source") == "video" ? URL(fileURLWithPath: options.string("video") ?? "") : nil

/// Main thread only; `@unchecked Sendable` keeps the timer and task closures quiet.
final class HostDelegate: NSObject, NSApplicationDelegate, @unchecked Sendable {
    private let encoder = CaptureEncoder()
    private let input = InputServer()
    private var supervisor: Supervisor?
    private var probe: NSWindow?
    private var stats: Timer?
    private var refilter: Timer?
    private var limit: Timer?
    private var frames = 0
    private var bytes = 0
    private var keys = 0
    private var keyframeRequests = 0
    private let probeLock = NSLock()
    private var probeState: (count: Int, level: Double, toggle: Double)?
    private var lastTick = 0.0
    private var stall: Timer?

    func applicationDidFinishLaunching(_ notification: Notification) {
        log("host pid \(ProcessInfo.processInfo.processIdentifier) source \(synthetic ? "synthetic" : video == nil ? "screen" : "video") \(CommandLine.arguments.dropFirst().joined(separator: " "))")
        if !synthetic, video == nil, options.string("probe-window") != "never" {
            probe = makeProbeWindow(animate: options.flags.contains("animate"))
        }
        let probeView = probe?.contentView as? ProbeView
        if options.flags.contains("diag-capture") {
            probeView?.onFlip = { [weak self] count, level, at in
                guard let self else { return }
                self.probeLock.lock()
                self.probeState = (count, level, at)
                self.probeLock.unlock()
            }
            probeView?.onDraw = { count in log("probe-draw {\"n\":\(count),\"t\":\(String(format: "%.6f", monotonic()))}") }
            encoder.probeState = { [weak self] in
                guard let self else { return nil }
                self.probeLock.lock()
                defer { self.probeLock.unlock() }
                return self.probeState
            }
            // A main thread held up for half a second or more is the one thing
            // seen so far to precede the picture running a constant 2 s late.
            lastTick = monotonic()
            stall = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
                guard let self else { return }
                let now = monotonic()
                if now - self.lastTick > 1.5 { log(String(format: "main-stall {\"ms\":%.0f,\"t\":%.3f}", (now - self.lastTick - 1.0) * 1000, now)) }
                self.lastTick = now
            }
        }
        encoder.captureWatchdog = options.flags.contains("capture-watchdog")
        // Each picture twice, half a frame apart: for a decoder that holds a frame until the next one is in.
        encoder.duplicateFrames = options.flags.contains("duplicate")
        do {
            var extra: [String] = []
            if let shape = options.string("shape") { extra += ["--shape", shape] }
            if let arm = options.string("arm") { extra += ["--arm", arm] }
            let kbps = options.int("kbps", 8000)
            // With the controller, the encoder starts where the controller does
            // so the first IDR is sized for a link that is still unknown.
            let start = options.flags.contains("rate-control") ? min(kbps, options.int("start-kbps", 2500)) : kbps
            if options.flags.contains("rate-control") { extra += ["--rate-control", "\(kbps)", "--start-kbps", "\(start)"] }
            let supervisor = try Supervisor(
                python: settings.python,
                script: settings.lab + "/resumption.py",
                directory: settings.directory, local: settings.local, keyHex: settings.keyHex, extra: extra
            )
            supervisor.onKeyframeRequest = { [weak self] in
                self?.keyframeRequests += 1
                self?.encoder.forceKeyframe = true
            }
            supervisor.onBitrate = { [weak self] kbps in self?.encoder.setBitrate(kbps) }
            supervisor.onExit = { status in log("supervisor exited \(status)") }
            try supervisor.start()
            self.supervisor = supervisor
            encoder.minKeyframeInterval = Double(options.int("min-idr-ms", 500)) / 1000
            encoder.rateLimit = Double(options.int("rate-limit-pct", 0)) / 100
            encoder.onFrame = { [weak self] unit, key in
                guard let self else { return }
                self.supervisor?.send(key: key, unit)
                self.frames += 1
                self.bytes += unit.count
                if key { self.keys += 1 }
            }
            input.virtualClicks = synthetic
            input.onVirtualClick = synthetic
                ? { [weak self] in self?.encoder.synthetic?.click() }
                : { DispatchQueue.main.async { probeView?.flip() } }
            try input.start(port: UInt16(options.int("input-port", 45790)))
            let width = options.int("width", 1920), fps = options.int("fps", 30)
            if synthetic {
                try encoder.startSynthetic(width: width, height: options.int("height", width * 9 / 16), fps: fps, kbps: start)
                input.screenSize = { (width, options.int("height", width * 9 / 16)) }
            } else if let video {
                try encoder.startVideo(url: video, fps: fps, kbps: start)
                let size = encoder.video?.naturalSize ?? (width, width * 9 / 16)
                input.screenSize = { size }
            } else {
                Task { [weak self] in
                    guard let self else { return }
                    do {
                        self.encoder.excludeApp = options.string("exclude-app")
                        try await self.encoder.startCapture(width: width, fps: fps, kbps: start)
                        if self.encoder.excludeApp != nil {
                            self.refilter = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in
                                guard let self else { return }
                                Task { await self.encoder.refilter() }
                            }
                        }
                        self.input.screenSize = { (self.encoder.width, self.encoder.height) }
                    } catch {
                        log("capture failed: \(error) — is Screen Recording allowed for this executable?")
                        exit(3)
                    }
                }
            }
        } catch {
            fail("\(error)")
        }
        stats = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            guard let self else { return }
            log(String(format: "host-stats frames=%d keys=%d idr_req=%d kbps=%.0f target=%d key_kb=%d max_au_kb=%d sent=%d drawn=%d silent=%d skipped=%d encdropped=%d injected=%d enc_ms=%.0f flip_ms=%@ rebuilds=%d encoder=%@",
                       self.frames, self.keys, self.keyframeRequests, Double(self.bytes) * 8 / 1000 / 2, self.encoder.targetKbps, self.encoder.keyBytes / 1024, self.encoder.maxUnit / 1024, self.supervisor?.sentFrames ?? 0, self.encoder.synthetic?.drawn ?? self.encoder.video?.drawn ?? 0, self.encoder.silent, self.encoder.skipped, self.encoder.encoderDrops,
                       self.input.injected, self.encoder.encodeLatencyMs, self.encoder.flipLatencyMs < 0 ? "-" : String(format: "%.0f", self.encoder.flipLatencyMs), self.encoder.rebuilds, self.encoder.hardware ? "hardware" : "software"))
            self.frames = 0
            self.bytes = 0
            self.keys = 0
            self.keyframeRequests = 0
            self.encoder.resetCounters()
        }
        if let text = options.string("run-seconds"), let seconds = Double(text) {
            limit = Timer.scheduledTimer(withTimeInterval: seconds, repeats: false) { [weak self] _ in self?.shutdown() }
        }
        signal(SIGINT) { _ in exit(0) }
        signal(SIGTERM) { _ in exit(0) }
    }

    /// The run timer: stop the supervisor with SIGTERM so it prints its shaper
    /// counters, give the log a moment to catch them, then leave.
    func shutdown() -> Never {
        stats?.invalidate()
        refilter?.invalidate()
        limit?.invalidate()
        encoder.stop()
        supervisor?.stop()
        input.stop()
        Thread.sleep(forTimeInterval: 0.8)
        log("host done")
        exit(0)
    }

    func applicationWillTerminate(_ notification: Notification) {
        stats?.invalidate()
        refilter?.invalidate()
        limit?.invalidate()
        encoder.stop()
        supervisor?.stop()
        input.stop()
    }
}

let app = NSApplication.shared
let delegate = HostDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
