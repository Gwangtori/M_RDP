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

    private func poll() {
        let pb = NSPasteboard.general
        guard pb.changeCount != lastChange else { return }
        lastChange = pb.changeCount
        // 비밀번호 관리자 등이 "숨김"으로 표시한 항목은 보내지 않는다.
        let concealed = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")
        if pb.types?.contains(concealed) == true { return }
        guard let text = pb.string(forType: .string), !text.isEmpty, text.utf8.count <= maxLength else { return }
        ServerController.log("클립보드: Mac 복사 감지 \(text.count)자 → Windows에 알림")
        text.withCString { mrdp_clipboard_set_local_text($0) }
    }
}
