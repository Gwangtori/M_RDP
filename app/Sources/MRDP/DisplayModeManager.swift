import CoreGraphics
import Foundation

/// 접속하는 동안 Mac 화면 해상도를 Windows 창에 맞게 바꾸고, 끝나면 되돌린다.
/// 크기를 맞추면 확대·축소 없이 1:1로 보내서 글자가 선명하다.
/// 바꾼 해상도는 이번 로그인 세션에만 적용된다(재부팅·로그아웃하면 원래대로).
@MainActor
enum DisplayModeManager {
    /// [w, h, pixelW, pixelH, hz, vendor, model, serial] — 뒤의 셋은 어느 화면의 해상도인지.
    /// (예전 버전은 앞의 다섯만 저장했다. 그때는 기본 화면으로 본다.)
    private static let savedKey = "originalDisplayMode"
    private static var display: CGDirectDisplayID { CGMainDisplayID() }

    private static func allModes(_ id: CGDirectDisplayID? = nil) -> [CGDisplayMode] {
        let id = id ?? display
        let opts = [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary
        return (CGDisplayCopyAllDisplayModes(id, opts) as? [CGDisplayMode] ?? []).filter { $0.isUsableForDesktopGUI() }
    }

    private static func identity(_ id: CGDirectDisplayID) -> [Int] {
        [Int(CGDisplayVendorNumber(id)), Int(CGDisplayModelNumber(id)), Int(CGDisplaySerialNumber(id))]
    }

    /// 해상도를 바꿔 둔 화면을 지금 켜진 화면들 중에서 찾는다 (덮개를 닫아 꺼져 있으면 nil).
    private static func savedDisplay(_ v: [Int]) -> CGDirectDisplayID? {
        guard v.count >= 8 else { return display }
        var n: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &n)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
        CGGetActiveDisplayList(n, &ids, &n)
        return ids.prefix(Int(n)).first { identity($0) == Array(v[5..<8]) }
    }

    /// 쓸 수 있는 해상도들 (포인트, 중복 없음)
    static func availableSizes() -> [(Int, Int)] {
        var seen = Set<String>()
        return allModes().compactMap { m in
            seen.insert("\(m.width)x\(m.height)").inserted ? (m.width, m.height) : nil
        }
    }

    /// 지금 해상도를 기억하고 w×h(포인트)로 바꾼다.
    @discardableResult
    static func switchTo(width: Int, height: Int) -> Bool {
        guard let cur = CGDisplayCopyDisplayMode(display) else { return false }
        if cur.width == width && cur.height == height { return true }
        let candidates = allModes().filter { $0.width == width && $0.height == height }
        // Retina(2배) 모드를 먼저, 그다음 지금과 같은 주사율
        guard let target = candidates.max(by: { score($0, cur) < score($1, cur) }) else { return false }
        if UserDefaults.standard.array(forKey: savedKey) == nil {
            UserDefaults.standard.set([cur.width, cur.height, cur.pixelWidth, cur.pixelHeight, Int(cur.refreshRate.rounded())]
                                      + identity(display), forKey: savedKey)
        }
        let ok = apply(target, on: display)
        ServerController.log("화면 해상도: \(cur.width)x\(cur.height) → \(width)x\(height) \(ok ? "성공" : "실패")")
        return ok
    }

    /// 기억해 둔 원래 해상도로 되돌린다. 그 화면이 꺼져 있거나(덮개 닫힘) 바꾸기에 실패하면
    /// 기억을 지우지 않고 남겨 두었다가, 화면 구성이 바뀔 때 다시 시도한다.
    static func restore() {
        guard let v = UserDefaults.standard.array(forKey: savedKey) as? [Int], v.count >= 5 else { return }
        guard let id = savedDisplay(v) else {
            ServerController.log("화면 해상도 되돌리기 미룸: 원래 화면이 꺼져 있음")
            return
        }
        let modes = allModes(id)
        let m = modes.first {
            $0.width == v[0] && $0.height == v[1] && $0.pixelWidth == v[2] && $0.pixelHeight == v[3]
                && Int($0.refreshRate.rounded()) == v[4]
        } ?? modes.first { $0.width == v[0] && $0.height == v[1] && $0.pixelWidth == v[2] }
        guard let m else {
            // 그 화면에 원래 모드가 없다 (다른 화면으로 바뀐 경우 등). 계속 들고 있어 봐야 소용없다.
            UserDefaults.standard.removeObject(forKey: savedKey)
            ServerController.log("화면 해상도 되돌리기 포기: \(v[0])x\(v[1]) 모드가 없음")
            return
        }
        if let cur = CGDisplayCopyDisplayMode(id), cur.width == v[0], cur.height == v[1], cur.pixelWidth == v[2] {
            UserDefaults.standard.removeObject(forKey: savedKey)
            return
        }
        let ok = apply(m, on: id)
        if ok { UserDefaults.standard.removeObject(forKey: savedKey) }
        ServerController.log("화면 해상도 되돌림: \(v[0])x\(v[1]) \(ok ? "성공" : "실패 (다음에 다시 시도)")")
    }

    /// 되돌릴 해상도가 남아 있는지 (화면 구성이 바뀔 때 다시 시도할지 판단)
    static var hasPendingRestore: Bool { UserDefaults.standard.array(forKey: savedKey) != nil }

    private static func score(_ m: CGDisplayMode, _ cur: CGDisplayMode) -> Int {
        var s = 0
        if m.pixelWidth == m.width * 2 { s += 10 }
        if Int(m.refreshRate.rounded()) == Int(cur.refreshRate.rounded()) { s += 5 }
        return s
    }

    private static func apply(_ mode: CGDisplayMode, on id: CGDirectDisplayID) -> Bool {
        var cfg: CGDisplayConfigRef?
        guard CGBeginDisplayConfiguration(&cfg) == .success, let cfg else { return false }
        CGConfigureDisplayWithDisplayMode(cfg, id, mode, nil)
        return CGCompleteDisplayConfiguration(cfg, .forSession) == .success
    }
}
