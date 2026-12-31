import AppKit

func mrdp_active_ipv4() -> UInt32 {
    guard let ip = ProcessInfo.processInfo.environment["MRDP_TEST_VM_IP"] else { return 0 }
    return UInt32(bigEndian: inet_addr(ip))
}

enum ServerController {
    nonisolated(unsafe) static var allowed = false
    nonisolated(unsafe) static var skipped = 0
    static func log(_ message: String) {
        guard allowed else { fatalError(message) }
        skipped += 1
    }
}

@MainActor var sent: [(String?, Data?)] = []
@MainActor var epoch: UInt64 = 1
@MainActor var remoteOwned = false
@MainActor func mrdp_clipboard_remote_owned() -> Bool { remoteOwned }
@MainActor var expecting = false
@MainActor func mrdp_clipboard_expecting() -> Bool { expecting }
@MainActor func mrdp_clipboard_epoch() -> UInt64 { epoch }
@MainActor func mrdp_clipboard_set_local(_ text: UnsafePointer<CChar>?, _ dib: UnsafePointer<UInt8>?, _ count: Int) {
    sent.append((text.map { String(cString: $0) }, dib.map { Data(bytes: $0, count: count) }))
}

@main struct Check {
    @MainActor static func main() {
        let pb = NSPasteboard.withUniqueName()
        defer { pb.releaseGlobally() }
        // 처음 몇 가지는 VM의 클립보드 다리가 같은 복사를 먼저 넣는 경우다.
        var bridged = false
        let sync = ClipboardSync(pasteboard: pb, vmGuest: { bridged })
        let text = "한글\nClipboard 🖥"
        pb.setString(text, forType: .string)
        sync.start()
        defer { sync.stop() }
        precondition(sent.count == 1 && sent.last?.0 == text)
        pb.clearContents()
        sync.poll()
        precondition(sent.count == 1)
        // Bottom blue, top red. Windows BI_RGB can have unused zero alpha.
        var dib = Data(count: 48)
        dib[0] = 40
        dib[4] = 1
        dib[8] = 2
        dib[12] = 1
        dib[14] = 32
        dib[20] = 8
        dib[40] = 255
        dib[46] = 255
        sync.setImageFromRemote(dib: dib, epoch: 1)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.6))
        let png = pb.data(forType: .png)!
        let tiff = pb.data(forType: .tiff)!
        precondition(sent.count == 1)
        for (type, data) in [(NSPasteboard.PasteboardType.png, png), (.tiff, tiff)] {
            pb.clearContents()
            pb.setData(data, forType: type)
            sync.poll()
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            let bytes = sent.last!.1!
            precondition(bytes[14] == 24 && bytes[43] == 0 && bytes[47] == 0)
            precondition(ClipboardSync.imageRepresentations(bytes) != nil)
            precondition(bytes.count == 48 && bytes[40] > 240 && bytes[46] > 240 && bytes[42] < 10 && bytes[44] < 10)
        }
        sync.setImageFromRemote(dib: png, epoch: 1)
        sync.setFromRemote(text)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.count == 3 && pb.string(forType: .string) == text)
        // 상대가 같은 글자를 돌려보내면 클립보드를 다시 쓰지 않는다. 다른 글자는 쓴다.
        let echoCount = pb.changeCount
        for _ in 0..<5 { sync.setFromRemote(text) }
        precondition(pb.changeCount == echoCount, "same text rewrote the pasteboard")
        sync.setFromRemote(text + "!")
        precondition(pb.changeCount != echoCount && pb.string(forType: .string) == text + "!")
        sync.setFromRemote(text)
        // The VM clipboard bridge can update the board before the next poll.
        pb.clearContents()
        pb.setData(png, forType: .png)
        bridged = true
        sync.setImageFromRemote(dib: dib, epoch: 1)
        bridged = false
        sync.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.5))
        precondition(sent.count == 3 && pb.data(forType: .tiff) != nil, "in-flight Windows image echoed")
        sync.setImageFromRemote(dib: dib, epoch: 1)
        pb.clearContents()
        pb.setString("newer", forType: .string)
        sync.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.count == 4 && sent.last?.0 == "newer" && pb.string(forType: .string) == "newer")
        pb.clearContents()
        pb.setData(Data(), forType: .png)
        sync.poll()
        precondition(sent.count == 4, "empty placeholder revoked the previous copy")
        pb.setData(tiff, forType: .tiff)
        sync.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.count == 5 && sent.last?.1?.count == 48)
        pb.clearContents()
        pb.setData(Data(), forType: .png)
        sync.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 1.5))
        precondition(sent.count == 6 && sent.last?.0 == nil && sent.last?.1 == nil)
        sync.stop()
        final class Clock { var now = 0.0 }
        let clock = Clock()
        let bridge = ClipboardSync(pasteboard: pb, vmGuest: { false }, uptime: { clock.now })
        pb.clearContents()
        pb.setString("sample", forType: .string)
        bridge.start()
        defer { bridge.stop() }
        let first = sent.count
        pb.clearContents()
        for t in [0.15, 2, 5] {
            clock.now = t
            bridge.poll()
            precondition(sent.count == first && pb.string(forType: .string) == nil)
        }
        clock.now = 10.2
        bridge.poll()
        precondition(sent.count == first + 1 && sent.last?.0 == nil)
        pb.clearContents()
        pb.setString("next", forType: .string)
        bridge.poll()
        precondition(sent.last?.0 == "next")
        pb.clearContents()
        bridge.poll()
        pb.clearContents()
        pb.setData(Data(), forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        bridge.poll()
        precondition(sent.count == first + 3 && sent.last?.0 == nil)
        pb.clearContents()
        pb.setData(tiff, forType: .tiff)
        bridge.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.last?.1?.count == 48)
        pb.clearContents()
        clock.now = 10.3
        bridge.poll()
        clock.now = 15
        bridge.poll()
        precondition(sent.last?.1?.count == 48)
        pb.clearContents()
        pb.setString("replacement", forType: .string)
        bridge.poll()
        precondition(sent.last?.0 == "replacement")
        clock.now = 16
        pb.clearContents()
        bridge.poll()
        clock.now = 17.3
        bridge.poll()
        precondition(sent.last?.0 == nil && sent.last?.1 == nil)
        // A delayed provider can fill an advertised type without changing ownership.
        pb.clearContents()
        pb.setData(Data(), forType: .png)
        bridge.poll()
        clock.now = 19
        bridge.poll()
        let revoked = sent.count
        let owner = pb.changeCount
        pb.setData(png, forType: .png)
        precondition(pb.changeCount == owner)
        clock.now = 20
        bridge.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.count == revoked + 1 && sent.last?.1?.count == 48, "late PNG lost")
        for remoteWins in [true, false] {
            pb.clearContents()
            pb.setData(Data(), forType: .png)
            bridge.poll()
            clock.now += 2
            bridge.poll()
            let before = sent.count
            if remoteWins { epoch += 1 }
            clock.now += remoteWins ? 1 : 11
            pb.setData(png, forType: .png)
            bridge.poll()
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.3))
            precondition(sent.count == before, "stale image replaced newer clipboard")
        }
        bridge.stop()
        let vm = mrdp_active_ipv4() == 0
            ? ClipboardSync(pasteboard: pb, vmGuest: { true }, uptime: { clock.now })
            : ClipboardSync(pasteboard: pb, uptime: { clock.now })
        defer { vm.stop() }
        for scenario in ["expiry", "clear", "remote", "replace"] {
            pb.clearContents()
            pb.setString("vm", forType: .string)
            vm.start()
            vm.poll()
            let offers = sent.count
            clock.now += 0.15
            pb.clearContents()
            vm.poll()
            clock.now += 43
            vm.poll()
            precondition(sent.count == offers && pb.string(forType: .string) == nil)
            switch scenario {
            case "clear": pb.clearContents()
            case "remote": epoch += 1
            case "replace":
                pb.clearContents()
                pb.setString("fresh", forType: .string)
            default: clock.now += 18
            }
            vm.poll()
            if scenario == "remote" {
                precondition(sent.count == offers)
            } else {
                precondition(sent.count == offers + 1 && sent.last?.0 == (scenario == "replace" ? "fresh" : nil))
            }
        }
        // Two clears between timer polls must not retain an intentionally deleted item.
        pb.clearContents()
        pb.setData(png, forType: .png)
        vm.poll()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
        precondition(sent.last?.1?.count == 48)
        clock.now += 0.15
        pb.clearContents()
        pb.clearContents()
        vm.poll()
        precondition(sent.last?.1 == nil && sent.last?.0 == nil, "double clear retained a screenshot")
        // A VM bridge can clear the board while the image is still converting.
        for replacement in [false, true] {
            pb.clearContents()
            pb.setData(tiff, forType: .tiff)
            vm.poll()
            let offers = sent.count
            pb.clearContents()
            vm.poll()
            if replacement {
                pb.setString("new", forType: .string)
                vm.poll()
            }
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            precondition(sent.count == offers + 1)
            if replacement {
                precondition(sent.last?.0 == "new")
            } else {
                precondition(sent.last?.1?.count == 48 && pb.types?.isEmpty != false)
                clock.now += 43
                vm.poll()
                precondition(sent.count == offers + 1)
            }
        }
        vm.stop()
        var activePID: pid_t = 100
        let gate = ClipboardSync(pasteboard: pb, foreground: { activePID })
        gate.start()
        var order: [Int] = []
        gate.setImageFromRemote(dib: dib, epoch: epoch)
        gate.deliver(paste: false) { if $0 { order.append(1) } }
        gate.deliver(paste: true) { ok in
            precondition(ok && pb.data(forType: .png) != nil)
            order.append(2)
        }
        gate.deliver(paste: false) { if $0 { order.append(3) } }
        precondition(order == [1])
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.5))
        precondition(order == [1, 2, 3])
        gate.setImageFromRemote(dib: dib, epoch: epoch)
        gate.deliver(paste: true) { if !$0 { order.append(6) } }
        gate.deliver(paste: false) { if $0 { order.append(7) } }
        activePID += 1
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.5))
        precondition(order == [1, 2, 3, 6, 7], "delayed paste leaked into a different application")
        gate.setImageFromRemote(dib: dib, epoch: epoch)
        order.removeAll()
        gate.deliver(paste: true) { if !$0 { order.append(8) } }
        gate.deliver(paste: false) { if $0 { order.append(9) } }
        precondition(order.isEmpty)
        gate.resetInput()
        gate.resetInput()
        precondition(order == [8, 9], "reset must cancel paste and drain release exactly once")
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.2))
        precondition(order == [8, 9])
        for stop in [false, true] {
            gate.setImageFromRemote(dib: dib, epoch: epoch)
            order.removeAll()
            gate.deliver(paste: true) { if !$0 { order.append(4) } }
            gate.deliver(paste: false) { if $0 { order.append(5) } }
            if stop { gate.stop() } else { gate.setFromRemote("newer") }
            precondition(order == [4, 5])
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.2))
            precondition(pb.string(forType: .string) == "newer" && order == [4, 5])
        }
        for mode in ["text", "image", "late", "expired", "otherApp", "twice", "remote", "lan", "hidden", "noCommand", "replace"] {
            let check = ClipboardSync(pasteboard: pb, vmGuest: { mode != "lan" },
                                      foreground: { activePID }, uptime: { clock.now })
            check.start()
            if mode != "noCommand" { check.beginRemoteCopy() }
            pb.clearContents()
            if mode == "image" { pb.setData(png, forType: .png) }
            else { pb.setString("sample", forType: .string) }
            if mode == "hidden" { pb.setData(Data(), forType: .init("org.nspasteboard.ConcealedType")) }
            check.poll()
            clock.now += mode == "late" ? 0.26 : 0.1
            pb.clearContents()
            check.poll()
            precondition(pb.types?.isEmpty == true)
            switch mode {
            case "expired": clock.now += 10
            case "otherApp": activePID += 1
            case "twice": pb.clearContents()
            case "remote": epoch += 1
            case "replace": pb.setString("new", forType: .string)
            default: break
            }
            check.prepareRemotePaste()
            switch mode {
            case "image": precondition(pb.data(forType: .png) == png)
            case "text": precondition(pb.string(forType: .string) == "sample")
            case "replace": precondition(pb.string(forType: .string) == "new")
            default: precondition(pb.types?.isEmpty == true, "unexpected recovery: \(mode)")
            }
            pb.clearContents()
            check.prepareRemotePaste()
            precondition(pb.types?.isEmpty == true)
            check.stop()
        }
        // 접속: Windows에 내용이 있으면 Mac 스크린샷을 알리지 않고, 비어 있으면 알린다.
        for owned in [true, false] {
            remoteOwned = owned
            pb.clearContents()
            pb.setData(png, forType: .png)
            let offers = sent.count
            let link = ClipboardSync(pasteboard: pb, vmGuest: { false }, foreground: { activePID })
            link.start()
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            precondition(sent.count == offers + (owned ? 0 : 1), "connect offer, owned \(owned)")
            // 접속한 뒤 새로 찍은 것은 언제나 알린다.
            pb.clearContents()
            pb.setData(tiff, forType: .tiff)
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            precondition(sent.count == offers + (owned ? 1 : 2), "fresh screenshot lost")
            link.stop()
        }
        // 접속하면서 딸려 온 Windows 내용: Mac에서 새로 복사한 것은 덮지 않고, 전부터 있던 것은 덮는다.
        for fresh in [true, false] {
            pb.clearContents()
            pb.setString("mac", forType: .string)
            let link = ClipboardSync(pasteboard: pb, vmGuest: { false }, foreground: { activePID }, uptime: { clock.now })
            if fresh { pb.clearContents(); pb.setString("mac", forType: .string) }
            link.start()
            expecting = true
            var pasted = ""
            link.deliver(paste: true) { if $0 { pasted = pb.string(forType: .string) ?? "-" } }
            expecting = false
            link.setFromRemote("win")
            precondition(pasted == (fresh ? "mac" : "win"), "connect, fresh \(fresh): \(pasted)")
            // 접속한 뒤 Windows에서 새로 복사하면 언제나 들어온다.
            clock.now += 3; epoch += 1
            link.setFromRemote("win 2")
            precondition(pb.string(forType: .string) == "win 2")
            // Mac에서 복사하고 끊었다가 다시 접속: 그대로 남고, 그 뒤 복사도 정상이다.
            link.stop()
            pb.clearContents(); pb.setString("away", forType: .string)
            link.start()
            link.setFromRemote("win 2")
            precondition(pb.string(forType: .string) == "away")
            link.stop()
        }
        remoteOwned = false
        // 접속 중: Mac에서 방금 복사했으면, 그 전에 요청한 Windows 내용이 늦게 와도 덮지 않는다.
        do {
            let link = ClipboardSync(pasteboard: pb, vmGuest: { false }, foreground: { activePID })
            link.start()
            pb.clearContents(); pb.setString("mac", forType: .string)
            link.setFromRemote("late")
            precondition(pb.string(forType: .string) == "mac" && sent.last?.0 == "mac")
            pb.clearContents(); pb.setData(png, forType: .png)
            link.setImageFromRemote(dib: dib, epoch: epoch)
            link.setFromRemote("late")
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            precondition(pb.data(forType: .png) == png && sent.last?.1?.count == 48)
            // 비워진 클립보드에는 Windows 내용이 들어간다.
            pb.clearContents()
            link.setFromRemote("win")
            precondition(pb.string(forType: .string) == "win")
            // 같은 그림을 두 번 알리면: 붙여넣기는 살고, 클립보드는 한 번만 쓴다.
            var pastes = 0
            link.setImageFromRemote(dib: dib, epoch: epoch)
            link.deliver(paste: true) { if $0 { pastes += 1 } }
            link.setImageFromRemote(dib: dib, epoch: epoch)
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            let written = pb.changeCount
            precondition(pastes == 1 && pb.data(forType: .png) != nil, "paste lost on a repeated image")
            link.setImageFromRemote(dib: dib, epoch: epoch)
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.4))
            precondition(pb.changeCount == written, "same image rewrote the pasteboard")
            // 서식·파일·앱 전용 복사는 건드리지 않고 바로 붙는다.
            for kind in [NSPasteboard.PasteboardType.rtf, .fileURL, .init("com.example.private")] {
                pb.clearContents()
                pb.setData(Data((kind == .fileURL ? "file:///etc/hosts" : "{\\rtf1 a}").utf8), forType: kind)
                let owner = pb.changeCount
                RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.15))
                var ok = false
                link.deliver(paste: true) { ok = $0 }
                precondition(ok && pb.changeCount == owner && pb.data(forType: kind) != nil)
            }
            link.stop()
        }
        // Windows에서 복사한 직후의 ⌘V: 내용이 올 때까지 기다렸다가 그것을 붙인다.
        for kind in ["image", "text", "same", "local", "never"] {
            pb.clearContents()
            pb.setString("old", forType: .string)
            let link = ClipboardSync(pasteboard: pb, vmGuest: { false }, foreground: { activePID })
            link.start()
            expecting = true
            var log: [String] = []
            link.deliver(paste: true) { ok in
                let what = pb.data(forType: .png) != nil ? "png" : pb.string(forType: .string) ?? "-"
                log.append(ok ? what : "skip")
            }
            expecting = false
            link.deliver(paste: false) { _ in log.append("up") }
            precondition(log.isEmpty, "\(kind): pasted before the Windows copy arrived")
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.2))
            precondition(log.isEmpty)
            switch kind {
            case "image": link.setImageFromRemote(dib: dib, epoch: epoch)
            case "text": link.setFromRemote("win")
            case "same": link.setFromRemote("old")
            case "local": pb.clearContents(); pb.setString("mac", forType: .string)
            default: ServerController.allowed = true
            }
            RunLoop.main.run(until: Date(timeIntervalSinceNow: kind == "never" ? 3 : 0.5))
            let want = ["image": "png", "text": "win", "same": "old", "local": "mac", "never": "skip"][kind]!
            precondition(log == [want, "up"], "\(kind): \(log)")
            ServerController.allowed = false
            link.stop()
        }
        precondition(ServerController.skipped == 1)
        print("PASS connect priority and paste right after a Windows copy")
        let quick = ClipboardSync(pasteboard: pb, vmGuest: { true }, uptime: { clock.now })
        quick.start()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.005))
        pb.clearContents()
        pb.setString("short lived", forType: .string)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.048))
        precondition(sent.last?.0 == "short lived")
        for superseded in [false, true] {
            pb.clearContents()
            pb.setData(Data(), forType: .string)
            let owner = pb.changeCount
            quick.poll()
            precondition(sent.last?.0 == nil)
            if superseded { epoch += 1 }
            pb.setString(text, forType: .string)
            precondition(pb.changeCount == owner)
            clock.now += 0.6
            quick.poll()
            precondition(sent.last?.0 == (superseded ? nil : text))
        }
        quick.stop()
        print("PASS short-lived VM copy and delayed text ownership")
        print("PASS isolated pasteboard, ordered paste, focus change, VM recovery and exclusions")
    }
}
