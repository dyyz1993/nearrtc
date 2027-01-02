import AVFoundation
import CoreMedia
import Foundation
import NearRTCWires
import ScreenCaptureKit
import VideoToolbox

/// ScreenCaptureKit frames (or a synthetic source) straight into a VideoToolbox
/// H.264 session. Every encoded access unit leaves as AVCC bytes (4-byte length
/// prefixes) with its keyframe bit; keyframes carry SPS/PPS in front so the viewer
/// can build a format description from the stream alone.
final class CaptureEncoder: NSObject, SCStreamOutput, SCStreamDelegate {
    /// (access unit, keyframe) on the encode queue, in capture order.
    var onFrame: ((Data, Bool) -> Void)?
    /// Set by the transport; the next frame is forced to be an IDR.
    var forceKeyframe = false
    /// Keyframes (forced or periodic) at most this far apart: a receiver under
    /// loss asks again and again, and a storm of IDRs is itself congestion.
    var minKeyframeInterval = 0.5
    /// Instantaneous rate cap as a multiple of the target over one second
    /// (VideoToolbox DataRateLimits); 0 leaves it to the encoder. AverageBitRate
    /// alone lets the encoder spend a static desktop's savings on one huge IDR.
    var rateLimit = 0.0
    /// The target the encoder was last given, in kbit/s.
    private(set) var targetKbps = 0
    /// Bytes of the largest access unit / of all keyframes since the last reset.
    private(set) var maxUnit = 0
    private(set) var keyBytes = 0
    private var lastKeyframeAt = -1.0
    /// Every picture goes to the encoder twice, the second half a frame later (see `submit`).
    var duplicateFrames = false
    private var fps = 0
    private(set) var width = 0
    private(set) var height = 0
    private(set) var hardware = false
    /// Windows of this application name are left out of the capture, so a
    /// viewer on the same machine does not feed the stream back into itself.
    var excludeApp: String?
    /// Drawn frames instead of the screen when started with `startSynthetic`.
    private(set) var synthetic: SyntheticSource?
    private(set) var video: VideoSource?
    /// Rebuild the capture stream when the frames it delivers run more than
    /// `captureLagLimit` behind the screen for two seconds running.
    var captureWatchdog = false
    var captureLagLimit = 0.4
    /// Diagnostics: the probe view's state after each click (count, grey level, time).
    var probeState: (() -> (count: Int, level: Double, toggle: Double)?)?
    /// Worst encode latency of the current stats interval, in ms.
    private var encodeMs = 0.0
    private var submittedAt: [Int64: Double] = [:]
    /// With the synthetic source: the click's wait for the frame that carries
    /// it, by frame number, and what the flips of the interval cost the host.
    private var flipWaits: [Int64: Double] = [:]
    private var flipTotal = 0.0
    private var flipCount = 0
    private(set) var rebuilds = 0
    private var lags: [(Double, Double)] = []
    private var lagSecond = 0.0
    private var slowSeconds = 0
    private var rebuilding = false
    private var capturedLevel: Double?
    private let statsLock = NSLock()

    private var session: VTCompressionSession?
    private var stream: SCStream?
    private var display: SCDisplay?
    private var excluded: [SCWindow] = []
    private var configuration: SCStreamConfiguration?
    private let queue = DispatchQueue(label: "neartc.capture", qos: .userInteractive)
    private var pending = 0
    private(set) var skipped = 0
    /// Frames the encoder itself threw away to keep up (`frameDropped`).
    private(set) var encoderDrops = 0
    /// Encode callbacks that came back without a frame.
    private(set) var silent = 0
    private var sequence: Int64 = 0
    private var lumaChecked = false

