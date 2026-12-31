// 가상 화면을 잠깐 만들어 macOS가 실제 화면으로 인식하고 캡처 목록에 넣는지 확인한다.
// 실행: sh app/Tests/VirtualDisplay/run.sh  (약 3초 동안 화면이 하나 더 생겼다가 사라짐)
import CoreGraphics
import Foundation
import ScreenCaptureKit

func active() -> [CGDirectDisplayID] {
    var n: UInt32 = 0
    CGGetActiveDisplayList(0, nil, &n)
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
    CGGetActiveDisplayList(n, &ids, &n)
    return ids
}

@main struct Test {
    @MainActor static func main() async {
        let before = active()
        let v = VirtualDisplay()
        precondition(v.create(width: 1512, height: 982), "가상 화면을 만들지 못함")
        let id = v.displayID!
        try? await Task.sleep(for: .seconds(2))
        let during = active()
        precondition(during.contains(id), "활성 화면 목록에 없음: \(during)")
        let b = CGDisplayBounds(id)
        let mode = CGDisplayCopyDisplayMode(id)
        print("가상 화면 \(id): \(Int(b.width))x\(Int(b.height)) 포인트, \(mode?.pixelWidth ?? 0)x\(mode?.pixelHeight ?? 0) 픽셀")
        if CGPreflightScreenCaptureAccess() {
            let content = try! await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            let d = content.displays.first { $0.displayID == id }
            precondition(d != nil, "캡처 목록(SCShareableContent)에 없음")
            let cfg = SCStreamConfiguration()
            cfg.width = d!.width; cfg.height = d!.height
            let img = try! await SCScreenshotManager.captureImage(contentFilter: SCContentFilter(display: d!, excludingWindows: []), configuration: cfg)
            print("캡처 성공: \(img.width)x\(img.height)")
        } else {
            print("이 프로세스에 화면 기록 권한이 없어 캡처는 건너뜀")
        }
        // 새로 만들기: 새 화면이 켜지고 옛 화면은 사라져야 한다.
        precondition(v.replace(width: 1512, height: 982), "가상 화면을 다시 만들지 못함")
        let next = v.displayID!
        try? await Task.sleep(for: .seconds(2))
        precondition(next != id && active().contains(next) && !active().contains(id), "바뀌지 않음: \(active())")
        v.destroy()
        try? await Task.sleep(for: .seconds(1))
        precondition(!active().contains(next), "없앤 뒤에도 남아 있음")
        precondition(Set(active()) == Set(before), "원래 화면 구성으로 돌아오지 않음")
        print("OK")
    }
}
