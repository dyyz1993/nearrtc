import CoreVideo
import Foundation
import Metal
import NearRTCWires
import QuartzCore
import UIKit

/// The macOS viewer's FrameView on a UIView: decoded BGRA frames drawn with a
/// letterboxed full-screen triangle through a CAMetalLayer, each frame's
/// arrival on screen reported back. iOS gives a drawable neither a presented
/// handler nor a present time, so the first display-link tick after
/// `present()` stands in for it: within one refresh of the real present, and
/// on the simulator the only stamp there is. No input here — the probe's
/// clicks come from the app itself.
final class FrameView: UIView {
    override static var layerClass: AnyClass { CAMetalLayer.self }

    private let device: MTLDevice
    private let commands: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState
    private var sampler: MTLSamplerState
    private var cache: CVMetalTextureCache?
    // Implicitly unwrapped: the layer exists only once UIKit has made the view.
    private var metal: CAMetalLayer!
    private let renderQueue = DispatchQueue(label: "neartc.render", qos: .userInteractive)
    private var latest: (CVPixelBuffer, Int, Double)?
    private var busy = false
    /// The frame waiting for its present; nil when none is.
    private var inflight: (sequence: Int, arrived: Double)?
    private var display: CADisplayLink?
    private var frameSize = CGSize.zero
    private var scale: CGFloat = 2

    var onPresented: ((Int, Double, Double) -> Void)?
    var onBeforePresent: ((CVPixelBuffer, Int) -> Void)?
    private(set) var presented = 0
    private(set) var dropped = 0
    /// Frames whose present never came (app in the background): the flow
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
        super.init(frame: .zero)
        metal = layer as! CAMetalLayer
        var created: CVMetalTextureCache?
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &created)
        cache = created
        metal.device = device
        metal.pixelFormat = .bgra8Unorm
        metal.isOpaque = true
        backgroundColor = .black
        let display = CADisplayLink(target: self, selector: #selector(tick))
        display.add(to: .main, forMode: .common)
        self.display = display
        isMultipleTouchEnabled = false
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override func layoutSubviews() {
        super.layoutSubviews()
        scale = window?.screen.scale ?? traitCollection.displayScale
        CATransaction.begin()
        metal.drawableSize = CGSize(width: bounds.width * scale, height: bounds.height * scale)
        CATransaction.commit()
    }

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
    @objc private func tick() {
        renderQueue.async { [self] in
            guard let inflight else { return }
            finish(sequence: inflight.sequence, presentedAt: monotonic(), arrived: inflight.arrived)
        }
    }

    private func finish(sequence: Int, presentedAt: Double?, arrived: Double) {
        guard inflight?.sequence == sequence else { return }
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
        metal.drawableSize = CGSize(width: bounds.width * scale, height: bounds.height * scale)
        CATransaction.commit()
        guard let drawable = metal.nextDrawable() else {
            noDrawable += 1
            busy = false
            return
        }
        inflight = (sequence, arrived)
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
        drawable.present()
        renderQueue.asyncAfter(deadline: .now() + presentTimeout) { [weak self] in
            self?.finish(sequence: sequence, presentedAt: nil, arrived: arrived)
        }
    }
}
