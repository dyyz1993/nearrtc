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
    private var clickAt = -1.0
    /// The click's wait for the frame that carries it, in ms, set by `tick()`
    /// for the frame about to go out; -1 when that frame carries no click.
    private(set) var flipWaitMs = -1.0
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
        renderText()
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
        queue.async { [self] in
            clickAt = monotonic()
            bright.toggle()
        }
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
        // The digit goes in the block in the block's opposite colour: digits 0–9 on white, then 0–9 on black.
        let digit = Int(count % 10)
        if let glyph = digits[(bright ? 10 : 0) + digit] { context.draw(glyph, in: block) }
        if let caption { context.draw(caption, in: CGRect(x: 0, y: h - 30, width: w, height: 20)) }
        flipWaitMs = clickAt < 0 ? -1 : (monotonic() - clickAt) * 1000
        clickAt = -1
        onFrame?(buffer)
    }

    // AppKit's string drawing is for the main thread. Off it (the timer's
    // queue) CoreText now and then died on a nil colour — an uncaught
    // NSInvalidArgumentException, the host gone mid-run, three of four runs at
    // 120 encodes a second — so both texts are drawn once, here on the main
    // thread at start, and kept as images.
    private var digits: [CGImage?] = []
    private var caption: CGImage?

    private func renderText() {
        let w = CGFloat(width), h = CGFloat(height)
        let side = min(w, h) / 2
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        func ink(_ white: Bool) -> NSColor { NSColor(srgbRed: white ? 1 : 0, green: white ? 1 : 0, blue: white ? 1 : 0, alpha: 1) }
        func image(_ width: Int, _ height: Int, _ text: NSAttributedString, in rect: CGRect) -> CGImage? {
            guard let context = CGContext(
                data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                space: CGColorSpace(name: CGColorSpace.sRGB)!,
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
            ) else { return nil }
            let saved = NSGraphicsContext.current
            NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
            text.draw(in: rect)
            NSGraphicsContext.current = saved
            return context.makeImage()
        }
        let blockSize = Int(side)
        let block = CGRect(x: 0, y: 0, width: side, height: side)
        digits = [false, true].flatMap { bright in
            (0...9).map { digit in
                image(blockSize, blockSize, NSAttributedString(string: "\(digit)", attributes: [
                    .font: NSFont.monospacedSystemFont(ofSize: side * 0.5, weight: .bold),
                    .foregroundColor: ink(bright), .paragraphStyle: paragraph,
                ]), in: block)
            }
        }
        caption = image(width, 20, NSAttributedString(string: "NearRTC synthetic source", attributes: [
            .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor(srgbRed: 0.5, green: 0.5, blue: 0.5, alpha: 1), .paragraphStyle: paragraph,
        ]), in: CGRect(x: 0, y: 0, width: w, height: 20))
    }
}
