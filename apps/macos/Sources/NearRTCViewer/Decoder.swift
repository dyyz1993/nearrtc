import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import NearRTCWires
import VideoToolbox

/// H.264 access units (AVCC) from the transport into BGRA frames through a
/// VideoToolbox decompression session. The format description is rebuilt
/// whenever a keyframe carries different SPS/PPS, so the stream alone drives it.
final class H264Decoder {
    /// Called on the decode queue in decode order.
    var onFrame: ((CVPixelBuffer, Bool, Int, Double) -> Void)?
    private(set) var session: VTDecompressionSession?
    private(set) var format: CMVideoFormatDescription?
    private var formatToken = Data()
    private(set) var width = 0
    private(set) var height = 0
    private(set) var hardware = false
    private(set) var rejected = 0
    private(set) var failures = 0
    private var sequence = 0
    let queue = DispatchQueue(label: "neartc.decode", qos: .userInteractive)

    func submit(key: Bool, _ unit: Data) {
        queue.async { [self] in decode(key: key, unit) }
    }

    private func decode(key: Bool, _ unit: Data) {
        if key {
            do {
                _ = try Self.formatDescription(unit)
            } catch {
                if rejected < 3 { log("keyframe without usable SPS/PPS: \(error) — \(unit.prefix(12).map { String(format: "%02x", $0) }.joined())") }
            }
        }
        if key, let (description, token) = try? Self.formatDescription(unit) {
            if token != formatToken {
                formatToken = token
                format = description
                width = Int(CMVideoFormatDescriptionGetDimensions(description).width)
                height = Int(CMVideoFormatDescriptionGetDimensions(description).height)
                session = try? makeSession(description)
                if let session, let hardware = session.hardware {
                    self.hardware = hardware
                }
            }
        }
        guard let session, let format else {
            rejected += 1
            if rejected < 3 { log("rejected frame key=\(key) bytes=\(unit.count)") }
            return
        }
        let count = unit.count
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: count, blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil, offsetToData: 0, dataLength: count, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block
        ) == noErr, let block else { return }
        unit.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            _ = CMBlockBufferReplaceDataBytes(with: bytes.baseAddress!.assumingMemoryBound(to: CChar.self), blockBuffer: block, offsetIntoDestination: 0, dataLength: count)
        }
        sequence += 1
        // No NotSync attachment: a fresh sample buffer is a sync sample, and
        // VideoToolbox starts decoding at it.
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMTime(value: CMTimeValue(sequence), timescale: 90000), decodeTimeStamp: .invalid)
        var sampleBuffer: CMSampleBuffer?
        var size = count
        guard CMSampleBufferCreate(
            allocator: kCFAllocatorDefault, dataBuffer: block, dataReady: true, makeDataReadyCallback: nil, refcon: nil,
            formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else { return }
        let started = monotonic()
        let seq = sequence
        let status = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sampleBuffer, flags: [], infoFlagsOut: nil) {
            [weak self] status, _, imageBuffer, _, _ in
            guard let self else { return }
            guard status == noErr, let imageBuffer else {
                self.failures += 1
                if status != noErr { log("decode status \(status)") }
                return
            }
            self.onFrame?(imageBuffer, key, seq, monotonic() - started)
        }
        if status != noErr {
            failures += 1
            log("decode submit status \(status)")
        }
    }

    private func makeSession(_ description: CMVideoFormatDescription) throws -> VTDecompressionSession {
        var session: VTDecompressionSession?
        let attributes = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            kCVPixelBufferMetalCompatibilityKey as String: true,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        ] as CFDictionary
        let status = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault, formatDescription: description, decoderSpecification: nil,
            imageBufferAttributes: attributes, outputCallback: nil, decompressionSessionOut: &session
        )
        guard status == noErr, let session else { throw Failure("VTDecompressionSessionCreate \(status)") }
        return session
    }

    /// SPS and PPS from the front of a keyframe (4-byte length prefixed NALs),
    /// plus a token that changes when they change.
    nonisolated static func formatDescription(_ unit: Data) throws -> (CMVideoFormatDescription, Data) {
        var sets: [Data] = []
        var offset = unit.startIndex
        while offset + 4 <= unit.endIndex {
            let length = unit[offset ..< offset + 4].reduce(0) { $0 << 8 | Int($1) }
            guard length > 0, offset + 4 + length <= unit.endIndex else { break }
            let nal = unit[offset + 4 ..< offset + 4 + length]
            let type = nal.first.map { $0 & 0x1F } ?? 0
            guard type == 7 || type == 8 else { break }
            sets.append(Data(nal))
            offset += 4 + length
        }
        guard sets.count >= 2 else { throw Failure("keyframe without SPS/PPS") }
        // One contiguous copy so the pointers handed to CoreMedia stay valid
        // for the whole call.
        var blob = Data()
        var offsets: [Int] = []
        for set in sets {
            offsets.append(blob.count)
            blob.append(set)
        }
        var description: CMVideoFormatDescription?
        try blob.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            guard let base = raw.baseAddress else { throw Failure("empty parameter sets") }
            var pointers: [UnsafePointer<UInt8>] = offsets.map { base.advanced(by: $0).assumingMemoryBound(to: UInt8.self) }
            let status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: &pointers,
                parameterSetSizes: sets.map(\.count), nalUnitHeaderLength: 4, formatDescriptionOut: &description
            )
            guard status == noErr, description != nil else { throw Failure("format description \(status)") }
        }
        return (description!, sets.reduce(into: Data()) { $0.append($1) })
    }
}

extension VTDecompressionSession {
    var hardware: Bool? {
        var value: CFBoolean?
        guard VTSessionCopyProperty(self, key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, allocator: nil, valueOut: &value) == noErr else { return nil }
        return value == kCFBooleanTrue
    }
}
