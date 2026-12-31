import AVFoundation
import CoreMedia
import Foundation
import ScreenCaptureKit
import VideoToolbox

/// ScreenCaptureKit frames straight into a VideoToolbox H.264 session. Every
/// encoded access unit leaves as AVCC bytes (4-byte length prefixes) with its
/// keyframe bit; keyframes carry SPS/PPS in front so the viewer can build a
/// format description from the stream alone.
final class CaptureEncoder: NSObject, SCStreamOutput, SCStreamDelegate {
    /// (access unit, keyframe) on the encode queue, in capture order.
    var onFrame: ((Data, Bool) -> Void)?
    /// Set by the transport; the next frame is forced to be an IDR.
    var forceKeyframe = false
    private(set) var width = 0
    private(set) var height = 0
    private(set) var hardware = false
    /// Windows of this application name are left out of the capture, so a
    /// viewer on the same machine does not feed the stream back into itself.
    var excludeApp: String?

    private var session: VTCompressionSession?
    private var stream: SCStream?
    private var display: SCDisplay?
    private var excluded: [SCWindow] = []
    private let queue = DispatchQueue(label: "neartc.capture", qos: .userInteractive)
    private var pending = 0
    private var sequence: Int64 = 0

    func start(width wanted: Int, fps: Int, kbps: Int) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let display = content.displays.first else { throw Failure("no display to capture") }
        self.display = display
        let height = wanted * display.height / display.width
        self.width = wanted
        self.height = height
        let configuration = SCStreamConfiguration()
        configuration.width = wanted
        configuration.height = height
        configuration.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
        configuration.queueDepth = 3
        configuration.showsCursor = true
        configuration.pixelFormat = kCVPixelFormatType_32BGRA
        configuration.capturesAudio = false
        excluded = Self.excluded(content, app: excludeApp)
        let filter = SCContentFilter(display: display, excludingWindows: excluded)
        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
        self.stream = stream
        try makeSession(kbps: kbps)
        log("capture \(wanted)x\(height) \(fps) fps target \(kbps) kbps encoder=\(hardware ? "hardware" : "software")")
    }

    /// Call every few seconds: windows of the excluded app come and go.
    func refilter() async {
        guard let stream, let display, let excludeApp,
              let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false) else { return }
        let windows = Self.excluded(content, app: excludeApp)
        guard windows.map(\.windowID) != excluded.map(\.windowID) else { return }
        excluded = windows
        try? await stream.updateContentFilter(SCContentFilter(display: display, excludingWindows: windows))
    }

    nonisolated static func excluded(_ content: SCShareableContent, app: String?) -> [SCWindow] {
        guard let app else { return [] }
        return content.windows.filter { $0.owningApplication?.applicationName == app }
    }

    private func makeSession(kbps: Int) throws {
        var session: VTCompressionSession?
        let attributes = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA] as CFDictionary
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault, width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264, encoderSpecification: nil, imageBufferAttributes: attributes,
            compressedDataAllocator: kCFAllocatorDefault, outputCallback: nil, refcon: nil, compressionSessionOut: &session
        )
        try check(status)
        guard let session else { throw Failure("no compression session") }
        try set(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        try set(session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel)
        try set(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse)
        try set(session, kVTCompressionPropertyKey_AverageBitRate, kCFNumberInt(kbps * 1000))
        try set(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, kCFNumberInt(0))
        try set(session, kVTCompressionPropertyKey_MaxFrameDelayCount, kCFNumberInt(1))
        var hardware: CFBoolean?
        if VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, allocator: nil, valueOut: &hardware) == noErr {
            self.hardware = (hardware == kCFBooleanTrue)
        }
        try check(VTCompressionSessionPrepareToEncodeFrames(session))
        self.session = session
    }

    private func set(_ session: VTCompressionSession, _ key: CFString, _ value: CFTypeRef) throws {
        try check(VTSessionSetProperty(session, key: key, value: value))
    }

    private func kCFNumberInt(_ value: Int) -> CFNumber { NSNumber(value: value) }

    private func check(_ status: OSStatus) throws {
        guard status != noErr else { return }
        throw Failure("VideoToolbox status \(status)")
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, let session, let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        // Never let the encoder queue grow: if two frames are still being
        // encoded, this one is already stale for a live desktop.
        guard pending < 2 else { return }
        let key = forceKeyframe
        forceKeyframe = false
        pending += 1
        sequence += 1
        let properties = key ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
        let status = VTCompressionSessionEncodeFrame(
            session, imageBuffer: pixelBuffer, presentationTimeStamp: CMSampleBufferGetPresentationTimeStamp(sampleBuffer),
            duration: .invalid, frameProperties: properties, infoFlagsOut: nil
        ) { [weak self] status, _, sampleBuffer in
                guard let self else { return }
                defer { self.pending -= 1 }
                if status != noErr {
                    log("encode status \(status)")
                    return
                }
                if let sampleBuffer, let (unit, key) = Self.accessUnit(sampleBuffer) {
                    self.onFrame?(unit, key)
                }
            }
        if status != noErr {
            pending -= 1
            log("encode submit status \(status)")
        }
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
