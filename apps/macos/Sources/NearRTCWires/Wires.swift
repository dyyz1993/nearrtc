import Foundation
import QuartzCore

/// Byte layouts shared by the host and the viewer.
public enum Wire {
    /// One access unit to / from the supervisor: `!IB` + bytes, bit 0 of the
    /// flags = keyframe (see `resumption.py --avcc` / `--records`).
    public static func record(key: Bool, _ unit: Data) -> Data {
        var out = Data(capacity: 5 + unit.count)
        var length = UInt32(unit.count).bigEndian
        withUnsafeBytes(of: &length) { out.append(contentsOf: $0) }
        out.append(key ? 1 : 0)
        out.append(unit)
        return out
    }

    /// Parse one record from the head of `data`; nil when incomplete or malformed.
    /// `!IB`: four length bytes, then the flags byte (bit 0 = keyframe), then the unit.
    public static func parseRecord(_ data: Data) -> (key: Bool, unit: Data, size: Int)? {
        guard data.count >= 5 else { return nil }
        let length = data.prefix(4).reduce(0) { $0 << 8 | UInt32($1) }
        guard length > 0, length <= 2 * 1024 * 1024 - 64, data.count >= 5 + Int(length) else { return nil }
        return (data[data.startIndex + 4] & 1 != 0, data.subdata(in: data.startIndex + 5 ..< data.startIndex + 5 + Int(length)), 5 + Int(length))
    }

    public static func keyframeRequest(in line: Substring) -> Bool {
        line.trimmingCharacters(in: .whitespaces) == "K"
    }

    /// `B <kbps>`: the supervisor's rate controller moved the encoder target.
    public static func bitrate(in line: Substring) -> Int? {
        let text = line.trimmingCharacters(in: .whitespaces)
        guard text.hasPrefix("B ") else { return nil }
        return Int(text.dropFirst(2).trimmingCharacters(in: .whitespaces))
    }
}

/// Keyboard / mouse event from the viewer, fixed 32 bytes, host order little-endian:
/// [0] kind 1 move / 2 button / 3 wheel / 4 key, [1] button, [2] down, [3] pad,
/// [4..16) x y dx dy as Float (x, y normalised 0...1), [20] keycode u16, [24] CGEventFlags u32.
public struct InputEvent: Equatable {
    public enum Kind: UInt8 { case move = 1, button = 2, wheel = 3, key = 4 }

    public var kind: Kind
    public var x: Float = 0
    public var y: Float = 0
    public var button: UInt8 = 0
    public var down: UInt8 = 0
    public var dx: Float = 0
    public var dy: Float = 0
    public var keycode: UInt16 = 0
    public var flags: UInt32 = 0

    public init(kind: Kind, x: Float = 0, y: Float = 0, button: UInt8 = 0, down: UInt8 = 0,
                dx: Float = 0, dy: Float = 0, keycode: UInt16 = 0, flags: UInt32 = 0) {
        self.kind = kind
        self.x = x
        self.y = y
        self.button = button
        self.down = down
        self.dx = dx
        self.dy = dy
        self.keycode = keycode
        self.flags = flags
    }

    public static let size = 32

    public func encode() -> Data {
        var out = Data(count: InputEvent.size)
        out[0] = kind.rawValue
        out[1] = button
        out[2] = down
        put(&out, x, at: 4)
        put(&out, y, at: 8)
        put(&out, dx, at: 12)
        put(&out, dy, at: 16)
        put(&out, keycode, at: 20)
        put(&out, flags, at: 24)
        return out
    }

    public init?(_ data: Data) {
        guard data.count >= InputEvent.size, let kind = Kind(rawValue: data[data.startIndex]) else { return nil }
        self.kind = kind
        button = data[data.startIndex + 1]
        down = data[data.startIndex + 2]
        x = get(data, at: 4)
        y = get(data, at: 8)
        dx = get(data, at: 12)
        dy = get(data, at: 16)
        keycode = get(data, at: 20)
        flags = get(data, at: 24)
    }

    private func put<T>(_ data: inout Data, _ value: T, at offset: Int) {
        withUnsafeBytes(of: value) { for (i, byte) in $0.enumerated() { data[offset + i] = byte } }
    }

    private func get<T>(_ data: Data, at offset: Int) -> T {
        data[data.startIndex + offset ..< data.startIndex + offset + MemoryLayout<T>.size].withUnsafeBytes { $0.loadUnaligned(as: T.self) }
    }
}

/// Command line: `--name value` pairs.
public struct Options {
    private var values: [String: String] = [:]
    public var flags: Set<String> = []

    public init(_ arguments: [String]) {
        var index = 0
        while index < arguments.count {
            let argument = arguments[index]
            if argument.hasPrefix("--") {
                let name = String(argument.dropFirst(2))
                if index + 1 < arguments.count, !arguments[index + 1].hasPrefix("--") {
                    values[name] = arguments[index + 1]
                    index += 1
                } else {
                    flags.insert(name)
                }
            }
            index += 1
        }
    }

    public func string(_ name: String) -> String? { values[name] }
    public func int(_ name: String, _ fallback: Int) -> Int { values[name].flatMap(Int.init) ?? fallback }
    public func float(_ name: String, _ fallback: Float) -> Float { values[name].flatMap(Float.init) ?? fallback }
    public func required(_ name: String) throws -> String {
        guard let value = values[name] else { throw Failure("missing --\(name)") }
        return value
    }
}

public struct Failure: Error, CustomStringConvertible {
    public let description: String
    public init(_ text: String) { description = text }
}

/// `ip:port` split with a port check.
public func splitAddress(_ text: String) throws -> (String, UInt16) {
    let parts = text.split(separator: ":", omittingEmptySubsequences: false)
    guard parts.count == 2, let port = UInt16(parts[1]) else { throw Failure("address must be ip:port, got \(text)") }
    return (String(parts[0]), port)
}

/// Every log line goes to stderr and, once opened, to a file too: a process
/// started through LaunchServices (`open -a`) has no terminal to write to.
public enum LogSink {
    fileprivate static var handle: FileHandle?

    public static func open(_ path: String) {
        guard handle == nil else { return }
        FileManager.default.createFile(atPath: path, contents: nil)
        handle = try? FileHandle(forWritingTo: URL(fileURLWithPath: path))
        handle?.seekToEndOfFile()
    }
}

public func log(_ text: String) {
    let line = Data((text + "\n").utf8)
    FileHandle.standardError.write(line)
    LogSink.handle?.write(line)
}

/// Seconds on Core Animation's media clock: the time base Metal reports
/// `presentedTime` in, so send-to-present differences need no clock fitting.
/// (`ProcessInfo.systemUptime` is a different clock: on the lab Mac it ran
/// 21 hours ahead of `presentedTime`.)
public func monotonic() -> Double { CACurrentMediaTime() }
