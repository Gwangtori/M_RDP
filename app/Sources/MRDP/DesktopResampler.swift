import Accelerate
import CoreGraphics
import CoreVideo
import Foundation
import Metal

/// Serial capture queue only. Filter Retina content before adding black bars
/// so the filter cannot blend the padding into the desktop edges.
final class DesktopResampler {
    // Capture backing pixels directly, avoiding a first resize to twice the
    // destination size. Bound memory on large external Retina displays.
    static func sourceSize(pixelWidth: Int, pixelHeight: Int, rect: CGRect) -> (Int, Int)? {
        let w = Int(rect.width), h = Int(rect.height)
        guard w >= 8, h >= 8, w < pixelWidth, h < pixelHeight else { return nil }
        if pixelWidth <= 10_000_000 / pixelHeight { return (pixelWidth, pixelHeight) }
        guard w <= 2_100_000 / h else { return nil }
        return (min(pixelWidth, w * 2), min(pixelHeight, h * 2))
    }

    let width: Int
    let height: Int
    let rect: CGRect
    private let frame: UnsafeMutableRawPointer
    private let scaled: UnsafeMutableRawPointer
    private lazy var gpu = GPUResampler(width: width, height: height, rect: rect)
    private var gpuFailures = 0

    init?(width: Int, height: Int, rect: CGRect) {
        guard width > 0, height > 0, width <= 4096, height <= 4096,
              rect == rect.integral, rect.width >= 8, rect.height >= 8,
              CGRect(x: 0, y: 0, width: width, height: height).contains(rect),
              let dst = calloc(width * height, 4) else { return nil }
        guard let tmp = malloc(Int(rect.width * rect.height) * 4) else {
            free(dst)
            return nil
        }
        self.width = width
        self.height = height
        self.rect = rect
        frame = dst
        scaled = tmp
    }

    deinit {
        free(frame)
        free(scaled)
    }

    /// GPU로 줄인다. CPU로 하면 3600×2338 한 장에 코어 하나로 12ms쯤 걸린다.
    /// 안 되면 nil을 돌려주고, 세 번 이어서 실패하면 더 시도하지 않는다.
    func render(_ pixels: CVPixelBuffer) -> SharedFrame? {
        guard gpuFailures < 3 else { return nil }
        if let out = gpu?.render(pixels) {
            gpuFailures = 0
            return out
        }
        gpu?.forget()
        gpuFailures += 1
        return nil
    }

    func render(_ base: UnsafeMutableRawPointer, sourceWidth: Int, sourceHeight: Int,
                stride: Int) -> UnsafeMutableRawPointer? {
        let w = Int(rect.width), h = Int(rect.height)
        guard sourceWidth > 0, sourceHeight > 0, stride >= sourceWidth * 4 else { return nil }
        var src = vImage_Buffer(data: base, height: UInt(sourceHeight), width: UInt(sourceWidth), rowBytes: stride)
        var tmp = vImage_Buffer(data: scaled, height: UInt(h), width: UInt(w), rowBytes: w * 4)
        let offset = (Int(rect.minY) * width + Int(rect.minX)) * 4
        var dst = vImage_Buffer(data: frame.advanced(by: offset), height: UInt(h), width: UInt(w), rowBytes: width * 4)
        guard vImageScale_ARGB8888(&src, &tmp, nil, vImage_Flags(kvImageHighQualityResampling)) == kvImageNoError else {
            return vImageScale_ARGB8888(&src, &dst, nil, 0) == kvImageNoError ? frame : nil
        }
        // Mild edge enhancement, unity gain on solid regions.
        let kernel: [Int16] = [0,-1,0, -1,16,-1, 0,-1,0]
        if vImageConvolve_ARGB8888(&tmp, &dst, nil, 0, 0, kernel, 3, 3, 12, nil,
                                   vImage_Flags(kvImageEdgeExtend)) != kvImageNoError {
            for y in 0..<h {
                memcpy(dst.data.advanced(by: y * dst.rowBytes), scaled.advanced(by: y * w * 4), w * 4)
            }
        }
        return frame
    }
}

