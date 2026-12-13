import AppKit
import CMRDPCore

/// Mac 클립보드(텍스트) ↔ 원격 클라이언트 동기화.
/// 접속 중에만 0.4초마다 NSPasteboard.changeCount를 보고, 바뀌면 코어에 알린다.
/// Windows에서 온 텍스트를 넣은 변화는 다시 알리지 않는다.
@MainActor
final class ClipboardSync {
    private var timer: Timer?
    private var lastChange = NSPasteboard.general.changeCount
    /// 아주 큰 텍스트는 보내지 않는다 (RDP 채널이 느려짐)
    private let maxLength = 4 * 1024 * 1024

    func start() {
        guard timer == nil else { return }
        ServerController.log("클립보드 동기화 시작")
        // 접속 직후 지금 클립보드 내용도 Windows에서 바로 붙여넣을 수 있게 한 번 알린다.
        lastChange = -1
        poll()
        timer = Timer.scheduledTimer(withTimeInterval: 0.4, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.poll() }
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }

    /// Windows에서 복사한 텍스트를 Mac 클립보드에 넣는다.
    func setFromRemote(_ text: String) {
        let pb = NSPasteboard.general
        if pb.string(forType: .string) == text { return }
        pb.clearContents()
        let ok = pb.setString(text, forType: .string)
        lastChange = pb.changeCount
        ServerController.log("클립보드: Windows → Mac \(text.count)자 \(ok ? "넣음" : "실패")")
    }

    /// Windows에서 복사한 그림(CF_DIB)을 Mac 클립보드에 넣는다.
    func setImageFromRemote(dib: Data) {
        guard let bmp = Self.bmpFile(fromDIB: dib), let rep = NSBitmapImageRep(data: bmp),
              let png = rep.representation(using: .png, properties: [:]) else {
            ServerController.log("클립보드: Windows 그림을 읽지 못함 (\(dib.count)바이트)")
            return
        }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setData(png, forType: .png)
        if let tiff = rep.tiffRepresentation { pb.setData(tiff, forType: .tiff) }
        lastChange = pb.changeCount
        ServerController.log("클립보드: Windows → Mac 그림 \(rep.pixelsWide)x\(rep.pixelsHigh)")
    }

    private func poll() {
        let pb = NSPasteboard.general
        guard pb.changeCount != lastChange else { return }
        lastChange = pb.changeCount
        // 비밀번호 관리자 등이 "숨김"으로 표시한 항목은 보내지 않는다.
        let concealed = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")
        if pb.types?.contains(concealed) == true { return }
        var text = pb.string(forType: .string)
        if let t = text, t.isEmpty || t.utf8.count > maxLength { text = nil }
        // 그림: 파일 복사(Finder)는 제외하고, 그림 데이터가 있을 때만
        var dib: Data?
        let isFile = pb.types?.contains(.fileURL) == true
        if !isFile, pb.types?.contains(where: { $0 == .png || $0 == .tiff }) == true,
           let img = NSImage(pasteboard: pb) {
            dib = Self.dib(from: img)
        }
        guard text != nil || dib != nil else { return }
        ServerController.log("클립보드: Mac 복사 감지 (글자 \(text?.count ?? 0), 그림 \(dib?.count ?? 0)바이트) → Windows에 알림")
        let call = { (t: UnsafePointer<CChar>?) in
            if let d = dib {
                d.withUnsafeBytes { mrdp_clipboard_set_local(t, $0.bindMemory(to: UInt8.self).baseAddress, d.count) }
            } else {
                mrdp_clipboard_set_local(t, nil, 0)
            }
        }
        if let t = text { t.withCString { call($0) } } else { call(nil) }
    }

    // MARK: CF_DIB 변환

    /// CF_DIB(BITMAPINFO + 픽셀) 앞에 BMP 파일 헤더를 붙인다.
    static func bmpFile(fromDIB dib: Data) -> Data? {
        guard dib.count >= 40 else { return nil }
        func u32(_ o: Int) -> UInt32 { dib.subdata(in: o..<o + 4).withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) } }
        func u16(_ o: Int) -> UInt16 { dib.subdata(in: o..<o + 2).withUnsafeBytes { $0.loadUnaligned(as: UInt16.self) } }
        let headerSize = Int(u32(0))
        let bitCount = Int(u16(14))
        let compression = u32(16)
        let clrUsed = Int(u32(32))
        var table = 0
        if bitCount <= 8 { table = (clrUsed > 0 ? clrUsed : 1 << bitCount) * 4 }
        if compression == 3 && headerSize == 40 { table += 12 } // BI_BITFIELDS 마스크
        let offset = 14 + headerSize + table
        var file = Data([0x42, 0x4D])
        withUnsafeBytes(of: UInt32(14 + dib.count).littleEndian) { file.append(contentsOf: $0) }
        file.append(contentsOf: [0, 0, 0, 0])
        withUnsafeBytes(of: UInt32(offset).littleEndian) { file.append(contentsOf: $0) }
        file.append(dib)
        return file
    }

    /// 그림을 CF_DIB로: BITMAPINFOHEADER(40) + 32비트 BGRA, 아래→위
    static func dib(from image: NSImage) -> Data? {
        guard let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return nil }
        let w = cg.width, h = cg.height
        guard w > 0, h > 0, w * h <= 40_000_000 else { return nil }
        var px = [UInt8](repeating: 0, count: w * h * 4)
        let ok = px.withUnsafeMutableBytes { raw -> Bool in
            guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                      space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return false }
            // CGContext는 아래가 원점이라 그대로 그리면 메모리의 첫 줄이 그림의 맨 아래 줄 = DIB(아래→위)와 같다.
            ctx.translateBy(x: 0, y: CGFloat(h))
            ctx.scaleBy(x: 1, y: -1)
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard ok else { return nil }
        var d = Data(capacity: 40 + px.count)
        func put32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        func put16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        put32(40); put32(UInt32(w)); put32(UInt32(h)) // 양수 높이 = 아래→위
        put16(1); put16(32); put32(0) // BI_RGB
        put32(UInt32(px.count)); put32(2835); put32(2835); put32(0); put32(0)
        d.append(contentsOf: px)
        return d
    }
}
