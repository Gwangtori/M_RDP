import Foundation
import ServiceManagement

/// 로그인 시 자동 실행.
///
/// ~/Library/LaunchAgents/com.mrdp.agent.plist 로 등록한다. SMAppService(로그인 항목 API)는
/// 임시 서명 앱에서 예전 경로 기록이 남아 있으면 "Operation not permitted"로 거부해서 쓰지 않는다.
/// 사용자의 선택(기본 켜짐)은 UserDefaults에 두고, 앱이 켜질 때마다 /Applications 설치본 기준으로 다시 맞춘다.
@MainActor
enum LoginItem {
    private static let key = "launchAtLogin"
    private static let label = "com.mrdp.agent"

    private static var plistURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents/\(label).plist")
    }

    /// 설치본 실행 파일 경로
    private static let installedExecutable = "/Applications/M_RDP.app/Contents/MacOS/MRDP"

    /// 사용자가 원하는 상태
    static var wanted: Bool {
        get { UserDefaults.standard.object(forKey: key) as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: key) }
    }

    static var isEnabled: Bool {
        guard let d = NSDictionary(contentsOf: plistURL),
              let args = d["ProgramArguments"] as? [String] else { return false }
        return args.first == installedExecutable
    }

    /// 예전 방식 호환용 (이제 허용 대기 상태는 없음)
    static var needsApproval: Bool { false }

    private static var isInstalledCopy: Bool {
        Bundle.main.bundleURL.path.hasPrefix("/Applications/")
    }

    /// 앱이 켜질 때 호출: 사용자 선택에 맞춰 등록 상태를 맞춘다.
    static func sync() {
        // 예전 버전이 SMAppService로 등록한 항목은 정리한다 (경로가 꼬여 있을 수 있음).
        try? SMAppService.mainApp.unregister()
        guard isInstalledCopy else { return }
        apply(wanted)
    }

    /// 사용자가 스위치를 바꿨을 때
    static func set(_ on: Bool) {
        wanted = on
        apply(on)
    }

    private static func apply(_ on: Bool) {
        let fm = FileManager.default
        if on {
            let plist: [String: Any] = [
                "Label": label,
                "ProgramArguments": [installedExecutable],
                "RunAtLoad": true,
                "KeepAlive": false,
                "LimitLoadToSessionType": "Aqua",
                "ProcessType": "Interactive",
            ]
            do {
                try fm.createDirectory(at: plistURL.deletingLastPathComponent(), withIntermediateDirectories: true)
                let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
                try data.write(to: plistURL, options: .atomic)
            } catch {
                ServerController.log("로그인 항목 등록 실패: \(error.localizedDescription)")
            }
        } else {
            try? fm.removeItem(at: plistURL)
        }
        ServerController.log("로그인 항목: 원함=\(on), 등록됨=\(isEnabled)")
    }
}
