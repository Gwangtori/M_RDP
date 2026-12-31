import AppKit
import CMRDPCore
import CryptoKit
import ImageIO

/// Only pasteboard access runs on the main thread. Large screenshot conversions
/// run serially in the background and are discarded when ownership changes.
@MainActor
final class ClipboardSync {
    private let pb: NSPasteboard
    private let images = DispatchQueue(label: "mrdp.clipboard.images", qos: .userInitiated)
    private var timer: Timer?
    private var lastChange = -1
    private var delayedContent: (next: TimeInterval, expires: TimeInterval, epoch: UInt64, image: Bool)?
    private var emptySince: (time: TimeInterval, count: Int, epoch: UInt64)?
    private let vmGuest: @MainActor () -> Bool
    private let foreground: @MainActor () -> pid_t?
    private var publishedAt: TimeInterval?
    private var emptyGrace: TimeInterval = 1.2
    private let uptime: () -> TimeInterval
    private var generation = 0
    private var incoming: (ticket: Int, count: Int)?
    /// 마지막 접속이 끝났을 때(처음에는 앱을 켰을 때)의 클립보드. 그 뒤 바뀌었으면 Mac에서 새로 복사한 것이다.
    private var settled: Int
    /// 접속하기 직전 Mac에서 새로 복사한 것. 접속하면서 딸려 온 Windows 내용으로 덮지 않는다.
    private var kept: (count: Int, epoch: UInt64, until: TimeInterval)?
    /// 마지막으로 쓴 Windows 그림. Windows는 같은 그림을 두 번 알리곤 한다.
    private var lastImage: (digest: SHA256.Digest, count: Int)?
    /// Windows에 알리려고 변환 중인 Mac 그림
    private var converting: (ticket: Int, epoch: UInt64)?
    private var waiting: [(paste: Bool, run: (Bool) -> Void)] = []
    private var waitID: UInt64 = 0
    private struct RemoteCopy {
        let pid: pid_t
        let start: TimeInterval
        let before: Int
        var epoch: UInt64
        var count: Int?
        var item: NSPasteboardItem?
        var cleared = false
    }
    private var remoteCopy: RemoteCopy?

