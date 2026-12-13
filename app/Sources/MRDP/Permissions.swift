import AppKit
import ApplicationServices
import CoreGraphics
import ScreenCaptureKit

/// 서버 동작에 필요한 macOS 권한(TCC) 확인과 요청.
///
/// 두 가지 함정을 처리한다.
/// 1. 화면 기록: `CGPreflightScreenCaptureAccess()`는 앱이 켜질 때 값을 기억해서, 시스템 설정에서 켜도
///    앱을 다시 열기 전까지 false를 돌려준다. → ScreenCaptureKit으로 실제 상태를 확인하고, 켜졌으면 앱을 다시 연다.
/// 2. 예전 빌드의 권한 항목: 0.2.3 이전 빌드는 서명이 빌드마다 달라서, 시스템 설정의 "켜짐" 항목이
///    새 앱과 맞지 않을 수 있다. → 한 번 요청했는데도 허용이 안 되어 있으면 그 항목을 지우고 새로 요청한다.
@MainActor
enum Permissions {
    private static var bundleID: String { Bundle.main.bundleIdentifier ?? "com.mrdp.agent" }
    private static let screenRequestedKey = "screenRecordingRequested"
    private static let axRequestedKey = "accessibilityRequested"

    /// 실시간 확인으로 허용된 것을 알았으면 true (앱 재시작 전까지 유지)
    private(set) static var screenGrantedLive = false

    /// 화면 기록 권한 (화면 캡처용)
    static var screenRecording: Bool { screenGrantedLive || CGPreflightScreenCaptureAccess() }

    /// 프로세스가 켜질 때 기억한 값. 이게 false인데 실제로는 허용되어 있으면 재시작이 필요하다.
    static var screenRecordingEffective: Bool { CGPreflightScreenCaptureAccess() }

    /// 손쉬운 사용 권한 (키보드·마우스 입력 주입용). 이 값은 바로 반영된다.
    static var accessibility: Bool { AXIsProcessTrusted() }

    static var allGranted: Bool { screenRecording && accessibility }

    /// 사용자가 한 번이라도 "허용…"을 눌렀는지 (그 전에는 실시간 확인을 하지 않는다: 시스템 창이 먼저 뜨지 않게)
    static var screenRequested: Bool { UserDefaults.standard.bool(forKey: screenRequestedKey) }

    static func requestScreenRecording() {
        if screenRequested && !screenRecording {
            // 예전 빌드의 항목이 남아 있으면 새 앱에 적용되지 않는다 → 지우고 다시 묻는다.
            resetTCC("ScreenCapture")
        }
        UserDefaults.standard.set(true, forKey: screenRequestedKey)
        if !CGRequestScreenCaptureAccess() {
            openSettings("Privacy_ScreenCapture")
        }
    }

    static func requestAccessibility() {
        if UserDefaults.standard.bool(forKey: axRequestedKey) && !accessibility {
            resetTCC("Accessibility")
        }
        UserDefaults.standard.set(true, forKey: axRequestedKey)
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        if !AXIsProcessTrustedWithOptions([key: true] as CFDictionary) {
            openSettings("Privacy_Accessibility")
        }
    }

    /// 서명 방식이 바뀐 빌드(0.2.4)부터 한 번만: 허용 안 된 권한의 예전 항목을 지운다.
    /// 허용 안 된 것만 지우므로 잃는 것은 없고, 다음 "허용…"에서 새 앱 기준으로 다시 등록된다.
    static func migrateStaleEntriesOnce() {
        let key = "tccMigratedForStableSigning"
        guard !UserDefaults.standard.bool(forKey: key) else { return }
        UserDefaults.standard.set(true, forKey: key)
        if !CGPreflightScreenCaptureAccess() { resetTCC("ScreenCapture") }
        if !AXIsProcessTrusted() { resetTCC("Accessibility") }
    }

    /// ScreenCaptureKit에 직접 물어서 지금 실제로 허용되어 있는지 확인한다.
    static func checkScreenRecordingLive() async -> Bool {
        if CGPreflightScreenCaptureAccess() { return true }
        do {
            _ = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            screenGrantedLive = true
            return true
        } catch {
            return false
        }
    }

    /// 이 앱의 권한 항목만 지운다 (관리자 권한 불필요).
    private static func resetTCC(_ service: String) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/tccutil")
        p.arguments = ["reset", service, bundleID]
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try? p.run()
        p.waitUntilExit()
    }

    private static func openSettings(_ anchor: String) {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") {
            NSWorkspace.shared.open(url)
        }
    }
}

/// 앱을 새로 띄우고 지금 프로세스는 끝낸다 (화면 기록 권한을 적용하려면 필요).
@MainActor
enum AppRelauncher {
    static func relaunch() {
        let cfg = NSWorkspace.OpenConfiguration()
        cfg.createsNewApplicationInstance = true
        cfg.arguments = [SingleInstance.relaunchFlag]
        NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: cfg) { _, _ in
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
    }
}

/// M_RDP는 한 번에 하나만 실행한다 (두 개가 뜨면 3389 포트를 두고 다툰다).
/// 다른 M_RDP가 이미 실행 중이면 /Applications에 있는 쪽을 남긴다.
@MainActor
enum SingleInstance {
    static let relaunchFlag = "--mrdp-relaunch"

    /// 계속 실행해도 되면 true. false면 호출한 쪽이 바로 종료해야 한다.
    static func claim() -> Bool {
        let me = NSRunningApplication.current
        let id = Bundle.main.bundleIdentifier ?? "com.mrdp.agent"
        func others() -> [NSRunningApplication] {
            NSRunningApplication.runningApplications(withBundleIdentifier: id)
                .filter { $0.processIdentifier != me.processIdentifier && !$0.isTerminated }
        }

        // 앱이 스스로 다시 연 경우: 예전 프로세스가 끝날 때까지 기다린다.
        if CommandLine.arguments.contains(relaunchFlag) {
            waitUntilGone(others, seconds: 5)
        }

        let running = others()
        guard !running.isEmpty else { return true }

        let inApplications: (URL?) -> Bool = { $0?.path.hasPrefix("/Applications/") == true }
        if inApplications(Bundle.main.bundleURL) {
            // 나는 설치본, 다른 건 빌드 폴더 등 다른 위치 → 그쪽을 끈다.
            let strays = running.filter { !inApplications($0.bundleURL) }
            guard strays.count == running.count else { return false } // 설치본이 이미 떠 있음
            strays.forEach { $0.terminate() }
            waitUntilGone(others, seconds: 2)
            others().forEach { $0.forceTerminate() }
            waitUntilGone(others, seconds: 1)
            return true
        }
        // 나는 설치본이 아님 → 이미 떠 있는 쪽에 양보한다.
        running.first?.activate()
        return false
    }

    private static func waitUntilGone(_ others: () -> [NSRunningApplication], seconds: Double) {
        let deadline = Date().addingTimeInterval(seconds)
        while !others().isEmpty && Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.1))
        }
    }
}
