import CoreGraphics
import Foundation
import IOKit

/// 덮개가 닫히고 보여 줄 화면이 하나도 없으면 가상 화면을 만들고, 덮개를 열거나 외부 모니터가 생기면 없앤다.
/// 서버가 켜져 있는 동안 2초마다 확인한다.
@MainActor
final class LidWatcher {
    private let virtual = VirtualDisplay()
    private var timer: Timer?
    /// 옛 가상 화면이 목록에서 사라질 때까지 확인을 미룬다 (외부 모니터로 잘못 보지 않게).
    private var checkAfter = 0.0
    /// 가상 화면을 만든 직후
    var onCreate: (() -> Void)?

    /// 덮개를 열었을 때 내장 화면의 포인트 크기를 기억해 두고 가상 화면을 같은 크기로 만든다.
    private static var rememberedSize: (Int, Int) {
        get {
            let d = UserDefaults.standard
            let w = d.integer(forKey: "builtinPointWidth"), h = d.integer(forKey: "builtinPointHeight")
            return w > 0 && h > 0 ? (w, h) : (1512, 982)
        }
        set {
            UserDefaults.standard.set(newValue.0, forKey: "builtinPointWidth")
            UserDefaults.standard.set(newValue.1, forKey: "builtinPointHeight")
        }
    }

    func start() {
        guard timer == nil else { return }
        check()
        timer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.check() }
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
        if virtual.displayID != nil {
            virtual.destroy()
            ServerController.log("가상 화면 없앰 (서버 정지)")
        }
    }

    /// 가상 화면을 쓰는 중이면 새로 만든다. 만들었으면 true.
    func rebuild() -> Bool {
        guard timer != nil, virtual.displayID != nil else { return false }
        let (w, h) = Self.rememberedSize
        guard virtual.replace(width: w, height: h) else {
            ServerController.log("가상 화면을 다시 만들지 못함")
            return false
        }
        checkAfter = ProcessInfo.processInfo.systemUptime + 3
        return true
    }

    private func check() {
        guard ProcessInfo.processInfo.systemUptime >= checkAfter else { return }
        let ours = virtual.displayID
        let displays = Self.activeDisplays().filter { $0 != ours }
        if let builtin = displays.first(where: { CGDisplayIsBuiltin($0) != 0 }) {
            let b = CGDisplayBounds(builtin)
            if b.width > 0 && b.height > 0 { Self.rememberedSize = (Int(b.width), Int(b.height)) }
        }
        let need = Self.lidClosed && displays.isEmpty
        if need && ours == nil {
            let (w, h) = Self.rememberedSize
            if virtual.create(width: w, height: h) {
                ServerController.log("덮개 닫힘: 가상 화면 만듦 \(w)x\(h)")
                onCreate?()
            } else {
                ServerController.log("덮개 닫힘: 가상 화면을 만들지 못함")
            }
        } else if !need && ours != nil {
            virtual.destroy()
            ServerController.log(Self.lidClosed ? "외부 화면 연결됨: 가상 화면 없앰" : "덮개 열림: 가상 화면 없앰")
        }
    }

    static func activeDisplays() -> [CGDirectDisplayID] {
        var n: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &n)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
        CGGetActiveDisplayList(n, &ids, &n)
        return Array(ids.prefix(Int(n)))
    }

    /// IOPMrootDomain의 AppleClamshellState (덮개가 닫혀 있으면 true)
    static var lidClosed: Bool {
        let root = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOPMrootDomain"))
        guard root != 0 else { return false }
        defer { IOObjectRelease(root) }
        let v = IORegistryEntryCreateCFProperty(root, "AppleClamshellState" as CFString, kCFAllocatorDefault, 0)
        return (v?.takeRetainedValue() as? Bool) ?? false
    }
}
