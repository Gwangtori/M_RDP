import CMRDPCore
import AppKit
import ServiceManagement

/// 메뉴바 아이콘과 패널. 상태 표시, 접속 정보, 옵션, 서버 제어를 맡는다.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private let server = ServerController()
    private let model = StatusModel()
    private let updater = Updater()
    private lazy var panel = StatusPanelController(model: model)

    private var ownsInstance = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        // 다른 M_RDP가 떠 있으면 메뉴바 아이콘을 만들기 전에 정리한다.
        if ProcessInfo.processInfo.environment["MRDP_SNAPSHOT"] == nil, !SingleInstance.claim() {
            NSApp.terminate(nil)
            return
        }
        ownsInstance = true
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.target = self
        statusItem.button?.action = #selector(togglePanel)
        server.onStateChange = { [weak self] _ in
            self?.updateIcon()
            self?.refreshModel()
        }
        wireModel()
        updateIcon()

        if let dir = ProcessInfo.processInfo.environment["MRDP_SNAPSHOT"] {
            renderSnapshots(to: URL(fileURLWithPath: dir))
            return
        }

        // 로그는 서버 시작 뒤에 남으므로, 로그인 항목 정리는 서버를 띄운 다음에 한다 (아래).
        Permissions.migrateStaleEntriesOnce()

        if Account.isConfigured { server.start() }
        // 서버가 로그를 연 뒤에 해야 결과가 로그에 남는다.
        LidSleep.restoreAtLaunch()
        LoginItem.sync()
        updater.startAutomaticChecks()
        // 권한이나 계정이 없으면 안내 창을 띄운다. 시스템 권한 대화상자는 사용자가 "허용…"을 누를 때만 뜬다.
        if !Account.isConfigured || !Permissions.allGranted {
            showSetup(.onboarding)
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        server.stop()
        // 먼저 떠 있던 M_RDP에 자리를 넘기고 꺼지는 경우에는 건드리지 않는다.
        if ownsInstance { LidSleep.releaseAtQuit() }
    }

    private func updateIcon() {
        let button = statusItem.button
        switch server.state {
        case .listening: button?.image = AppMark.menu(connected: false)
        case .connected: button?.image = AppMark.menu(connected: true)
        case .error, .needsAccount, .stopped:
            button?.image = NSImage(systemSymbolName: "exclamationmark.triangle", accessibilityDescription: "M_RDP")
        }
        // 새 버전이 있으면 메뉴바 아이콘 옆에 파란 점과 "업데이트"를 붙인다.
        if case .available = model.update {
            let t = NSMutableAttributedString(string: " ●", attributes: [
                .foregroundColor: NSColor.systemBlue, .font: NSFont.systemFont(ofSize: 9),
                .baselineOffset: 3,
            ])
            statusItem.button?.attributedTitle = t
            statusItem.button?.imagePosition = .imageLeading
            statusItem.button?.toolTip = "M_RDP 새 버전이 있습니다 — 눌러서 업데이트"
        } else {
            statusItem.button?.title = ""
            statusItem.button?.imagePosition = .imageOnly
            statusItem.button?.toolTip = "M_RDP"
        }
    }

    // MARK: 패널

    @objc private func togglePanel() {
        if !panel.isShown { refreshModel() }
        panel.toggle(below: statusItem.button)
    }

    private func refreshModel() {
        model.state = server.state
        model.port = server.port
        model.host = NetworkInfo.localHostName
        model.ips = NetworkInfo.ipv4Addresses
        model.username = Account.username
        model.screenOK = Permissions.screenRecording
        model.axOK = Permissions.accessibility
        model.accountOK = Account.isConfigured
        model.isKorean = InputSourceSwitcher.isKoreanActive
        model.fingerprint = server.certFingerprint
        model.rightAltIsHangul = ServerController.rightAltIsHangul
        model.sendCursorShape = ServerController.sendCursorShape
        model.launchAtLogin = LoginItem.isEnabled || LoginItem.needsApproval
        model.loginNeedsApproval = LoginItem.needsApproval
        model.lidSleepDisabled = LidSleep.isDisabled
        if panel.isShown { DispatchQueue.main.async { [weak self] in self?.panel.fitSize() } }
    }

    private func wireModel() {
        model.onRightAlt = { [weak self] on in
            ServerController.rightAltIsHangul = on
            self?.server.restart()
        }
        model.onCursorShape = { [weak self] on in
            ServerController.sendCursorShape = on
            self?.server.restart()
        }
        updater.onChange = { [weak self] st in
            self?.model.update = st
            self?.updateIcon()
            self?.panel.fitSize()
        }
        model.onFillHeight = { on in
            ServerController.fillHeight = on
            mrdp_set_fill_height(on)
        }
        model.onSendVideo = { on in
            ServerController.sendVideo = on
            ServerController.log("움직이는 화면 H.264: \(on)")
        }
        model.onMatchResolution = { [weak self] on in
            self?.server.setMatchResolution(on)
        }
        model.onClipboard = { [weak self] on in
            self?.server.setClipboardSync(on)
        }
        model.onPreventSleep = { [weak self] on in
            ServerController.preventSleep = on
            self?.server.applyPowerSettings()
        }
        model.onLidSleep = { [weak self] on in
            Task { @MainActor in
                let result = await LidSleep.set(on)
                if case .done = result { LidSleep.wanted = on }
                if case .failed(let why) = result { ServerController.log("덮어도 잠자기 안 함 설정 실패: \(why)") }
                // 취소·실패하면 토글을 실제 상태로 되돌린다.
                self?.model.lidSleepDisabled = LidSleep.isDisabled
                ServerController.log("덮어도 잠자기 안 함: \(LidSleep.isDisabled)")
            }
        }
        model.onKeepDisplayOn = { [weak self] on in
            ServerController.keepDisplayOn = on
            self?.server.applyPowerSettings()
        }
        model.onAllowExternal = { on in
            ServerController.allowExternal = on
        }
        model.onCheckUpdate = { [weak self] in
            guard let self else { return }
            Task { await self.updater.check(userInitiated: true) }
        }
        model.onInstallUpdate = { [weak self] in
            guard let self else { return }
            Task { await self.updater.install() }
        }
        model.onLaunchAtLogin = { [weak self] on in
            LoginItem.set(on)
            self?.refreshModel()
        }
        model.onSetup = { [weak self] in
            self?.panel.close()
            self?.showSetup(.onboarding)
        }
        model.onEditAccount = { [weak self] in
            self?.panel.close()
            self?.showSetup(Account.isConfigured ? .editAccount : .onboarding)
        }
        model.onToggleInput = { [weak self] in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                if InputSourceSwitcher.toggle() == nil { NSSound.beep() }
                self?.model.isKorean = InputSourceSwitcher.isKoreanActive
            }
        }
        model.onOpenLog = { [weak self] in
            self?.panel.close()
            if FileManager.default.fileExists(atPath: ServerController.logURL.path) {
                NSWorkspace.shared.open(ServerController.logURL)
            } else {
                NSSound.beep()
            }
        }
        model.onRefreshScreen = { mrdp_refresh_screen() }
        model.onRestart = { [weak self] in self?.server.restart() }
        model.onQuit = { NSApp.terminate(nil) }
    }

    // MARK: 설정 창

    private var setupWindow: SetupWindowController?

    private func showSetup(_ mode: SetupModel.Mode) {
        if let w = setupWindow, w.model.mode == mode { w.present(); return }
        setupWindow?.close()
        let w = SetupWindowController(
            mode: mode,
            onSave: { [weak self] name, pw in
                Account.save(username: name, password: pw)
                guard let self else { return }
                if self.server.state == .stopped || self.server.state == .needsAccount {
                    self.server.start()
                } else {
                    self.server.updateCredentials()
                }
                self.refreshModel()
            },
            onClose: { [weak self] in
                guard let self else { return }
                self.setupWindow = nil
                if !Account.isConfigured { self.server.start() } // needsAccount 상태로 표시
                self.refreshModel()
            }
        )
        setupWindow = w
        w.present()
    }

    /// 디자인 확인용: 각 화면을 PNG로 저장하고 종료한다. (MRDP_SNAPSHOT=폴더)
    private func renderSnapshots(to dir: URL) {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        // 메뉴바 패널: 상태별
        refreshModel()
        let panelShots: [(String, (StatusModel) -> Void)] = [
            ("p1-listening", { $0.state = .listening; $0.screenOK = true; $0.axOK = true; $0.accountOK = true }),
            ("p4-update", { $0.state = .listening; $0.update = .available(version: "0.3.0") }),
            ("p2-connected", { $0.update = .idle; $0.state = .connected; $0.screenOK = true; $0.axOK = true; $0.accountOK = true }),
            ("p3-needs-setup", { $0.state = .needsAccount; $0.screenOK = false; $0.axOK = true; $0.accountOK = false }),
        ]
        for (name, setup) in panelShots {
            setup(model)
            panel.snapshot(to: dir.appendingPathComponent("\(name).png"))
        }

        let shots: [(String, SetupModel.Mode, (SetupModel) -> Void)] = [
            ("1-permissions", .onboarding, { $0.page = .permissions; $0.screenOK = true; $0.axOK = false }),
            ("2-account", .onboarding, { $0.page = .account }),
            ("2b-account-error", .onboarding, { $0.page = .account; $0.password = "1234"; $0.confirm = "12"; $0.triedSave = true }),
            ("3-done", .onboarding, { $0.page = .done }),
            ("4-edit", .editAccount, { _ in }),
        ]
        var i = 0
        func next() {
            guard i < shots.count else { NSApp.terminate(nil); return }
            let (name, mode, setup) = shots[i]; i += 1
            let w = SetupWindowController(mode: mode, onSave: { _, _ in }, onClose: {})
            setup(w.model)
            w.present()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) {
                w.snapshot(to: dir.appendingPathComponent("\(name).png"))
                w.close()
                next()
            }
        }
        next()
    }

    // MARK: 도우미

}
