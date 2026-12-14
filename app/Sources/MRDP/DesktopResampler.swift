import Accelerate
import CoreGraphics
import Foundation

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
