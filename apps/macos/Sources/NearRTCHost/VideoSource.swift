import AVFoundation
import CoreVideo
import Foundation
import NearRTCWires

/// Frames decoded from a video file on a timer: a recorded workload (the
/// remote-desktop benchmark's loop, for one) goes through the same encoder,
/// transport and viewer as a captured screen, without Screen Recording and
/// without touching the desktop. The file loops back to its start when it
/// runs out. Frames are pulled one per tick, so a decoder that falls behind
/// shows up as a late frame, never as a burst.
final class VideoSource {
    var onFrame: ((CVPixelBuffer) -> Void)?
    private var timer: DispatchSourceTimer?
    private let queue = DispatchQueue(label: "neartc.video", qos: .userInteractive)
    private let url: URL
    private var reader: AVAssetReader?
    private var output: AVAssetReaderTrackOutput?
    private(set) var drawn = 0
    private(set) var loops = 0
    private(set) var starved = 0

    init(url: URL) throws {
        self.url = url
        guard FileManager.default.fileExists(atPath: url.path) else { throw Failure("no video at \(url.path)") }
        try open()
    }

    func start(fps: Int) {
        let source = DispatchSource.makeTimerSource(queue: queue)
        source.schedule(deadline: .now() + 0.1, repeating: 1.0 / Double(fps), leeway: .milliseconds(2))
        source.setEventHandler { [weak self] in self?.tick() }
        source.resume()
        timer = source
    }

    func stop() {
        timer?.cancel()
        timer = nil
        queue.sync { reader?.cancelReading() }
    }

    func resetCounters() { drawn = 0 }

    var naturalSize: (width: Int, height: Int)? {
        guard let track = output?.track else { return nil }
        let size = track.naturalSize.applying(track.preferredTransform)
        return (Int(abs(size.width)), Int(abs(size.height)))
    }

    private func open() throws {
        let asset = AVURLAsset(url: url)
        let reader = try AVAssetReader(asset: asset)
        guard let track = asset.tracks(withMediaType: .video).first else { throw Failure("no video track in \(url.path)") }
        let output = AVAssetReaderTrackOutput(
            track: track,
            outputSettings: [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]
        )
        output.alwaysCopiesSampleData = false
        guard reader.canAdd(output) else { throw Failure("reader refuses the video output") }
        reader.add(output)
        guard reader.startReading() else { throw Failure("reader would not start: \(String(describing: reader.error))") }
        self.reader = reader
        self.output = output
    }

    private func tick() {
        guard let output else { return }
        if let buffer = next(from: output) {
            drawn += 1
            onFrame?(buffer)
        }
    }

    private func next(from output: AVAssetReaderTrackOutput) -> CVPixelBuffer? {
        if let sample = output.copyNextSampleBuffer(), let buffer = CMSampleBufferGetImageBuffer(sample) {
            return buffer
        }
        // End of the file: start over and take the first frame right away.
        loops += 1
        do {
            try open()
        } catch {
            starved += 1
            return nil
        }
        guard let fresh = self.output, let sample = fresh.copyNextSampleBuffer() else {
            starved += 1
            return nil
        }
        return CMSampleBufferGetImageBuffer(sample)
    }
}