    /// The screen, scaled to `wanted` pixels wide.
    func startCapture(width wanted: Int, fps: Int, kbps: Int) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let display = content.displays.first else { throw Failure("no display to capture") }
        self.display = display
        let height = wanted * display.height / display.width
        try prepare(width: wanted, height: height, fps: fps, kbps: kbps)
        let configuration = SCStreamConfiguration()
        configuration.width = wanted
        configuration.height = height
        configuration.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
        configuration.queueDepth = 3
        configuration.showsCursor = true
        configuration.pixelFormat = kCVPixelFormatType_32BGRA
        configuration.capturesAudio = false
        self.configuration = configuration
        excluded = Self.excluded(content, app: excludeApp)
        try await startStream()
        log("capture \(wanted)x\(height) \(fps) fps target \(kbps) kbps encoder=\(hardware ? "hardware" : "software")")
    }

    private func startStream() async throws {
        guard let display, let configuration else { throw Failure("capture not prepared") }
        let filter = SCContentFilter(display: display, excludingWindows: excluded)
        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
        self.stream = stream
    }

    /// A capture that fell minutes behind the screen never catches up on its
    /// own (seen as picture a constant ~2 s late at every frame rate): the
    /// stream has to be built again. The encoder session stays, so the viewer
    /// only needs the keyframe asked for below.
    private func rebuildStream() {
        guard captureWatchdog, !rebuilding else { return }
        rebuilding = true
        let old = stream
        Task {
            let started = monotonic()
            try? await old?.stopCapture()
            clearLags()
            do {
                try await startStream()
                let count = noteRebuild()
                forceKeyframe = true
                log(String(format: "capture-rebuild {\"n\":%d,\"ms\":%.0f,\"t\":%.3f}", count, (monotonic() - started) * 1000, monotonic()))
            } catch {
                log("capture-rebuild failed: \(error.localizedDescription)")
            }
            rebuilding = false
        }
    }

    /// No permissions needed: the same encoder fed by drawn frames.
    func startSynthetic(width: Int, height: Int, fps: Int, kbps: Int) throws {
        try prepare(width: width, height: height, fps: fps, kbps: kbps)
        let source = try SyntheticSource(width: width, height: height)
        source.onFrame = { [weak self] buffer in self?.submit(buffer, time: CMTime(seconds: monotonic(), preferredTimescale: 1_000_000_000)) }
        source.start(fps: fps)
        synthetic = source
        log("synthetic \(width)x\(height) \(fps) fps target \(kbps) kbps encoder=\(hardware ? "hardware" : "software")")
    }

    /// No permissions needed either: the same encoder fed by a video file.
    func startVideo(url: URL, fps: Int, kbps: Int) throws {
        let source = try VideoSource(url: url)
        guard let size = source.naturalSize else { throw Failure("video has no size") }
        try prepare(width: size.width, height: size.height, fps: fps, kbps: kbps)
        source.onFrame = { [weak self] buffer in self?.submit(buffer, time: CMTime(seconds: monotonic(), preferredTimescale: 1_000_000_000)) }
        source.start(fps: fps)
        video = source
        log("video \(size.width)x\(size.height) \(fps) fps target \(kbps) kbps encoder=\(hardware ? "hardware" : "software") \(url.path)")
    }

    /// Per-interval counters for `host-stats`.
    func resetCounters() {
        skipped = 0
        encoderDrops = 0
        silent = 0
        maxUnit = 0
        keyBytes = 0
        statsLock.lock()
        encodeMs = 0
        flipTotal = 0
        flipCount = 0
        statsLock.unlock()
    }

    /// Mean of the interval's clicks from the click call to the encoder
    /// handing back the frame that carries it, in ms; -1 without a click.
    var flipLatencyMs: Double {
        statsLock.lock()
        defer { statsLock.unlock() }
        return flipCount > 0 ? flipTotal / Double(flipCount) : -1
    }

    private func clearLags() {
        statsLock.lock()
        lags.removeAll()
        slowSeconds = 0
        statsLock.unlock()
    }

    private func noteRebuild() -> Int {
        statsLock.lock()
        defer { statsLock.unlock() }
        rebuilds += 1
        return rebuilds
    }

    /// The worst encode latency (submit to callback) since the last reset, in ms.
    var encodeLatencyMs: Double {
        statsLock.lock()
        defer { statsLock.unlock() }
        return encodeMs
    }

    /// Diagnostics, from the capture queue: the frame's age against the screen
    /// clock, the probe block as captured, and the watchdog.
    private func observe(_ buffer: CVPixelBuffer, _ pts: CMTime) {
        let now = monotonic()
        let lag = now - CMTimeGetSeconds(pts)
        let state = probeState?()
        if state != nil {
            // The probe surround as this frame shows it: a click's grey first
            // appearing dates it on the screen clock against the click call.
            let width = CVPixelBufferGetWidth(buffer), height = CVPixelBufferGetHeight(buffer)
            let short = min(width, height)
            let level = Self.luma(buffer, at: (width / 2 + short / 8, height / 2 + short / 8))
            statsLock.lock()
            if capturedLevel == nil || abs(level - (capturedLevel ?? 0)) > 0.03 {
                capturedLevel = level
                if let (count, wanted, toggle) = state, abs(level - wanted) < 0.03 {
                    log(String(format: "capture-flip {\"n\":%d,\"pts_after_toggle_ms\":%.0f,\"lag_ms\":%.0f,\"t\":%.3f}", count, (CMTimeGetSeconds(pts) - toggle) * 1000, lag * 1000, now))
                }
            }
            statsLock.unlock()
        }
        statsLock.lock()
        lags.append((now, lag))
        lags.removeAll { $0.0 < now - 2.0 }
        // Once a second: the median age of the last two seconds of frames.
        var rebuild = false
        if now - lagSecond >= 1.0 {
            lagSecond = now
            let sorted = lags.map(\.1).sorted()
            let median = sorted.isEmpty ? 0 : sorted[sorted.count / 2]
            log(String(format: "capture-lag {\"median_ms\":%.0f,\"max_ms\":%.0f,\"n\":%d,\"t\":%.3f}", median * 1000, (sorted.last ?? 0) * 1000, sorted.count, now))
            slowSeconds = median > captureLagLimit ? slowSeconds + 1 : 0
            rebuild = slowSeconds >= 2
        }
        statsLock.unlock()
        if rebuild { rebuildStream() }
    }

    func stop() {
        synthetic?.stop()
        video?.stop()
        if let stream { Task { try? await stream.stopCapture() } }
    }

    /// Call every few seconds: windows of the excluded app come and go.
    func refilter() async {
        guard let stream, let display, let excludeApp else { return }
        let started = monotonic()
        guard let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false) else { return }
        let windows = Self.excluded(content, app: excludeApp)
        let changed = windows.map(\.windowID) != excluded.map(\.windowID)
        if changed {
            excluded = windows
            try? await stream.updateContentFilter(SCContentFilter(display: display, excludingWindows: windows))
        }
        log(String(format: "refilter {\"ms\":%.0f,\"changed\":%@,\"t\":%.3f}", (monotonic() - started) * 1000, changed ? "true" : "false", monotonic()))
    }

    nonisolated static func excluded(_ content: SCShareableContent, app: String?) -> [SCWindow] {
        guard let app else { return [] }
        return content.windows.filter { $0.owningApplication?.applicationName == app }
    }

    private func prepare(width: Int, height: Int, fps: Int, kbps: Int) throws {
        self.width = width
        self.height = height
        self.fps = fps
        var session: VTCompressionSession?
        let attributes = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA] as CFDictionary
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault, width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264, encoderSpecification: nil, imageBufferAttributes: attributes,
            compressedDataAllocator: kCFAllocatorDefault, outputCallback: nil, refcon: nil, compressionSessionOut: &session
        )
        try check(status, "create \(width)x\(height)")
        guard let session else { throw Failure("no compression session") }
        try set(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        try set(session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel)
        try set(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse)
        try applyRate(session, kbps: kbps)
        // A keyframe every two seconds as in the lab bench: a viewer that
        // pairs late, or loses one, never waits longer than that.
        try set(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, kCFNumberInt(fps * 2))
        // Not every encoder takes this one (the macOS 26 hardware encoder
        // answers -12900); it only bounds latency, so a refusal is logged.
        let delay = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: kCFNumberInt(1))
        if delay != noErr { log("encoder ignores MaxFrameDelayCount (\(delay))") }
        var hardware: CFBoolean?
        if VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, allocator: nil, valueOut: &hardware) == noErr {
            self.hardware = (hardware == kCFBooleanTrue)
        }
        var encoder: CFString?
        if VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_EncoderID, allocator: nil, valueOut: &encoder) == noErr {
            log("encoder \(encoder.map { String($0) } ?? "?") hardware=\(hardware == kCFBooleanTrue)")
        }
        try check(VTCompressionSessionPrepareToEncodeFrames(session), "prepare to encode")
        self.session = session
    }

    private func set(_ session: VTCompressionSession, _ key: CFString, _ value: CFTypeRef) throws {
        try check(VTSessionSetProperty(session, key: key, value: value), "set \(key)")
    }

    /// Average rate over a second or so, and (with `rateLimit`) the most the
    /// encoder may spend in any one second: the average alone lets it bank a
    /// still desktop's savings into one huge IDR.
    private func applyRate(_ session: VTCompressionSession, kbps: Int) throws {
        try set(session, kVTCompressionPropertyKey_AverageBitRate, kCFNumberInt(kbps * 1000))
        if rateLimit > 0 {
            let limits = [NSNumber(value: Double(kbps) * 1000 * rateLimit / 8), NSNumber(value: 1.0)] as CFArray
            let status = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits)
            if status != noErr { log("encoder refuses DataRateLimits (\(status))") }
        }
        targetKbps = kbps
    }

    /// A new target from the transport's rate controller; it applies to the
    /// frames encoded from here on.
    func setBitrate(_ kbps: Int) {
        guard kbps > 0, kbps != targetKbps, let session else { return }
        do {
            try applyRate(session, kbps: kbps)
            log("bitrate \(kbps) kbps")
        } catch {
            log("bitrate \(kbps) refused: \(error.localizedDescription)")
        }
    }

    private func kCFNumberInt(_ value: Int) -> CFNumber { NSNumber(value: value) }

    private func check(_ status: OSStatus, _ what: String) throws {
        guard status != noErr else { return }
        throw Failure("VideoToolbox \(status) at \(what)")
    }

    // MARK: frames

    /// One BGRA frame in, one access unit out through `onFrame` (encode queue).
    /// With `duplicateFrames` the same picture goes in again half a frame
    /// later: nearly free to encode (every block is skipped), and a decoder
    /// that only emits a frame once the next one is in — Qualcomm's does,
    /// whatever its switches say — emits the real one a frame interval sooner.
    func submit(_ pixelBuffer: CVPixelBuffer, time: CMTime) {
        guard let session else { return }
        // Never let the encoder queue grow: if two frames are still being
        // encoded, this one is already stale for a live desktop.
        guard pending < (duplicateFrames ? 4 : 2) else {
            skipped += 1
            return
        }
        if !lumaChecked {
            // A capture that is not allowed can deliver frames that are all
            // black; that is not a working capture, so say so once.
            lumaChecked = true
            log("capture-luma \(String(format: "%.3f", Self.averageLuma(pixelBuffer)))")
        }
        if probeState != nil { observe(pixelBuffer, time) }
        let now = monotonic()
        let key = forceKeyframe && (lastKeyframeAt < 0 || now - lastKeyframeAt >= minKeyframeInterval)
        if key {
            forceKeyframe = false
            lastKeyframeAt = now
        }
        let flipWait = synthetic?.flipWaitMs ?? -1
        encode(session, pixelBuffer, time: time, key: key, now: now, flipWaitMs: flipWait)
        if duplicateFrames {
            encode(session, pixelBuffer, time: time + CMTime(value: 1, timescale: CMTimeScale(max(1, fps * 2))), key: false, now: now)
        }
    }

    private func encode(_ session: VTCompressionSession, _ pixelBuffer: CVPixelBuffer, time: CMTime, key: Bool, now: Double, flipWaitMs: Double = -1) {
        pending += 1
        sequence += 1
        let number = sequence
        statsLock.lock()
        submittedAt[number] = now
        if flipWaitMs >= 0 { flipWaits[number] = flipWaitMs }
        statsLock.unlock()
        let properties = key ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
        let status = VTCompressionSessionEncodeFrame(
            session, imageBuffer: pixelBuffer, presentationTimeStamp: time,
            duration: .invalid, frameProperties: properties, infoFlagsOut: nil
        ) { [weak self] status, flags, sampleBuffer in
                guard let self else { return }
                defer { self.pending -= 1 }
                let done = monotonic()
                var flipWait = -1.0
                self.statsLock.lock()
                if let at = self.submittedAt.removeValue(forKey: number) {
                    self.encodeMs = max(self.encodeMs, (done - at) * 1000)
                }
                flipWait = self.flipWaits.removeValue(forKey: number) ?? -1
                self.statsLock.unlock()
                if status != noErr {
                    log("encode status \(status)")
                    return
                }
                if flags.contains(.frameDropped) { self.encoderDrops += 1 }
                guard let sampleBuffer, let (unit, key) = Self.accessUnit(sampleBuffer) else {
                    self.silent += 1
                    return
                }
                if flipWait >= 0 {
                    // The host's whole share of a click: waiting for the frame
                    // that carries it, then the encoder. The viewer's number
                    // adds the transport and its own decoding and screen.
                    let encoded = (done - now) * 1000
                    log(String(format: "synthetic-flip {\"click_to_draw_ms\":%.1f,\"draw_to_encoded_ms\":%.1f,\"click_to_encoded_ms\":%.1f,\"t\":%.3f}", flipWait, encoded, flipWait + encoded, done))
                    self.statsLock.lock()
                    self.flipTotal += flipWait + encoded
                    self.flipCount += 1
                    self.statsLock.unlock()
                }
                if key {
                    self.lastKeyframeAt = monotonic()
                    self.keyBytes += unit.count
                }
                self.maxUnit = max(self.maxUnit, unit.count)
                self.onFrame?(unit, key)
            }
        if status != noErr {
            pending -= 1
            log("encode submit status \(status)")
        }
    }

    /// The B, G, R mean of one pixel: 0 is black, 1 is white.
    nonisolated static func luma(_ buffer: CVPixelBuffer, at point: (x: Int, y: Int)) -> Double {
        guard CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess else { return -1 }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) else { return -1 }
        let pixels = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0) / 4
        let width = CVPixelBufferGetWidthOfPlane(buffer, 0), height = CVPixelBufferGetHeightOfPlane(buffer, 0)
        let x = min(max(0, point.x), width - 1), y = min(max(0, point.y), height - 1)
        let bytes = base.assumingMemoryBound(to: UInt8.self)
        let offset = (y * pixels + x) * 4
        return Double(Int(bytes[offset]) + Int(bytes[offset + 1]) + Int(bytes[offset + 2])) / 765.0
    }

    /// Mean of the B, G, R bytes over a sparse grid: 0 is black, 1 is white.
    nonisolated static func averageLuma(_ buffer: CVPixelBuffer) -> Double {
        guard CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess else { return -1 }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) else { return -1 }
        let width = CVPixelBufferGetWidthOfPlane(buffer, 0), height = CVPixelBufferGetHeightOfPlane(buffer, 0)
        let pixels = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0) / 4
        let bytes = base.assumingMemoryBound(to: UInt8.self)
        var total = 0.0
        var count = 0
        for y in stride(from: 0, to: height, by: max(1, height / 60)) {
            for x in stride(from: 0, to: width, by: max(1, width / 60)) {
                let offset = y * pixels * 4 + x * 4
                let blue = Double(bytes[offset]), green = Double(bytes[offset + 1]), red = Double(bytes[offset + 2])
                total += (blue + green + red) / 765.0
                count += 1
            }
        }
        return count > 0 ? total / Double(count) : -1
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        submit(pixelBuffer, time: CMSampleBufferGetPresentationTimeStamp(sampleBuffer))
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        log("capture stopped: \(error.localizedDescription)")
    }

    /// The compressed bytes, with SPS and PPS (4-byte length prefixed) in
    /// front of every keyframe so the stream is self-describing.
    nonisolated static func accessUnit(_ sampleBuffer: CMSampleBuffer) -> (Data, Bool)? {
        guard let description = CMSampleBufferGetFormatDescription(sampleBuffer),
              let block = CMSampleBufferGetDataBuffer(sampleBuffer) else { return nil }
        var length = 0
        var pointer: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &length, dataPointerOut: &pointer) == noErr,
              let pointer, length > 0 else { return nil }
        var key = true
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
           let notSync = attachments.first?[kCMSampleAttachmentKey_NotSync] as? Bool {
            key = !notSync
        }
        var unit = Data(bytes: pointer, count: length)
        if key, let sets = parameterSets(description) {
            unit = sets + unit
        }
        return (unit, key)
    }

    nonisolated private static func parameterSets(_ description: CMVideoFormatDescription) -> Data? {
        var out = Data()
        for index in 0 ... 1 {
            var pointer: UnsafePointer<UInt8>?
            var size = 0
            var count = 0
            var headerLength: Int32 = 0
            let status = withUnsafeMutablePointer(to: &headerLength) { header in
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    description, parameterSetIndex: index, parameterSetPointerOut: &pointer, parameterSetSizeOut: &size,
                    parameterSetCountOut: &count, nalUnitHeaderLengthOut: header
                )
            }
            guard status == noErr, let pointer, size > 0, headerLength == 4 else { return nil }
            var length = UInt32(size).bigEndian
            withUnsafeBytes(of: &length) { out.append(contentsOf: $0) }
            out.append(pointer, count: size)
            if index + 1 >= count { break }
        }
        return out.isEmpty ? nil : out
    }
}
