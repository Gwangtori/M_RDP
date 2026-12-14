import Foundation
import ServiceManagement

/// 로그인 시 자동 실행.
///
/// 설치된 앱 번들을 등록해 시스템 설정에서도 번들 아이콘을 사용한다.
/// 기존 실행 파일 방식은 앱 등록이 확인된 뒤에만 정리한다.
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

    private static var hasLegacyItem: Bool {
        guard let d = NSDictionary(contentsOf: plistURL),
              let args = d["ProgramArguments"] as? [String] else { return false }
        return args.first == installedExecutable
    }

    static var isEnabled: Bool { SMAppService.mainApp.status == .enabled || hasLegacyItem }
    static var needsApproval: Bool { SMAppService.mainApp.status == .requiresApproval }

    private static var isInstalledCopy: Bool {
        Bundle.main.executableURL?.path == installedExecutable
    }

    /// 앱이 켜질 때 호출: 사용자 선택에 맞춰 등록 상태를 맞춘다.
    static func sync() {
        guard isInstalledCopy else { return }
        if UserDefaults.standard.bool(forKey: "loginBundleRegistered"), !hasLegacyItem {
            // 시스템 설정에서 직접 끈 선택도 유지한다.
            wanted = isEnabled || needsApproval
            return
        }
        apply(wanted)
    }

    /// 사용자가 스위치를 바꿨을 때
    static func set(_ on: Bool) {
        wanted = on
        apply(on)
    }

    private static func apply(_ on: Bool) {
        guard isInstalledCopy else { return }
        let service = SMAppService.mainApp
        do {
            if on {
                if service.status != .enabled && !needsApproval { try service.register() }
                if service.status == .enabled {
                    UserDefaults.standard.set(true, forKey: "loginBundleRegistered")
                    if hasLegacyItem { try FileManager.default.removeItem(at: plistURL) }
                }
            } else {
                if service.status == .enabled || needsApproval { try service.unregister() }
                if hasLegacyItem { try FileManager.default.removeItem(at: plistURL) }
            }
        } catch {
            ServerController.log("로그인 항목 설정 실패: \(error.localizedDescription)")
        }
        ServerController.log("로그인 항목: 원함=\(on), 번들=\(service.status == .enabled), 기존=\(hasLegacyItem), 승인 대기=\(needsApproval)")
    }
}
