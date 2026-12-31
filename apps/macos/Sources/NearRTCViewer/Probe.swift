import CoreImage
import CoreVideo
import Foundation
import NearRTCWires

/// Input-to-screen latency: click the host's probe target every so often and
/// time from the click leaving this machine to the frame that shows that
/// click actually being presented. Both stamps are on the viewer's own clock.
///
/// The host's probe window paints its surround at `HostProbe.level` grey for
/// click count mod 10, so a frame names the click it shows and the pairing is
/// exact. A surround that only flips (the synthetic source) is paired the old
/// way, each flip with the oldest click still waiting — which any flip the
/// viewer never saw (video starting after the clicks, a gap, two clicks in
/// one frame) shifted for the rest of the run: the "constant 2 s late" that
/// rounds 2 and 3 chased was this, at 1 s per unseen click.
enum HostProbe {
    static func level(for count: Int) -> Double { 0.10 + 0.08 * Double(count % 10) }
    /// The count a surround of this luma shows, nil for black or white.
    static func count(inLuma luma: Double) -> Int? {
        let steps = (luma - 0.10) / 0.08
        let count = Int(steps.rounded())
        guard (0...9).contains(count), abs(steps - Double(count)) < 0.45 else { return nil }
        return count
    }
}

final class Probe {
    var send: ((InputEvent) -> Void)?
    var ready: () -> Bool = { false }
    private let interval: Double
    private let queue = DispatchQueue(label: "neartc.probe")
    private var timer: DispatchSourceTimer?
    private var pending: [(id: Int, sent: Double)] = []
    private var flip: (sequence: Int, probe: (id: Int, sent: Double))?
    private var last: Double?
    private var lastCount: Int?
    private var lastPresented: Double?
    private var id = 0
    private(set) var samples: [Double] = []
    private(set) var missed = 0
    private var pendingLock = NSLock()

    init(interval: Double) {
        self.interval = interval
    }

    func start() {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 3, repeating: interval)
        timer.setEventHandler { [weak self] in self?.click() }
        timer.resume()
        self.timer = timer
    }

    func stop() {
        timer?.cancel()
        missed += pendingLock.withLock { pending.count }
    }

    private func click() {
        // Clicks start once the video has shown a frame and then keep their
        // pace whatever the video does: a freeze must show up as slow clicks,
        // not as a probe that politely waits for the picture to come back.
        guard ready(), lastPresented != nil else { return }
        id += 1
        let sent = monotonic()
        send?(InputEvent(kind: .button, x: 0.5, y: 0.5, button: 0, down: 1))
        queue.asyncAfter(deadline: .now() + 0.04) { [weak self] in
            self?.send?(InputEvent(kind: .button, x: 0.5, y: 0.5, button: 0, down: 0))
        }
        // A click whose flip never shows up is counted, not waited for.
        pendingLock.withLock { pending.append((id, sent)) }
    }

    /// Render queue, before the frame goes to the screen: look at a patch in
    /// the probe target's surround (an eighth of the short side right and below
    /// the centre), clear of the centre block and its digit whatever the
    /// capture scale.
    private var observations = 0
    /// Every 15th of the first 90 frames is written here as a PNG: what the
    /// viewer really shows, for the record and for checking the sample point.
    var snapshotDirectory: String?

    func observe(_ buffer: CVPixelBuffer, sequence: Int) {
        let luma = Self.patchLuma(buffer)
        guard let luma else { return }
        observations += 1
        if observations % 15 == 1 { log(String(format: "probe-luma %.3f seq=%d", luma, sequence)) }
        if let snapshotDirectory, observations % 15 == 1, observations <= 91 {
            let image = CIImage(cvPixelBuffer: buffer)
            if let data = CIContext().pngRepresentation(of: image, format: .RGBA8, colorSpace: CGColorSpace(name: CGColorSpace.sRGB)!) {
                try? data.write(to: URL(fileURLWithPath: String(format: "%@/frame-%03d.png", snapshotDirectory, observations)))
            }
        }
        queue.async { [self] in
            defer {
                last = luma
                lastCount = HostProbe.count(inLuma: luma)
            }
            let now = monotonic()
            if let count = HostProbe.count(inLuma: luma) {
                guard count != lastCount else { return }
                expire(now)
                // The frame shows click `count`: pair it with that click, and
                // with nothing when that click is gone (the video skipped it).
                guard let probe = pendingLock.withLock({ pending.first { $0.id % 10 == count } }) else { return }
                pendingLock.withLock { pending.removeAll { $0.id == probe.id } }
                flip = (sequence, probe)
                return
            }
            guard let previous = last, abs(luma - previous) > 0.4 else { return }
            // A flip that names nothing (the synthetic source): the oldest click.
            expire(now)
            guard let probe = pendingLock.withLock({ pending.isEmpty ? nil : pending.removeFirst() }) else {
                missed += 1
                return
            }
            flip = (sequence, probe)
        }
    }

    /// A click whose flip takes this long is a stall, not a latency sample.
    private func expire(_ now: Double) {
        missed += pendingLock.withLock { () -> Int in
            let before = pending.count
            pending.removeAll { now - $0.sent > 3 }
            return before - pending.count
        }
    }

    /// Render queue: the frame carrying the flip reached the screen.
    func presented(sequence: Int, at time: Double) {
        queue.async { [self] in
            lastPresented = time
            guard let flip, flip.sequence == sequence else { return }
            let probe = flip.probe
            self.flip = nil
            let ms = (time - probe.sent) * 1000
            samples.append(ms)
            log(String(format: "probe {\"id\":%d,\"ms\":%.1f}", probe.id, ms))
        }
    }

    var summary: String {
        let sorted = samples.sorted()
        func percentile(_ fraction: Double) -> Double {
            guard !sorted.isEmpty else { return 0 }
            return sorted[min(sorted.count - 1, Int(Double(sorted.count - 1) * fraction))]
        }
        return String(format: "{\"n\":%d,\"median_ms\":%.1f,\"p95_ms\":%.1f,\"max_ms\":%.1f,\"missed\":%d}",
                      sorted.count, percentile(0.5), percentile(0.95), sorted.last ?? 0, missed)
    }

    nonisolated static func patchLuma(_ buffer: CVPixelBuffer) -> Double? {
        guard CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) else { return nil }
        let width = CVPixelBufferGetWidthOfPlane(buffer, 0)
        let height = CVPixelBufferGetHeightOfPlane(buffer, 0)
        let bytesPerRow = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
        let short = min(width, height)
        let originX = width / 2 + short / 8
        let originY = height / 2 + short / 8
        let pixels = bytesPerRow / 4
        let bytes = base.assumingMemoryBound(to: UInt8.self)
        var total = 0.0
        var count = 0
        for y in stride(from: originY - 8, to: min(originY + 8, height), by: 2) {
            for x in stride(from: originX - 8, to: min(originX + 8, width), by: 2) {
                let offset = y * pixels * 4 + x * 4
                // BGRA: blue, green, red.
                total += (Double(bytes[offset + 2]) + Double(bytes[offset + 1]) + Double(bytes[offset])) / (3 * 255)
                count += 1
            }
        }
        return count > 0 ? total / Double(count) : nil
    }
}
