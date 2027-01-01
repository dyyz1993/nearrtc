import Metal
import NearRTCWires
import UIKit

// NearRTCProbe — the iOS probe viewer: the macOS viewer's decode, Metal
// display and latency probe on a phone-sized screen, with the Rust viewer
// transport in-process instead of the Python supervisor. Configuration comes
// from `Documents/probe.json` in the app container (keys never ride argv):
//   {"directory": "ip:port", "local": "ip:port", "key": "<64 hex>", "input": "ip:port",
//    "probe": 0.7, "runSeconds": 60, "logFile": "probe.log"}

struct ProbeConfig: Decodable {
    let directory: String
    let local: String
    let key: String
    let input: String
    let probe: Double
    let runSeconds: Double
    let logFile: String
    /// Records past a gap go on to the decoder instead of waiting for the
    /// next keyframe; absent is off.
    let conceal: Bool?
}

func fail(_ text: String) -> Never {
    log("NearRTCProbe: \(text)")
    exit(2)
}

final class ProbeViewController: UIViewController {
    static let shared = ProbeViewController()

    private var transport: TransportBridge?
    private let decoder = H264Decoder()
    private var view_: FrameView?
    private var input: InputClient?
    private var probe: Probe?
    private var stats: Timer?
    private var limit: Timer?
    private var decoded = 0
    private var decodeMs = 0.0
    private var presentMs = 0.0
    private var presents = 0
    private let started = monotonic()
    private var finished = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        let folder = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        let config: ProbeConfig
        do {
            let data = try Data(contentsOf: folder.appendingPathComponent("probe.json"))
            config = try JSONDecoder().decode(ProbeConfig.self, from: data)
            guard config.key.count == 64, config.key.allSatisfy(\.isHexDigit) else { throw Failure("key must hold 64 hex characters") }
            _ = try splitAddress(config.directory)
            _ = try splitAddress(config.local)
            LogSink.open(folder.appendingPathComponent(config.logFile).path)
        } catch {
            fail("\(error)")
        }
        log("probe pid \(ProcessInfo.processInfo.processIdentifier) directory \(config.directory) local \(config.local)")
        do {
            let transport = TransportBridge()
            transport.onFrame = { [weak self] key, unit in self?.decoder.submit(key: key, unit) }
            try transport.start(
                keyHex: config.key, directory: config.directory, local: config.local,
                conceal: config.conceal == true)
            self.transport = transport

            guard let device = MTLCreateSystemDefaultDevice() else { fail("no Metal device") }
            let view = try FrameView(device: device)
            view.translatesAutoresizingMaskIntoConstraints = false
            self.view.addSubview(view)
            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: self.view.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: self.view.trailingAnchor),
                view.topAnchor.constraint(equalTo: self.view.topAnchor),
                view.bottomAnchor.constraint(equalTo: self.view.bottomAnchor),
            ])
            view_ = view
            decoder.onFrame = { [weak self] buffer, _, sequence, decode in
                guard let self else { return }
                self.decoded += 1
                self.decodeMs += decode * 1000
                self.view_?.enqueue(buffer, sequence: sequence, arrived: monotonic())
            }
            view.onBeforePresent = { [weak self] buffer, sequence in self?.probe?.observe(buffer, sequence: sequence) }
            view.onPresented = { [weak self] sequence, presented, arrived in
                guard let self else { return }
                // A VM's paravirtualized GPU reports no present time: fall back
                // to when the handler ran, as the desktop viewer does.
                let shown = presented > 0 ? presented : monotonic()
                if self.presents == 0 { log(String(format: "present-base presented=%.3f fallback=%.3f", presented, shown)) }
                self.presents += 1
                self.presentMs += max(0, shown - arrived) * 1000
                self.probe?.presented(sequence: sequence, at: shown)
            }
            if !config.input.isEmpty {
                let client = try InputClient(address: config.input)
                client.start()
                input = client
            }
            if config.probe > 0 {
                let probe = Probe(interval: config.probe)
                probe.send = { [weak self] event in self?.input?.send(event) }
                probe.ready = { [weak self] in self?.input?.isReady ?? false }
                probe.start()
                self.probe = probe
            }
            if config.runSeconds > 0 {
                limit = Timer.scheduledTimer(withTimeInterval: config.runSeconds, repeats: false) { _ in finish() }
            }
        } catch {
            fail("\(error)")
        }
        stats = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in self?.report() }
        report()
    }

    private func report() {
        let elapsed = monotonic() - started
        log(String(
            format: "viewer-stats decoded=%d presented=%d dropped=%d unpresented=%d nodrawable=%d kbps=%.0f decode_ms=%.2f present_ms=%.2f rejected=%d failures=%d hw_decode=%@ size=%dx%d elapsed=%.1f %@",
            decoded, presents, view_?.dropped ?? 0, view_?.unpresented ?? 0, view_?.noDrawable ?? 0, Double(transport?.receivedBytes ?? 0) * 8 / 1000 / elapsed,
            decoded > 0 ? decodeMs / Double(decoded) : 0, presents > 0 ? presentMs / Double(presents) : 0,
            decoder.rejected, decoder.failures, decoder.hardware ? "yes" : "no", decoder.width, decoder.height, elapsed,
            transport?.stats() ?? ""
        ))
        decoded = 0
        decodeMs = 0
        presents = 0
        presentMs = 0
    }

    /// One summary line before the app goes away.
    func close() {
        guard !finished else { return }
        finished = true
        report()
        log("viewer-summary \(probe?.summary ?? "{\"n\":0}")")
        probe?.stop()
        transport?.stop()
        input?.stop()
    }
}

final class ProbeAppDelegate: UIResponder, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        application.isIdleTimerDisabled = true
        return true
    }
}

/// iOS 27 refuses to run an app without a scene delegate, so the window
/// lives here.
@objc(ProbeSceneDelegate)
final class ProbeSceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options connectionOptions: UIScene.ConnectionOptions) {
        guard let windowScene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: windowScene)
        window.rootViewController = ProbeViewController.shared
        window.makeKeyAndVisible()
        running = ProbeViewController.shared
        self.window = window
    }
}

private weak var running: ProbeViewController?

/// From the run timer and signals alike.
func finish() -> Never {
    running?.close()
    exit(0)
}

signal(SIGINT) { _ in finish() }
signal(SIGTERM) { _ in finish() }
UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, NSStringFromClass(ProbeAppDelegate.self))
