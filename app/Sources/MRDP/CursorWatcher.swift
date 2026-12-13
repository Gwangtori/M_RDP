import AppKit
import CMRDPCore

/// 현재 시스템 커서 모양(화살표, I빔, 손가락 등)을 읽어 서버 코어로 보낸다.
/// Windows 쪽은 자기 커서를 이 모양으로 그리므로 마우스 움직임에 지연이 없다.
@MainActor
final class CursorWatcher {
    private var timer: Timer?
    private var lastSignature: Int?

    func start() {
        guard timer == nil else { return }
        lastSignature = nil
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }

    private func tick() {
        guard let cursor = NSCursor.currentSystem else { return }
        let image = cursor.image
        let size = image.size
        // 화면을 줄이거나 키워서 보내면 커서도 같은 비율로 맞춘다.
        // RDP 클라이언트(mstsc)는 큰 커서 지원을 협상하지 않으면 32x32보다 큰 커서를 무시한다
        // (커서가 사라짐). 화면 배율에 맞추되 32x32 안에 들어가게 줄인다.
        var k = ScreenCapturer.outputScale
        let longest = max(size.width, size.height) * k
        if longest > 32 { k *= 32 / longest }
        let w = max(1, min(Int((size.width * k).rounded()), 32))
        let h = max(1, min(Int((size.height * k).rounded()), 32))
        guard let bgra = rasterize(image, width: w, height: h) else { return }

        var hasher = Hasher()
        hasher.combine(w)
        hasher.combine(h)
        hasher.combine(Int(cursor.hotSpot.x))
        hasher.combine(Int(cursor.hotSpot.y))
        bgra.withUnsafeBytes { hasher.combine(bytes: $0) }
        let sig = hasher.finalize()
        guard sig != lastSignature else { return }
        lastSignature = sig

        let scaleX = Double(w) / max(1, Double(size.width))
        let scaleY = Double(h) / max(1, Double(size.height))
        bgra.withUnsafeBufferPointer { p in
            mrdp_push_cursor(p.baseAddress, UInt32(w), UInt32(h),
                             UInt32(max(0, cursor.hotSpot.x * scaleX)),
                             UInt32(max(0, cursor.hotSpot.y * scaleY)))
        }
    }

    /// NSImage → BGRA(비premultiplied), 위→아래 행
    private func rasterize(_ image: NSImage, width w: Int, height h: Int) -> [UInt8]? {
        var rect = CGRect(x: 0, y: 0, width: w, height: h)
        guard let cg = image.cgImage(forProposedRect: &rect, context: nil, hints: nil) else { return nil }
        var buf = [UInt8](repeating: 0, count: w * h * 4)
        let info = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        let ok: Bool = buf.withUnsafeMutableBytes { raw in
            guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                      bytesPerRow: w * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: info) else { return false }
            ctx.interpolationQuality = .high
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard ok else { return nil }
        // CGContext는 premultiplied만 지원 → RDP 포인터용으로 되돌린다.
        for i in stride(from: 0, to: buf.count, by: 4) {
            let a = buf[i + 3]
            if a != 0 && a != 255 {
                buf[i] = UInt8(min(255, Int(buf[i]) * 255 / Int(a)))
                buf[i + 1] = UInt8(min(255, Int(buf[i + 1]) * 255 / Int(a)))
                buf[i + 2] = UInt8(min(255, Int(buf[i + 2]) * 255 / Int(a)))
            }
        }
        return buf
    }
}
