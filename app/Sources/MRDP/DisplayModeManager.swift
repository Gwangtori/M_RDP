import CoreGraphics
import Foundation

/// 접속하는 동안 Mac 화면 해상도를 Windows 창에 맞게 바꾸고, 끝나면 되돌린다.
/// 크기를 맞추면 확대·축소 없이 1:1로 보내서 글자가 선명하다.
/// 바꾼 해상도는 이번 로그인 세션에만 적용된다(재부팅·로그아웃하면 원래대로).
@MainActor
enum DisplayModeManager {
    private static let savedKey = "originalDisplayMode" // [w, h, pixelW, pixelH, hz]
    private static var display: CGDirectDisplayID { CGMainDisplayID() }

    private static func allModes() -> [CGDisplayMode] {
        let opts = [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary
        return (CGDisplayCopyAllDisplayModes(display, opts) as? [CGDisplayMode] ?? []).filter { $0.isUsableForDesktopGUI() }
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
            UserDefaults.standard.set([cur.width, cur.height, cur.pixelWidth, cur.pixelHeight, Int(cur.refreshRate.rounded())],
                                      forKey: savedKey)
        }
        let ok = apply(target)
        ServerController.log("화면 해상도: \(cur.width)x\(cur.height) → \(width)x\(height) \(ok ? "성공" : "실패")")
        return ok
    }

    /// 기억해 둔 원래 해상도로 되돌린다.
    static func restore() {
        guard let v = UserDefaults.standard.array(forKey: savedKey) as? [Int], v.count == 5 else { return }
        UserDefaults.standard.removeObject(forKey: savedKey)
        let m = allModes().first {
            $0.width == v[0] && $0.height == v[1] && $0.pixelWidth == v[2] && $0.pixelHeight == v[3]
                && Int($0.refreshRate.rounded()) == v[4]
        } ?? allModes().first { $0.width == v[0] && $0.height == v[1] && $0.pixelWidth == v[2] }
        guard let m else { return }
        let ok = apply(m)
        ServerController.log("화면 해상도 되돌림: \(v[0])x\(v[1]) \(ok ? "성공" : "실패")")
    }

    private static func score(_ m: CGDisplayMode, _ cur: CGDisplayMode) -> Int {
        var s = 0
        if m.pixelWidth == m.width * 2 { s += 10 }
        if Int(m.refreshRate.rounded()) == Int(cur.refreshRate.rounded()) { s += 5 }
        return s
    }

    private static func apply(_ mode: CGDisplayMode) -> Bool {
        var cfg: CGDisplayConfigRef?
        guard CGBeginDisplayConfiguration(&cfg) == .success, let cfg else { return false }
        CGConfigureDisplayWithDisplayMode(cfg, display, mode, nil)
        return CGCompleteDisplayConfiguration(cfg, .forSession) == .success
    }
}