/// GPU가 쓴 화면 한 장. 이것이 살아 있는 동안에는 내용이 바뀌지 않아 복사하지 않고 넘겨도 된다.
/// 다 쓰면 (어느 스레드에서든) 버퍼가 풀로 돌아가 다음 화면에 다시 쓰인다.
final class SharedFrame {
    fileprivate let buffer: MTLBuffer
    /// 바로 앞 화면과 다른 64×64 타일이 1 (왼쪽 위부터 가로로). 앞 화면이 없으면 nil
    fileprivate(set) var changed: [UInt8]?
    private let pool: FramePool
    var pixels: UnsafeMutableRawPointer { buffer.contents() }

    fileprivate init(_ buffer: MTLBuffer, _ pool: FramePool) {
        self.buffer = buffer
        self.pool = pool
    }

    deinit { pool.recycle(buffer) }
}

private final class FramePool {
    /// 쉬는 버퍼를 이만큼만 남긴다 (2560×1600이면 하나에 16MB)
    private static let spare = 3
    private let device: MTLDevice
    private let length: Int
    private let lock = NSLock()
    private var free: [MTLBuffer] = []

    init(_ device: MTLDevice, length: Int) {
        self.device = device
        self.length = length
    }

    func next() -> SharedFrame? {
        lock.lock()
        let old = free.popLast()
        lock.unlock()
        if let old { return SharedFrame(old, self) }
        guard let new = device.makeBuffer(length: length, options: .storageModeShared) else { return nil }
        // 여백은 GPU가 쓰지 않으므로 처음에 한 번 검게 칠해 둔다.
        memset(new.contents(), 0, length)
        return SharedFrame(new, self)
    }

    func recycle(_ buffer: MTLBuffer) {
        lock.lock()
        if free.count < Self.spare { free.append(buffer) }
        lock.unlock()
    }
}

/// vImage 경로와 같은 계산을 GPU에서 한다: Lanczos로 가로, 세로를 차례로 줄이고, 약하게 윤곽을
/// 세운 뒤 여백 안에 놓는다. MPS의 Lanczos는 필터가 달라 촘촘한 줄에서 화면이 달라 보여 쓰지 않는다.
private final class GPUResampler {
    /// vImage의 kvImageHighQualityResampling과 같은 Lanczos5 (3으로 하면 PSNR이 54dB에서 33~41dB로 떨어진다)
    private static let lobes = 5.0
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let cache: CVMetalTextureCache
    private let horizontal: MTLComputePipelineState
    private let vertical: MTLComputePipelineState
    private let sharpen: MTLComputePipelineState
    private let scaled: MTLTexture
    private let frames: FramePool
    private var place: SIMD4<UInt32>
    /// 바로 앞 화면. 새 화면을 쓰면서 GPU가 바뀐 타일을 표시한다 (CPU로 16MB를 비교하지 않으려고).
    private var previous: SharedFrame?
    private let flags: MTLBuffer
    private let tiles: Int
    /// 원본 크기가 정해지면 만든다
    private var source = (width: 0, height: 0)
    private var narrow: MTLTexture?
    private var columns: (weights: MTLBuffer, taps: UInt32)?
    private var rows: (weights: MTLBuffer, taps: UInt32)?

