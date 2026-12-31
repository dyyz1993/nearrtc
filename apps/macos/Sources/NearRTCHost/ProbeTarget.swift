import AppKit
import NearRTCWires

/// A window the latency probe clicks at: every mouse down inside it flips the
/// background between black and white and shows the click count. The viewer
/// only has to notice the flip on screen to measure send-to-present time.
final class ProbeView: NSView {
    private var bright = false
    private var count = 0
    private var tick = 0
    private var timer: Timer?
    /// Continuous change on screen when true, so the capture has steady motion
    /// to carry instead of only reacting to clicks.
    var animate = false {
        didSet {
            timer?.invalidate()
            timer = nil
            if animate {
                timer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60, repeats: true) { [weak self] _ in
                    self?.tick += 1
                    self?.needsDisplay = true
                }
            }
        }
    }

    override var isFlipped: Bool { true }

    override func mouseDown(with event: NSEvent) {
        count += 1
        bright.toggle()
        needsDisplay = true
        log("probe-toggle {\"n\":\(count),\"bright\":\(bright),\"t\":\(String(format: "%.6f", monotonic()))}")
    }

    override func draw(_ dirtyRect: NSRect) {
        (bright ? NSColor.white : NSColor.black).setFill()
        bounds.fill()
        let side = min(bounds.width, bounds.height) * 0.5
        let origin = NSPoint(x: (bounds.width - side) / 2, y: (bounds.height - side) / 2)
        // The probe looks at the centre block only; the surround carries the count.
        (bright ? NSColor.black : NSColor.white).setFill()
        NSRect(origin: origin, size: NSSize(width: side, height: side)).fill()
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        let text = NSAttributedString(string: "\(count % 10)", attributes: [
            .font: NSFont.monospacedSystemFont(ofSize: side * 0.6, weight: .bold),
            .foregroundColor: bright ? NSColor.white : NSColor.black,
            .paragraphStyle: paragraph,
        ])
        text.draw(in: NSRect(origin: origin, size: NSSize(width: side, height: side)))
        let sample = NSAttributedString(string: "NearRTC host  —  12px text  —  小字测试  tick \(tick % 1000)", attributes: [
            .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.gray, .paragraphStyle: paragraph,
        ])
        sample.draw(in: NSRect(x: 0, y: 10, width: bounds.width, height: 20))
    }
}

/// Centred on the main screen, two fifths of its short side: the probe samples
/// the surround an eighth of the short side from the centre, so the window has
/// to reach past that in the captured frame at any scale.
func makeProbeWindow(animate: Bool) -> NSWindow {
    let screen = NSScreen.main?.frame.size ?? NSSize(width: 1920, height: 1080)
    let side = min(screen.width, screen.height) * 0.4
    let view = ProbeView(frame: NSRect(x: 0, y: 0, width: side, height: side))
    view.animate = animate
    let window = NSWindow(contentRect: view.frame, styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.title = "NearRTC probe target"
    window.contentView = view
    window.level = .floating
    window.center()
    window.isReleasedWhenClosed = false
    window.orderFrontRegardless()
    return window
}
