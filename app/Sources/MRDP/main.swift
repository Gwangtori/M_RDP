import AppKit

// 메뉴바 전용 앱 (Dock 아이콘 없음). Info.plist의 LSUIElement와 함께 동작한다.
MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = AppDelegate()
    app.delegate = delegate
    app.setActivationPolicy(.accessory)
    withExtendedLifetime(delegate) { app.run() }
}