    init?(width: Int, height: Int, rect: CGRect) {
        guard let device = MTLCreateSystemDefaultDevice(), device.supportsFamily(.apple7) || device.supportsFamily(.mac2),
              let queue = device.makeCommandQueue(),
              let library = try? device.makeLibrary(source: Self.shader, options: nil) else { return nil }
        func pipeline(_ name: String) -> MTLComputePipelineState? {
            library.makeFunction(name: name).flatMap { try? device.makeComputePipelineState(function: $0) }
        }
        var cache: CVMetalTextureCache?
        CVMetalTextureCacheCreate(nil, nil, device, nil, &cache)
        guard let horizontal = pipeline("horizontal"), let vertical = pipeline("vertical"),
              let sharpen = pipeline("sharpen"), let cache,
              let scaled = Self.texture(device, .bgra8Unorm, Int(rect.width), Int(rect.height)) else { return nil }
        tiles = (width + 63) / 64 * ((height + 63) / 64)
        guard let flags = device.makeBuffer(length: tiles * 4, options: .storageModeShared) else { return nil }
        self.flags = flags
        self.device = device
        self.queue = queue
        self.cache = cache
        self.horizontal = horizontal
        self.vertical = vertical
        self.sharpen = sharpen
        self.scaled = scaled
        frames = FramePool(device, length: width * height * 4)
        place = SIMD4(UInt32(rect.minX), UInt32(rect.minY), UInt32(width), 0)
    }

