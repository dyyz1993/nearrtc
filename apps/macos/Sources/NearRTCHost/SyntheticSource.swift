import AppKit
import CoreVideo
import Foundation
import NearRTCWires

/// Frames drawn with CoreGraphics on a timer: the encoder, transport and viewer
/// run end to end without Screen Recording or Accessibility. A click from the
/// viewer flips the centre block itself, so the click-to-present chain is timed
/// even when nothing can be injected into the desktop.
final class SyntheticSource {
    var onFrame: ((CVPixelBuffer) -> Void)?
    private var pool: CVPixelBufferPool?
    private var timer: DispatchSourceTimer?
    private let queue = DispatchQueue(label: "neartc.synthetic", qos: .userInteractive)
    private let width: Int
    private let height: Int
    private var count: Int64 = 0
    private var bright = false
    private(set) var drawn = 0

    init(width: Int, height: Int) throws {
        self.width = width
        self.height = height
        let attributes = [
            kCVPixelBufferWidthKey: width, kCVPixelBufferHeightKey: height,
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferCGImageCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:],
        ] as [CFString: Any]
        var pool: CVPixelBufferPool?
        let status = CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attributes as CFDictionary, &pool)
        guard status == kCVReturnSuccess, let pool else { throw Failure("pixel buffer pool status \(status)") }
        self.pool = pool
    }

    func start(fps: Int) {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 0.1, repeating: 1.0 / Double(fps), leeway: .milliseconds(2))
        timer.setEventHandler { [weak self] in self?.tick() }
        timer.resume()
        self.timer = timer
    }

    func stop() {
        timer?.cancel()
        timer = nil
    }

    func resetCounters() { drawn = 0 }

    /// The viewer clicked: the probe block flips on the next frame.
    func click() {
        queue.async { [self] in bright.toggle() }
    }

    /// Same layout as the probe target window: surround and centre block in
    /// opposite colours, a digit in the block, plus a bar sweeping across so the
    /// encoder always has motion to spend bits on.
    private func tick() {
        guard let pool else { return }
        var held: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &held) == kCVReturnSuccess, let buffer = held else { return }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        guard let base = CVPixelBufferGetBaseAddress(buffer),
              let context = CGContext(
                data: base, width: width, height: height, bitsPerComponent: 8, bytesPerRow: CVPixelBufferGetBytesPerRow(buffer),
                space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
              ) else { return }
        count += 1
        drawn += 1
        let w = CGFloat(width), h = CGFloat(height)
        context.setFillColor(bright ? CGColor(gray: 1, alpha: 1) : CGColor(gray: 0, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: w, height: h))
        context.setFillColor(CGColor(red: 0.98, green: 0.55, blue: 0.1, alpha: 1))
        context.fill(CGRect(x: (CGFloat(count % 90) / 90) * (w - w / 16), y: h * 0.06, width: w / 16, height: h * 0.08))
        let side = min(w, h) / 2
        let block = CGRect(x: (w - side) / 2, y: (h - side) / 2, width: side, height: side)
        context.setFillColor(bright ? CGColor(gray: 0, alpha: 1) : CGColor(gray: 1, alpha: 1))
        context.fill(block)
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        NSAttributedString(string: "\(count % 10)", attributes: [
            .font: NSFont.monospacedSystemFont(ofSize: side * 0.5, weight: .bold),
            .foregroundColor: bright ? NSColor.white : NSColor.black, .paragraphStyle: paragraph,
        ]).draw(in: block)
        NSAttributedString(string: "NearRTC synthetic frame \(count)", attributes: [
            .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.gray, .paragraphStyle: paragraph,
        ]).draw(in: CGRect(x: 0, y: h - 30, width: w, height: 20))
        onFrame?(buffer)
    }
}
