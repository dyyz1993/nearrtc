import AppKit
import CoreVideo
import Foundation
import Metal
import NearRTCWires
import QuartzCore

/// Draws decoded BGRA frames with a letterboxed full-screen triangle through a
/// CAMetalLayer, reports the real on-screen present time of each frame, and
/// turns mouse / keyboard events into InputEvents for the host.
final class FrameView: NSView {
    private let device: MTLDevice
    private let commands: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState
    private var sampler: MTLSamplerState
    private var cache: CVMetalTextureCache?
    private let metal: CAMetalLayer
    private let renderQueue = DispatchQueue(label: "neartc.render", qos: .userInteractive)
    private var latest: (CVPixelBuffer, Int, Double)?
    private var busy = false
    /// Sequence of the frame waiting for its present; nil when none is.
    private var inflight: Int?
    private var frameSize = CGSize.zero

    var onPresented: ((Int, Double, Double) -> Void)?
    var onBeforePresent: ((CVPixelBuffer, Int) -> Void)?
    var onInput: ((InputEvent) -> Void)?
    private(set) var presented = 0
    private(set) var dropped = 0
    /// Frames whose present never came (window hidden or occluded): the flow
    /// continues after `presentTimeout` so one lost present cannot stall it.
    private(set) var unpresented = 0
    private(set) var noDrawable = 0
    var presentTimeout: Double = 0.15