    private static func texture(_ device: MTLDevice, _ format: MTLPixelFormat, _ w: Int, _ h: Int) -> MTLTexture? {
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: w, height: h, mipmapped: false)
        desc.usage = [.shaderRead, .shaderWrite]
        desc.storageMode = .private
        return device.makeTexture(descriptor: desc)
    }

    /// 나오는 픽셀마다 [시작 위치, 가중치 taps개]
    private func weights(from: Int, to: Int) -> (weights: MTLBuffer, taps: UInt32)? {
        let ratio = Double(from) / Double(to), radius = Self.lobes * ratio
        let taps = Int((radius * 2).rounded(.up)) + 1
        var table = [Float]()
        table.reserveCapacity(to * (taps + 1))
        for i in 0..<to {
            let center = (Double(i) + 0.5) * ratio - 0.5
            let first = Int((center - radius).rounded(.up))
            var row = (0..<taps).map { k -> Double in
                let x = (Double(first + k) - center) / ratio
                if abs(x) < 1e-9 { return 1 }
                if abs(x) >= Self.lobes { return 0 }
                let p = Double.pi * x
                return Self.lobes * sin(p) * sin(p / Self.lobes) / (p * p)
            }
            let sum = row.reduce(0, +)
            row = row.map { $0 / sum }
            table.append(Float(first))
            table.append(contentsOf: row.map(Float.init))
        }
        return device.makeBuffer(bytes: table, length: table.count * 4, options: .storageModeShared).map { ($0, UInt32(taps)) }
    }

    private func prepare(_ w: Int, _ h: Int) -> Bool {
        if source.width == w && source.height == h { return true }
        narrow = Self.texture(device, .rgba16Float, scaled.width, h)
        columns = weights(from: w, to: scaled.width)
        rows = weights(from: h, to: scaled.height)
        guard narrow != nil, columns != nil, rows != nil else { return false }
        source = (w, h)
        return true
    }

    func forget() { previous = nil }

    func render(_ pixels: CVPixelBuffer) -> SharedFrame? {
        let w = CVPixelBufferGetWidth(pixels), h = CVPixelBufferGetHeight(pixels)
        var ref: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(nil, cache, pixels, nil, .bgra8Unorm, w, h, 0, &ref)
        guard prepare(w, h), let ref, let input = CVMetalTextureGetTexture(ref), let narrow, var columns, var rows,
              let output = frames.next(),
              let commands = queue.makeCommandBuffer(), let encoder = commands.makeComputeCommandEncoder() else { return nil }
        func run(_ pipeline: MTLComputePipelineState, _ size: MTLTexture) {
            encoder.setComputePipelineState(pipeline)
            let tw = pipeline.threadExecutionWidth
            encoder.dispatchThreads(MTLSize(width: size.width, height: size.height, depth: 1),
                                    threadsPerThreadgroup: MTLSize(width: tw, height: pipeline.maxTotalThreadsPerThreadgroup / tw, depth: 1))
        }
        encoder.setTexture(input, index: 0)
        encoder.setTexture(narrow, index: 1)
        encoder.setBuffer(columns.weights, offset: 0, index: 0)
        encoder.setBytes(&columns.taps, length: 4, index: 1)
        run(horizontal, narrow)
        encoder.setTexture(narrow, index: 0)
        encoder.setTexture(scaled, index: 1)
        encoder.setBuffer(rows.weights, offset: 0, index: 0)
        encoder.setBytes(&rows.taps, length: 4, index: 1)
        run(vertical, scaled)
        encoder.setTexture(scaled, index: 0)
        encoder.setBuffer(output.buffer, offset: 0, index: 0)
        place.w = previous == nil ? 0 : 1
        encoder.setBytes(&place, length: MemoryLayout.size(ofValue: place), index: 1)
        memset(flags.contents(), 0, tiles * 4)
        encoder.setBuffer((previous ?? output).buffer, offset: 0, index: 2)
        encoder.setBuffer(flags, offset: 0, index: 3)
        run(sharpen, scaled)
        encoder.endEncoding()
        commands.commit()
        commands.waitUntilCompleted()
        guard commands.status == .completed else { return nil }
        if previous != nil {
            let set = flags.contents().assumingMemoryBound(to: UInt32.self)
            output.changed = (0..<tiles).map { set[$0] == 0 ? 0 : 1 }
        }
        previous = output
        return output
    }

    private static let shader = """
    #include <metal_stdlib>
    using namespace metal;
    kernel void horizontal(texture2d<half, access::read> in [[texture(0)]], texture2d<half, access::write> out [[texture(1)]],
                           device const float *table [[buffer(0)]], constant uint &taps [[buffer(1)]], uint2 g [[thread_position_in_grid]]) {
        device const float *row = table + g.x * (taps + 1);
        int first = int(row[0]), last = in.get_width() - 1;
        float4 sum = 0;
        for (uint k = 0; k < taps; k++) sum += float4(in.read(uint2(clamp(first + int(k), 0, last), g.y))) * row[k + 1];
        out.write(half4(sum), g);
    }
    kernel void vertical(texture2d<half, access::read> in [[texture(0)]], texture2d<half, access::write> out [[texture(1)]],
                         device const float *table [[buffer(0)]], constant uint &taps [[buffer(1)]], uint2 g [[thread_position_in_grid]]) {
        device const float *row = table + g.y * (taps + 1);
        int first = int(row[0]), last = in.get_height() - 1;
        float4 sum = 0;
        for (uint k = 0; k < taps; k++) sum += float4(in.read(uint2(g.x, clamp(first + int(k), 0, last)))) * row[k + 1];
        out.write(half4(clamp(sum, 0.0, 1.0)), g);
    }
    kernel void sharpen(texture2d<float, access::read> t [[texture(0)]], device uchar4 *out [[buffer(0)]],
                        constant uint4 &place [[buffer(1)]], device const uchar4 *before [[buffer(2)]],
                        device atomic_uint *changed [[buffer(3)]], uint2 g [[thread_position_in_grid]]) {
        int2 last = int2(t.get_width() - 1, t.get_height() - 1), i = int2(g);
        float4 s = 0;
        for (int2 d : {int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1)}) s += t.read(uint2(clamp(i + d, int2(0), last)));
        float4 v = clamp((t.read(g) * 16 - s) / 12, 0.0, 1.0);
        uint2 p = g + place.xy;
        uint at = p.y * place.z + p.x;
        uchar4 c = uchar4(round(v.bgra * 255));
        out[at] = c;
        if (place.w != 0 && any(c != before[at]))
            atomic_store_explicit(&changed[p.y / 64 * ((place.z + 63) / 64) + p.x / 64], 1, memory_order_relaxed);
    }
    """
}