    func beginRemoteCopy() {
        remoteCopy = nil
        guard timer != nil, let pid = foreground(), vmGuest() else { return }
        remoteCopy = RemoteCopy(pid: pid, start: uptime(), before: pb.changeCount,
                                epoch: mrdp_clipboard_epoch())
        // Sample early, before a VM bridge can clear a fresh copy.
        for delay in [0.015, 0.040] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
                if self?.remoteCopy != nil { self?.poll() }
            }
        }
    }

    private func observeCopy(_ count: Int) {
        guard var copy = remoteCopy else { return }
        let age = uptime() - copy.start
        guard age <= 10, copy.epoch == mrdp_clipboard_epoch(), foreground() == copy.pid else {
            remoteCopy = nil
            return
        }
        if let original = copy.count {
            if count == original { return }
            guard count == original &+ 1, (copy.cleared || age <= 0.25),
                  pb.types?.isEmpty == true else { remoteCopy = nil; return }
            copy.cleared = true
            remoteCopy = copy
        } else if age > 0.25 {
            remoteCopy = nil
        }
    }

    func prepareRemotePaste() {
        guard remoteCopy != nil else { return }
        poll()
        guard let copy = remoteCopy, copy.cleared, let count = copy.count,
              let item = copy.item, vmGuest(), foreground() == copy.pid,
              copy.epoch == mrdp_clipboard_epoch(), pb.types?.isEmpty == true,
              pb.changeCount == count &+ 1 else { return }
        remoteCopy = nil
        write(item)
    }

    // A Windows image is decoded off the main thread. Preserve FIFO from
    // the first paste until the image is on the board, including key-up.
    func deliver(paste: Bool, _ run: @escaping (Bool) -> Void) {
        // Windows가 복사한 내용이 아직 오는 중이면 붙여넣기를 기다리게 한다.
        // 그대로 보내면 그 전에 Mac에 있던 것(예: 스크린샷)이 붙는다.
        let expecting = paste && waiting.isEmpty && incoming == nil && mrdp_clipboard_expecting()
        guard !waiting.isEmpty || (paste && (incoming != nil || expecting)) else {
            run(true)
            return
        }
        if paste {
            let target = foreground()
            waiting.append((true, { [foreground] success in
                run(success && target != nil && target == foreground())
            }))
        } else {
            waiting.append((false, run))
        }
        if waiting.count == 1 {
            waitID &+= 1
            let id = waitID
            DispatchQueue.main.asyncAfter(deadline: .now() + (expecting ? 3 : 1)) { [weak self] in
                guard self?.waitID == id, self?.waiting.isEmpty == false else { return }
                ServerController.log("클립보드: Windows에서 복사한 내용이 늦어 붙여넣기를 건너뜀")
                self?.finishInput(false)
            }
        } else if waiting.count >= 512 {
            finishInput(false)
        }
    }

    func resetInput() {
        remoteCopy = nil
        waitID &+= 1
        finishInput(false)
    }

    private func finishInput(_ success: Bool) {
        let pending = waiting
        waiting.removeAll()
        for event in pending { event.run(!event.paste || success) }
    }
    private let maxLength = 4 * 1024 * 1024

    init(pasteboard: NSPasteboard = .general,
         vmGuest: @escaping @MainActor () -> Bool = { ClipboardSync.utmPeer() },
         foreground: @escaping @MainActor () -> pid_t? = { NSWorkspace.shared.frontmostApplication?.processIdentifier },
         uptime: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        pb = pasteboard
        settled = pasteboard.changeCount
        self.uptime = uptime
        self.vmGuest = vmGuest
        self.foreground = foreground
    }

    // Only extend the Windows offer on a local VM bridge, never on the LAN.
    static func utmPeer() -> Bool {
        let peer = mrdp_active_ipv4()
        guard peer != 0, NSWorkspace.shared.runningApplications.contains(where: {
            $0.bundleIdentifier == "com.utmapp.UTM"
        }) else { return false }
        var head: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&head) == 0, let first = head else { return false }
        defer { freeifaddrs(first) }
        func ipv4(_ addr: UnsafeMutablePointer<sockaddr>) -> UInt32 {
            addr.withMemoryRebound(to: sockaddr_in.self, capacity: 1) {
                UInt32(bigEndian: $0.pointee.sin_addr.s_addr)
            }
        }
        for entry in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let iface = entry.pointee
            guard let addr = iface.ifa_addr, addr.pointee.sa_family == AF_INET,
                  let mask = iface.ifa_netmask,
                  String(cString: iface.ifa_name) == "bridge100" else { continue }
            let network = ipv4(mask)
            if network != 0 && (peer & network) == (ipv4(addr) & network) { return true }
        }
        return false
    }

    func start() {
        guard timer == nil else { return }
        // 접속할 때 Windows 클립보드에 내용이 있으면 Mac 것을 알리지 않는다. 알리면 Windows에서
        // 복사해 둔 것이 덮인다. 거꾸로 Mac에서 새로 복사한 것이 있으면 그것도 덮지 않는다.
        kept = pb.changeCount != settled && pb.types?.isEmpty == false
            ? (pb.changeCount, mrdp_clipboard_epoch(), uptime() + 2) : nil
        lastChange = mrdp_clipboard_remote_owned() ? pb.changeCount : -1
        publishedAt = nil
        emptySince = nil
        let t = Timer(timeInterval: vmGuest() ? 0.020 : 0.075, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.poll() }
        }
        timer = t
        RunLoop.main.add(t, forMode: .common)
        poll()
    }

    func stop() {
        remoteCopy = nil
        finishInput(false)
        generation &+= 1
        incoming = nil
        delayedContent = nil
        converting = nil
        if timer != nil { settled = pb.changeCount }
        timer?.invalidate()
        timer = nil
    }

    @discardableResult private func write(_ item: NSPasteboardItem) -> Bool {
        remoteCopy = nil
        generation &+= 1
        publishedAt = nil
        delayedContent = nil
        pb.clearContents()
        let ok = pb.writeObjects([item])
        lastChange = pb.changeCount
        emptySince = nil
        if !ok { ServerController.log("클립보드 쓰기 실패") }
        return ok
    }

    /// Mac에서 복사한 것이 더 새것이면 Windows에서 온 내용을 버린다.
    private func macIsNewer() -> Bool {
        guard timer != nil else { return false }
        if let k = kept {
            if k.count == pb.changeCount, k.epoch == mrdp_clipboard_epoch() || uptime() < k.until {
                finishInput(true)
                return true
            }
            kept = nil
        }
        // 알리려고 변환하는 동안 도착한, 그 전에 요청한 내용
        if let c = converting, c.ticket == generation, c.epoch == mrdp_clipboard_epoch() { return true }
        // 아직 확인하지 못한 새 복사. VM은 같은 복사를 다른 길로도 넣어 주므로 새 복사로 보지 않는다.
        if incoming == nil, pb.changeCount != lastChange, pb.types?.isEmpty == false, !vmGuest() {
            poll()
            return lastChange == pb.changeCount
        }
        return false
    }

    func setFromRemote(_ text: String) {
        if macIsNewer() { return }
        // 이 글자를 기다리던 붙여넣기는 쓴 뒤에 보내고, 그 전 그림을 기다리던 것은 버린다.
        var written = false
        if incoming != nil { finishInput(false) }
        incoming = nil
        defer { finishInput(written) }
        guard timer != nil, text.utf8.count <= maxLength else { return }
        // Mac에서 복사한 글자를 상대가 그대로 돌려보내는 경우가 있다. 이미 같은 글자면 다시 쓰지 않는다
        // (다시 쓰면 붙여넣는 순간 비어 있을 수 있고, 서식도 사라진다).
        let types = pb.types ?? []
        if !types.contains(.fileURL), !types.contains(.png), !types.contains(.tiff),
           pb.string(forType: .string) == text { written = true; return }
        let item = NSPasteboardItem()
        guard item.setString(text, forType: .string) else { return }
        written = write(item)
    }

    func setImageFromRemote(dib: Data, epoch: UInt64) {
        guard timer != nil, !macIsNewer() else { return }
        remoteCopy = nil
        // 기다리던 붙여넣기는 그대로 두고 새 그림을 붙인다. 같은 그림이 두 번 오기도 한다.
        generation &+= 1
        let ticket = generation, count = pb.changeCount
        incoming = (ticket, count)
        images.async { [weak self] in
            let digest = SHA256.hash(data: dib)
            let data = autoreleasepool { Self.imageRepresentations(dib) }
            DispatchQueue.main.async {
                guard let self, self.incoming?.ticket == ticket else { return }
                self.incoming = nil
                var written = false
                defer { self.finishInput(written) }
                guard self.generation == ticket, self.pb.changeCount == count,
                      mrdp_clipboard_epoch() == epoch else { return }
                guard let data else {
                    ServerController.log("클립보드 그림 변환 실패")
                    return
                }
                // 이미 있는 그림이면 다시 쓰지 않는다. 다시 쓰는 순간에 붙여넣으면 비어 있을 수 있다.
                if let last = self.lastImage, last.digest == digest, last.count == count {
                    written = true
                    return
                }
                let item = NSPasteboardItem()
                guard item.setData(data.0, forType: .png) else { return }
                if let tiff = data.1 { item.setData(tiff, forType: .tiff) }
                written = self.write(item)
                if written { self.lastImage = (digest, self.pb.changeCount) }
            }
        }
    }

    nonisolated static func imageRepresentations(_ bytes: Data) -> (Data, Data?)? {
        let pngHeader: [UInt8] = [137,80,78,71,13,10,26,10]
        guard let file = bytes.starts(with: pngHeader) ? bytes : bmpFile(fromDIB: bytes),
              let image = decode(file) else { return nil }
        let rep = NSBitmapImageRep(cgImage: image)
        guard let png = rep.representation(using: .png, properties: [:]) else { return nil }
        return (png, rep.tiffRepresentation)
    }

    nonisolated static func decode(_ data: Data) -> CGImage? {
        guard let src = CGImageSourceCreateWithData(data as CFData, nil),
              let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let w = props[kCGImagePropertyPixelWidth] as? Int, w > 0,
              let h = props[kCGImagePropertyPixelHeight] as? Int, h > 0,
              w <= 40_000_000 / h else { return nil }
        return CGImageSourceCreateImageAtIndex(src, 0, nil)
    }

    private func publish(_ text: String?, _ dib: Data?) {
        publishedAt = (text != nil || dib != nil) ? uptime() : nil
        func send(_ ptr: UnsafePointer<CChar>?) {
            if let dib {
                dib.withUnsafeBytes { mrdp_clipboard_set_local(ptr, $0.bindMemory(to: UInt8.self).baseAddress, dib.count) }
            } else {
                mrdp_clipboard_set_local(ptr, nil, 0)
            }
        }
        if let text { text.withCString { send($0) } } else { send(nil) }
        if remoteCopy?.count != nil { remoteCopy?.epoch = mrdp_clipboard_epoch() }
        // 기다리는 사이 Mac에서 새로 복사했으면 그것을 붙여넣는다.
        if incoming == nil { finishInput(true) }
    }

    func poll() {
        let count = pb.changeCount
        // Don't send an older, unpolled clipboard back while Windows owns
        // this transfer. A newer local copy still wins immediately.
        guard timer != nil, count != incoming?.count else { return }
        observeCopy(count)
        let retry = count == lastChange
        if retry {
            guard let pending = delayedContent else { return }
            let now = uptime()
            guard now <= pending.expires, pending.epoch == mrdp_clipboard_epoch() else {
                delayedContent = nil
                return
            }
            guard now >= pending.next else { return }
            delayedContent?.next = now + 0.5
        } else {
            delayedContent = nil
        }
        let types = pb.types ?? []
        let concealed = types.contains(NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        // A bridge may declare a format before supplying its bytes, without
        // incrementing changeCount again. Don't commit this snapshot yet.
        let wantsImage = !concealed && !types.contains(.fileURL) &&
            (types.contains(.png) || types.contains(.tiff))
        func bytes(_ type: NSPasteboard.PasteboardType) -> Data? {
            guard types.contains(type), let data = pb.data(forType: type), !data.isEmpty else { return nil }
            return data
        }
        let image = wantsImage ? (bytes(.png) ?? bytes(.tiff)) : nil
        guard count == pb.changeCount else { return }
        let raw = concealed ? nil : pb.string(forType: .string)
        guard count == pb.changeCount else { return }
        let missingText = types.contains(.string) && !types.contains(.fileURL) &&
            (raw?.isEmpty ?? true)
        if retry && image == nil && !concealed &&
            (delayedContent?.image == true || missingText) { return }
        delayedContent = nil
        if !concealed && (types.isEmpty || (wantsImage && image == nil)) {
            let now = uptime()
            if emptySince == nil {
                emptySince = (now, count, mrdp_clipboard_epoch())
                // Some VM bridges clear the board within two polls of an offer.
                // Polling alone must never restore the Mac board.
                let immediate = publishedAt.map { now - $0 <= 0.25 } ?? false
                if types.isEmpty && publishedAt != nil && count != lastChange &+ 1 {
                    // Multiple writes can be coalesced into one timer poll.
                    // Never retain the previous item after a second clear.
                    emptyGrace = 0
                } else {
                    emptyGrace = types.isEmpty && immediate ? (vmGuest() ? 60 : 10) : 1.2
                }
            }
            if let pending = emptySince {
                // A remote copy may still be in flight. Expiry must not cancel it.
                if pending.epoch != mrdp_clipboard_epoch() {
                    emptySince = nil
                    lastChange = count
                    return
                }
                if pending.count == count && now - pending.time < emptyGrace { return }
            }
        }
        emptySince = nil
        generation &+= 1
        let ticket = generation
        lastChange = count
        guard !concealed else { remoteCopy = nil; publish(nil, nil); return }
        var value = raw
        if let t = value, t.isEmpty || t.utf8.count > maxLength || t.utf8.contains(0) { value = nil }
        let text = value
        guard count == pb.changeCount else { return }
        if var copy = remoteCopy, copy.count == nil, count != copy.before {
            remoteCopy = nil
            let item = NSPasteboardItem()
            if !types.contains(.fileURL), !types.contains(.init("org.nspasteboard.TransientType")),
               !types.contains(.init("org.nspasteboard.AutoGeneratedType")),
               pb.pasteboardItems?.count == 1, uptime() - copy.start <= 0.25 {
                if let image, image.count <= 32 * 1024 * 1024 {
                    item.setData(image, forType: image.starts(with: [137,80,78,71]) ? .png : .tiff)
                }
                if let text { item.setString(text, forType: .string) }
                if !item.types.isEmpty {
                    copy.item = item
                    copy.count = count
                    remoteCopy = copy
                }
            }
        }
        guard let image else {
            publish(text, nil)
            // Revoke the old offer on time, but retry a declared format that
            // may become readable later without another changeCount increment.
            if wantsImage || missingText {
                let now = uptime()
                delayedContent = (now + 0.5, now + 10, mrdp_clipboard_epoch(), wantsImage)
            }
            return
        }
        let epoch = mrdp_clipboard_epoch()
        let captured = uptime()
        converting = (ticket, epoch)
        images.async { [weak self] in
            let dib = autoreleasepool { Self.decode(image).flatMap { Self.dib(from: $0) } }
            DispatchQueue.main.async {
                guard let self, self.generation == ticket else { return }
                self.converting = nil
                guard mrdp_clipboard_epoch() == epoch else { return }
                let current = self.pb.changeCount
                if current != count {
                    // The VM may clear a screenshot before DIB conversion finishes.
                    // Only accept a single, immediate, empty transition. A second
                    // clear, new owner, or concealed item always wins.
                    let cleared = self.emptySince?.time ?? self.uptime()
                    guard dib != nil, current == count &+ 1, cleared >= captured,
                          cleared - captured <= 0.25, self.vmGuest(),
                          self.pb.types?.isEmpty == true, self.pb.changeCount == current,
                          self.uptime() - cleared < 60 else { return }
                    self.publish(text, dib)
                    self.emptySince = (cleared, current, mrdp_clipboard_epoch())
                    self.emptyGrace = 60
                    return
                }
                self.publish(text, dib)
            }
        }
    }

    // MARK: CF_DIB 변환

    /// CF_DIB(BITMAPINFO + 픽셀) 앞에 BMP 파일 헤더를 붙인다.
    nonisolated static func bmpFile(fromDIB dib: Data) -> Data? {
        guard dib.count >= 40 else { return nil }
        func u32(_ o: Int) -> UInt32 { dib.subdata(in: o..<o + 4).withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) } }
        func u16(_ o: Int) -> UInt16 { dib.subdata(in: o..<o + 2).withUnsafeBytes { $0.loadUnaligned(as: UInt16.self) } }
        let headerSize = Int(u32(0))
        guard [40, 52, 56, 108, 124].contains(headerSize), headerSize <= dib.count,
              dib.count <= 160_001_200, u16(12) == 1 else { return nil }
        let bitCount = Int(u16(14))
        let compression = u32(16)
        let clrUsed = Int(u32(32))
        guard [1,4,8,16,24,32].contains(bitCount), clrUsed <= 256 else { return nil }
        var table = 0
        if bitCount <= 8 { table = (clrUsed > 0 ? clrUsed : 1 << bitCount) * 4 }
        if compression == 3 && headerSize == 40 { table += 12 } // BI_BITFIELDS 마스크
        let offset = 14 + headerSize + table
        guard offset - 14 < dib.count else { return nil }
        var file = Data([0x42, 0x4D])
        withUnsafeBytes(of: UInt32(14 + dib.count).littleEndian) { file.append(contentsOf: $0) }
        file.append(contentsOf: [0, 0, 0, 0])
        withUnsafeBytes(of: UInt32(offset).littleEndian) { file.append(contentsOf: $0) }
        file.append(dib)
        return file
    }

    /// CF_DIB uses opaque 24-bit BGR with DWORD-aligned rows. BI_RGB's
    /// unused fourth byte is interpreted as alpha by some clipboard bridges.
    nonisolated static func dib(from cg: CGImage) -> Data? {
        let w = cg.width, h = cg.height
        guard w > 0, h > 0, w * h <= 40_000_000 else { return nil }
        var px = [UInt8](repeating: 0, count: w * h * 4)
        let ok = px.withUnsafeMutableBytes { raw -> Bool in
            guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                      space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return false }
            ctx.setFillColor(gray: 1, alpha: 1)
            ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
            ctx.translateBy(x: 0, y: CGFloat(h))
            ctx.scaleBy(x: 1, y: -1)
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard ok else { return nil }
        let stride = (w * 3 + 3) & ~3
        var d = Data(capacity: 40 + stride * h)
        func put32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        func put16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        put32(40); put32(UInt32(w)); put32(UInt32(h)) // 양수 높이 = 아래→위
        put16(1); put16(24); put32(0) // BI_RGB
        put32(UInt32(stride * h)); put32(2835); put32(2835); put32(0); put32(0)
        d.count = 40 + stride * h
        d.withUnsafeMutableBytes { (out: UnsafeMutableRawBufferPointer) in
            for y in 0..<h {
                var dest = 40 + stride * y
                var src = w * y * 4
                for _ in 0..<w {
                    out[dest] = px[src]
                    out[dest + 1] = px[src + 1]
                    out[dest + 2] = px[src + 2]
                    src += 4
                    dest += 3
                }
            }
        }
        return d
    }
}