    init(device: MTLDevice) throws {
        self.device = device
        guard let commands = device.makeCommandQueue() else { throw Failure("no Metal command queue") }
        self.commands = commands
        let source = """
        #include <metal_stdlib>
        using namespace metal;
        struct V { float4 pos [[position]]; float2 uv; };
        vertex V vs(uint id [[vertex_id]]) {
            float2 p[3] = { float2(-1, -1), float2(3, -1), float2(-1, 3) };
            V v; v.pos = float4(p[id], 0, 1); v.uv = float2((p[id].x + 1) * 0.5, 1 - (p[id].y + 1) * 0.5);
            return v;
        }
        fragment float4 fs(V v [[stage_in]], texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) {
            return t.sample(s, v.uv);
        }
        """
        let library = try device.makeLibrary(source: source, options: nil)
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = library.makeFunction(name: "vs")
        descriptor.fragmentFunction = library.makeFunction(name: "fs")
        descriptor.colorAttachments[0].pixelFormat = .bgra8Unorm
        pipeline = try device.makeRenderPipelineState(descriptor: descriptor)
        let samplerDescriptor = MTLSamplerDescriptor()
        samplerDescriptor.minFilter = .linear
        samplerDescriptor.magFilter = .linear
        sampler = device.makeSamplerState(descriptor: samplerDescriptor)!
        metal = CAMetalLayer()
        super.init(frame: NSRect(x: 0, y: 0, width: 1280, height: 720))
        var created: CVMetalTextureCache?
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &created)
        cache = created
        metal.device = device
        metal.pixelFormat = .bgra8Unorm
        metal.isOpaque = true
        metal.contentsScale = 2
        metal.displaySyncEnabled = true
        wantsLayer = true
        layer = metal
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }

    /// Decode queue: show the newest frame, drop anything it replaces.
    func enqueue(_ buffer: CVPixelBuffer, sequence: Int, arrived: Double) {
        renderQueue.async { [self] in
            if busy {
                latest = (buffer, sequence, arrived)
                dropped += 1
                return
            }
            render(buffer, sequence: sequence, arrived: arrived)
        }
    }

    /// Called on renderQueue when the present of `sequence` is given up on.
    private func finish(sequence: Int, presentedAt: Double?, arrived: Double) {
        guard inflight == sequence else { return }
        inflight = nil
        busy = false
        if let presentedAt {
            presented += 1
            onPresented?(sequence, presentedAt, arrived)
        } else {
            unpresented += 1
        }
        if let next = latest {
            latest = nil
            render(next.0, sequence: next.1, arrived: next.2)
        }
    }

    private func render(_ buffer: CVPixelBuffer, sequence: Int, arrived: Double) {
        busy = true
        onBeforePresent?(buffer, sequence)
        frameSize = CGSize(width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer))
        CATransaction.begin()
        metal.drawableSize = CGSize(width: bounds.width * 2, height: bounds.height * 2)
        CATransaction.commit()
        guard let drawable = metal.nextDrawable() else {
            noDrawable += 1
            busy = false
            return
        }
        inflight = sequence
        var texture: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache!, buffer, nil, .bgra8Unorm, Int(frameSize.width), Int(frameSize.height), 0, &texture
        )
        if let texture, let source = CVMetalTextureGetTexture(texture), let command = commands.makeCommandBuffer() {
            // Letterbox: the frame's aspect decides the viewport inside the drawable.
            let size = Double(drawable.texture.width) / Double(drawable.texture.height)
            let aspect = frameSize.width / frameSize.height
            var width = Double(drawable.texture.width)
            var height = Double(drawable.texture.height)
            if aspect > size { height = width / aspect } else { width = height * aspect }
            let viewport = MTLViewport(originX: (Double(drawable.texture.width) - width) / 2, originY: (Double(drawable.texture.height) - height) / 2,
                                       width: width, height: height, znear: 0, zfar: 1)
            let pass = MTLRenderPassDescriptor()
            pass.colorAttachments[0].texture = drawable.texture
            pass.colorAttachments[0].loadAction = .clear
            pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
            if let encoder = command.makeRenderCommandEncoder(descriptor: pass) {
                encoder.setRenderPipelineState(pipeline)
                encoder.setFragmentTexture(source, index: 0)
                encoder.setFragmentSamplerState(sampler, index: 0)
                encoder.setViewport(viewport)
                encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
                encoder.endEncoding()
            }
            command.commit()
        }
        drawable.addPresentedHandler { [weak self] drawable in
            guard let self else { return }
            self.renderQueue.async { self.finish(sequence: sequence, presentedAt: drawable.presentedTime, arrived: arrived) }
        }
        drawable.present()
        renderQueue.asyncAfter(deadline: .now() + presentTimeout) { [weak self] in
            self?.finish(sequence: sequence, presentedAt: nil, arrived: arrived)
        }
    }

    // MARK: Input

    private func normalised(_ event: NSEvent) -> (Float, Float) {
        let point = convert(event.locationInWindow, from: nil)
        let aspect = frameSize.width / max(frameSize.height, 1)
        var width = bounds.width
        var height = bounds.height
        if aspect > 0 {
            if aspect > width / height { height = width / aspect } else { width = height * aspect }
        }
        let x = (point.x - (bounds.width - width) / 2) / max(width, 1)
        let y = (point.y - (bounds.height - height) / 2) / max(height, 1)
        return (Float(min(max(x, 0), 1)), Float(min(max(1 - y, 0), 1)))
    }

    override func mouseMoved(with event: NSEvent) {
        let (x, y) = normalised(event)
        onInput?(InputEvent(kind: .move, x: x, y: y))
    }

    override func mouseDragged(with event: NSEvent) { mouseMoved(with: event) }

    override func mouseDown(with event: NSEvent) {
        let (x, y) = normalised(event)
        onInput?(InputEvent(kind: .button, x: x, y: y, button: UInt8(event.buttonNumber), down: 1))
    }

    override func mouseUp(with event: NSEvent) {
        let (x, y) = normalised(event)
        onInput?(InputEvent(kind: .button, x: x, y: y, button: UInt8(event.buttonNumber), down: 0))
    }

    override func rightMouseDown(with event: NSEvent) { mouseDown(with: event) }
    override func rightMouseUp(with event: NSEvent) { mouseUp(with: event) }
    override func otherMouseDown(with event: NSEvent) { mouseDown(with: event) }
    override func otherMouseUp(with event: NSEvent) { mouseUp(with: event) }

    override func scrollWheel(with event: NSEvent) {
        let (x, y) = normalised(event)
        onInput?(InputEvent(kind: .wheel, x: x, y: y, dx: Float(event.scrollingDeltaX), dy: Float(event.scrollingDeltaY)))
    }

    override func keyDown(with event: NSEvent) {
        onInput?(InputEvent(kind: .key, down: 1, keycode: event.keyCode, flags: UInt32(truncatingIfNeeded: event.modifierFlags.rawValue)))
    }

    override func keyUp(with event: NSEvent) {
        onInput?(InputEvent(kind: .key, down: 0, keycode: event.keyCode, flags: UInt32(truncatingIfNeeded: event.modifierFlags.rawValue)))
    }

    override var isFlipped: Bool { false }
}
