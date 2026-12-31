import AppKit
import CMRDPCore
import IOKit.pwr_mgt

/// 서버 코어(Rust)와 macOS 기능(캡처, 커서, 한/영, Caps Lock, 잠자기 방지)을 묶는다.
@MainActor
final class ServerController {
    enum State: Equatable {
        case stopped
        case needsAccount
        case listening
        case connected
        case error(String)
    }

    private(set) var state: State = .stopped {
        didSet { onStateChange?(state) }
    }
    var onStateChange: ((State) -> Void)?

    private let capturer = ScreenCapturer()
    private let lid = LidWatcher()
    private let cursor = CursorWatcher()
    private var systemSleepAssertion: IOPMAssertionID = 0
    private var displaySleepAssertion: IOPMAssertionID = 0
    private var userActivityAssertion: IOPMAssertionID = 0
    /// 화면을 깨우고 결과를 기다리는 중
    private var waking = false
    private var observers: [NSObjectProtocol] = []

    let port: UInt16 = 3389

    static var dataDir: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return base.appendingPathComponent("M_RDP", isDirectory: true)
    }

    static var logURL: URL { dataDir.appendingPathComponent("mrdp.log") }

    // MARK: 설정 (UserDefaults)

    static var fillHeight: Bool {
        get { UserDefaults.standard.object(forKey: "fillHeight") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "fillHeight") }
    }

    /// 크게 움직이는 화면을 H.264 영상으로 보낸다. 받는 앱에 따라 화면이 잘못 나올 수 있어 기본은 꺼짐.
    static var sendVideo: Bool {
        get { UserDefaults.standard.object(forKey: "sendVideo") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "sendVideo"); mrdp_set_video(newValue) }
    }

    static var rightAltIsHangul: Bool {
        get { UserDefaults.standard.object(forKey: "rightAltIsHangul") as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: "rightAltIsHangul") }
    }

    static var clipboardSync: Bool {
        get { UserDefaults.standard.object(forKey: "clipboardSync") as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: "clipboardSync"); mrdp_set_clipboard_sync(newValue) }
    }

    /// 접속하는 동안 Mac 해상도를 Windows 창에 맞춘다 (기본 꺼짐: Mac 해상도는 건드리지 않고
    /// 화면을 창에 맞게 늘리거나 줄여 보낸다)
    static var matchResolution: Bool {
        get { UserDefaults.standard.object(forKey: "matchResolution.v2") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "matchResolution.v2") }
    }

    /// 서버가 켜져 있는 동안 Mac이 저절로 잠자지 않게 한다
    static var preventSleep: Bool {
        get { UserDefaults.standard.object(forKey: "preventSleep") as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: "preventSleep") }
    }

    /// 외부(공인 IP) 주소의 접속도 받는다 (포트포워딩용). 기본은 꺼짐: 같은 사설망에서만.
    static var allowExternal: Bool {
        get { UserDefaults.standard.object(forKey: "allowExternal") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "allowExternal"); mrdp_set_allow_external(newValue) }
    }

    /// 접속이 없어도 화면을 켜 둔다 (화면이 꺼지면 잠기면서 원격 화면이 잠금 화면이 됨)
    static var keepDisplayOn: Bool {
        get { UserDefaults.standard.object(forKey: "keepDisplayOn") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "keepDisplayOn") }
    }

    private static var nextInputWarning: UInt64 = 0
    private static let sequencer = InputSequencer(position: { SpacePosition.read() },
                                                  current: InputSourceSwitcher.currentSourceID)
    private static var localGuest = false

    // A click on the local VM display is forwarded back to the same RDP
    // session. Check the top window at the mapped Mac point, not the cursor
    // location in Windows. Always let button-up and modifier releases through.
    private static func destination(_ batch: UnsafeMutableRawPointer?) -> Int32? {
        guard localGuest else { return 0 }
        var x = 0.0, y = 0.0
        let kind = mrdp_guest_target(batch, &x, &y)
        switch kind {
        case 1, 3:
            guard let app = NSWorkspace.shared.frontmostApplication,
                  app.bundleIdentifier != "com.utmapp.UTM" else { return nil }
            return kind == 3 ? app.processIdentifier : 0
        case 2:
            guard let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                           kCGNullWindowID) as? [[String: Any]] else { return nil }
            let owner = GuestWindow.owner(at: CGPoint(x: x, y: y), in: windows)
            let target = owner.flatMap { NSRunningApplication(processIdentifier: $0) }
                ?? NSWorkspace.shared.frontmostApplication
            return target?.bundleIdentifier == "com.utmapp.UTM" ? nil : 0
        default: return 0
        }
    }

    private static let inputClipboard = ClipboardSync()
    private var clipboard: ClipboardSync { Self.inputClipboard }

    static var sendCursorShape: Bool {
        // 기본 꺼짐: 커서를 화면에 그려 보낸다. 모바일 RDP 앱은 서버가 보낸 커서 모양을 그리지 않아
        // 커서가 안 보였다. 켜면 mstsc에서 커서가 더 부드럽다.
        get { UserDefaults.standard.object(forKey: "sendCursorShape.v2") as? Bool ?? false }
        set { UserDefaults.standard.set(newValue, forKey: "sendCursorShape.v2") }
    }

    // MARK: 시작 / 정지

    func start() {
        guard state == .stopped || state == .needsAccount || isError else { return }
        guard let password = Account.secret, !password.isEmpty else {
            state = .needsAccount
            return
        }
        try? FileManager.default.createDirectory(at: Self.dataDir, withIntermediateDirectories: true)

        let size = ScreenCapturer.mainDisplaySize()
        mrdp_set_desktop_size(UInt32(size.width), UInt32(size.height))
        mrdp_set_backing_scale(ScreenCapturer.mainDisplayScale())
        // 지난번에 해상도를 바꾼 채로 꺼졌으면 되돌린다.
        DisplayModeManager.restore()
        sendDisplayModes()

        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let rc: Int32 = Account.username.withCString { user in
            password.withCString { pass in
                Self.dataDir.path.withCString { dir in
                    var cfg = MrdpConfig(
                        port: port,
                        username: user,
                        password: pass,
                        data_dir: dir,
                        send_cursor_shape: Self.sendCursorShape,
                        right_alt_is_hangul: Self.rightAltIsHangul,
                        ctx: ctx,
                        on_ui: { ctx, req in
                            let epoch = mrdp_input_epoch()
                            guard let ctx else { return }
                            let me = Unmanaged<ServerController>.fromOpaque(ctx).takeUnretainedValue()
                            DispatchQueue.main.async {
                                guard epoch == mrdp_input_epoch() else { return }
                                me.clipboard.deliver(paste: false) { _ in
                                    ServerController.sequencer.submit(0) { send in
                                        if send && epoch == mrdp_input_epoch() { me.handleUI(req) }
                                    }
                                }
                            }
                        },
                        on_keys: { batch in
                            guard let batch else { return }
                            // 포커스를 바꾸는 클릭, 한/영 전환, 키 입력을 같은 큐에서 처리한다.
                            let epoch = mrdp_input_epoch()
                            let address = UInt(bitPattern: batch)
                            let queued = DispatchTime.now().uptimeNanoseconds
                            DispatchQueue.main.async {
                                let wait = (DispatchTime.now().uptimeNanoseconds - queued) / 1_000_000
                                let ptr = UnsafeMutableRawPointer(bitPattern: address)
                                let paste = mrdp_is_paste(ptr)
                                let clipboard = ServerController.inputClipboard
                                let kind = mrdp_input_kind(ptr)
                                let step = mrdp_space_step(ptr)
                                func valid() -> Bool {
                                    InputSequencer.accepts(kind, epoch: epoch, current: mrdp_input_epoch())
                                }
                                guard valid() else { mrdp_discard_keys(ptr); return }
                                if kind == 2 {
                                    clipboard.resetInput()
                                    ServerController.sequencer.reset()
                                    mrdp_release_remote_modifiers()
                                    mrdp_post_keys(ptr, 0)
                                    return
                                }
                                clipboard.deliver(paste: paste) { send in
                                    guard send, valid() else { mrdp_discard_keys(ptr); return }
                                    let pasteTarget = paste ? NSWorkspace.shared.frontmostApplication?.processIdentifier : nil
                                    ServerController.sequencer.submit(kind, paste: paste, step: step) { active in
                                        if kind == 1 && !active { ServerController.log("Spaces shortcut skipped") }
                                        guard active, valid(),
                                              !paste || (pasteTarget != nil && pasteTarget == NSWorkspace.shared.frontmostApplication?.processIdentifier),
                                              let pid = ServerController.destination(ptr) else { mrdp_discard_keys(ptr); return }
                                        if paste { clipboard.prepareRemotePaste() }
                                        if mrdp_is_copy_or_cut(ptr) {
                                            clipboard.beginRemoteCopy()
                                            let before = NSPasteboard.general.changeCount
                                            ServerController.sequencer.expectCopy {
                                                NSPasteboard.general.changeCount != before &&
                                                    NSPasteboard.general.types?.isEmpty == false
                                            }
                                        }
                                        if kind == 1 { ServerController.log("Spaces shortcut dispatched") }
                                        mrdp_post_keys(ptr, pid)
                                    }
                                }
                                if wait >= 100 && queued > ServerController.nextInputWarning {
                                    ServerController.nextInputWarning = queued + 5_000_000_000
                                    ServerController.log("입력 대기열 지연 \(wait)ms")
                                }
                            }
                        },
                        on_state: { ctx, st in
                            guard let ctx else { return }
                            let me = Unmanaged<ServerController>.fromOpaque(ctx).takeUnretainedValue()
                            DispatchQueue.main.async { MainActor.assumeIsolated { me.handleState(st) } }
                        },
                        on_clipboard: { ctx, text, epoch in
                            guard let ctx, let text else { return }
                            let s = String(cString: text)
                            let me = Unmanaged<ServerController>.fromOpaque(ctx).takeUnretainedValue()
                            DispatchQueue.main.async {
                                guard ServerController.clipboardSync, mrdp_clipboard_epoch() == epoch else { return }
                                me.clipboard.setFromRemote(s)
                            }
                        },
                        clipboard_sync: Self.clipboardSync,
                        on_clipboard_image: { ctx, data, len, epoch in
                            guard let ctx, let data, len > 0 else { return }
                            let d = Data(bytes: data, count: len)
                            let me = Unmanaged<ServerController>.fromOpaque(ctx).takeUnretainedValue()
                            DispatchQueue.main.async {
                                guard ServerController.clipboardSync, mrdp_clipboard_epoch() == epoch else { return }
                                me.clipboard.setImageFromRemote(dib: d, epoch: epoch)
                            }
                        }
                    )
                    return mrdp_start(&cfg)
                }
            }
        }
        if rc == 0 || rc == 1 {
            state = .listening
            installObservers()
            applyPowerSettings()
            // 접속 중에 덮개를 닫으면 가상 화면도 꺼진 채로 생길 수 있다.
            lid.onCreate = { [weak self] in
                if self?.state == .connected { self?.wakeDisplay() }
            }
            lid.start()
            capturer.onStalled = { [weak self] rebuild in
                guard let self, self.state == .connected else { return false }
                let rebuilt = rebuild && self.lid.rebuild()
                self.wakeDisplay()
                return rebuilt
            }
        } else {
            state = .error("서버를 시작하지 못했습니다. 로그를 확인하세요.")
        }
    }

    func stop() {
        removeObservers()
        lid.stop()
        mrdp_stop()
        capturer.stopWatching()
        cursor.stop()
        clipboard.stop()
        Self.sequencer.reset()
        mrdp_release_remote_modifiers()
        DisplayModeManager.restore()
        preventDisplaySleep(false)
        preventSystemSleep(false)
        state = .stopped
    }

    func restart() {
        stop()
        start()
    }

    func updateCredentials() {
        guard let pw = Account.secret else { return }
        if state == .listening || state == .connected {
            Account.username.withCString { u in pw.withCString { p in mrdp_set_credentials(u, p) } }
        } else {
            start()
        }
    }

    var certFingerprint: String? {
        var buf = [CChar](repeating: 0, count: 128)
        let n = Self.dataDir.path.withCString { mrdp_cert_fingerprint($0, &buf, buf.count) }
        return n > 0 ? String(cString: buf) : nil
    }

    private var isError: Bool {
        if case .error = state { return true }
        return false
    }

    // MARK: 코어 콜백

    private func handleUI(_ request: Int32) {
        switch request {
        case MRDP_UI_TOGGLE_INPUT_SOURCE:
            let before = InputSourceSwitcher.currentSourceID() ?? "?"
            let result = InputSourceSwitcher.toggle()
            if let result, let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier {
                Self.sequencer.expectSource(result) {
                    guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid,
                          InputSourceSwitcher.currentSourceID() == before else { return }
                    InputSourceSwitcher.reselect(result)
                }
            } else if let result { Self.sequencer.expectSource(result) }
            let front = NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? "?"
            // 바로 읽으면 아직 안 바뀐 값이 나올 수 있어서 잠시 뒤 실제 상태도 남긴다.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
                let after = InputSourceSwitcher.currentSourceID() ?? "?"
                Self.log("한/영 전환: \(before) → 요청 \(result ?? "실패") → 현재 \(after) (앞 앱 \(front))")
            }
        case MRDP_UI_TOGGLE_CAPS_LOCK:
            KeyboardState.toggleCapsLock()
        case MRDP_UI_CAPS_LOCK_OFF:
            KeyboardState.setCapsLock(false)
        default:
            break
        }
    }

    nonisolated static func log(_ message: String) {
        message.withCString { mrdp_log($0) }
    }

    private func handleState(_ st: Int32) {
        switch st {
        case MRDP_STATE_CONNECTED:
            state = .connected
            Self.localGuest = ClipboardSync.utmPeer()
            Self.sequencer.localGuest = Self.localGuest
            mrdp_set_guest_ctrl(Self.localGuest)
            sendFrontmostApp()
            wakeDisplay()
            // Windows 창에 맞는 Mac 해상도로 바꾼 뒤 캡처를 시작한다 (1:1로 보내 선명하게).
            var mw: UInt32 = 0, mh: UInt32 = 0
            mrdp_wanted_mode(&mw, &mh)
            if mw > 0 && mh > 0 {
                DisplayModeManager.switchTo(width: Int(mw), height: Int(mh))
                let size = ScreenCapturer.mainDisplaySize()
                mrdp_set_desktop_size(UInt32(size.width), UInt32(size.height))
            }
            capturer.showsCursor = !Self.sendCursorShape
            capturer.watchOutputSize()
            if Self.sendCursorShape { cursor.start() }
            if Self.clipboardSync { clipboard.start() }
            applyPowerSettings()
        case MRDP_STATE_LISTENING:
            if state != .stopped { state = .listening }
            capturer.stopWatching()
            cursor.stop()
            clipboard.stop()
            Self.sequencer.reset()
            mrdp_release_remote_modifiers()
            DisplayModeManager.restore()
            applyPowerSettings()
        case MRDP_STATE_ERROR:
            state = .error("서버 오류 (포트 \(port)가 이미 사용 중일 수 있습니다). 로그를 확인하세요.")
            capturer.stopWatching()
            cursor.stop()
            clipboard.stop()
            Self.sequencer.reset()
            mrdp_release_remote_modifiers()
        default:
            break
        }
    }

    // MARK: 관찰자

    private func installObservers() {
        guard observers.isEmpty else { return }
        let ws = NSWorkspace.shared.notificationCenter
        observers.append(ws.addObserver(forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil,
                                        queue: .main) { _ in
            MainActor.assumeIsolated {
                if Self.sequencer.spaceChanged() { Self.log("Spaces change observed after shortcut") }
            }
        })
        observers.append(ws.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil,
                                        queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.sendFrontmostApp() }
        })
        observers.append(ws.addObserver(forName: NSWorkspace.screensDidWakeNotification, object: nil,
                                        queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { if self?.state == .connected { self?.capturer.displayWoke() } }
        })
        observers.append(NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.screenChanged() }
        })
    }

    private func removeObservers() {
        for o in observers {
            NSWorkspace.shared.notificationCenter.removeObserver(o)
            NotificationCenter.default.removeObserver(o)
        }
        observers.removeAll()
    }

    private func sendFrontmostApp() {
        let id = NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? ""
        id.withCString { mrdp_set_frontmost_app($0) }
    }

    /// 해상도가 바뀌면 캡처를 새 크기로 다시 시작한다 (코어가 Windows 쪽에 Resize를 보낸다).
    /// 이 Mac이 지원하는 해상도와 "해상도 맞추기" 설정을 코어에 알린다.
    private func sendDisplayModes() {
        let pairs = DisplayModeManager.availableSizes().flatMap { [UInt32($0.0), UInt32($0.1)] }
        pairs.withUnsafeBufferPointer { mrdp_set_display_modes($0.baseAddress, pairs.count / 2) }
        mrdp_set_match_display_mode(Self.matchResolution)
        mrdp_set_fill_height(Self.fillHeight)
        mrdp_set_video(Self.sendVideo)
        mrdp_set_allow_external(Self.allowExternal)
    }

    func setMatchResolution(_ on: Bool) {
        Self.matchResolution = on
        mrdp_set_match_display_mode(on)
    }

    private func screenChanged() {
        // 덮개를 열어 원래 화면이 돌아오면, 미뤄 둔 해상도 되돌리기를 다시 시도한다.
        if state != .connected && DisplayModeManager.hasPendingRestore { DisplayModeManager.restore() }
        let size = ScreenCapturer.mainDisplaySize()
        mrdp_set_desktop_size(UInt32(size.width), UInt32(size.height))
        mrdp_set_backing_scale(ScreenCapturer.mainDisplayScale())
        // 기본 화면이 바뀌었을 수 있다 (덮개를 닫아 가상 화면으로 바뀜 등). 고를 수 있는 해상도 목록도 새로.
        let pairs = DisplayModeManager.availableSizes().flatMap { [UInt32($0.0), UInt32($0.1)] }
        pairs.withUnsafeBufferPointer { mrdp_set_display_modes($0.baseAddress, pairs.count / 2) }
        guard state == .connected else { return }
        capturer.restart()
    }

    // MARK: 잠자기 방지 (PLAN.md 7.1)

    /// 잠자기·화면 꺼짐 방지를 현재 설정과 상태에 맞춘다.
    func applyPowerSettings() {
        let running = state == .listening || state == .connected
        preventSystemSleep(running && Self.preventSleep)
        preventDisplaySleep(state == .connected || (running && Self.keepDisplayOn))
    }

    func setClipboardSync(_ on: Bool) {
        Self.clipboardSync = on
        if on && state == .connected { clipboard.start() } else if !on { clipboard.stop() }
    }

    private func preventSystemSleep(_ on: Bool) {
        setAssertion(&systemSleepAssertion, on: on, type: kIOPMAssertionTypePreventUserIdleSystemSleep,
                     reason: "M_RDP 원격 접속 대기 중")
    }

    /// 꺼진 화면을 깨운다. 잠자기 방지는 켜진 화면이 꺼지지 않게만 하고, 꺼진 화면은 켜지 않는다.
    /// 화면이 꺼져 있으면 (덮개를 닫아 만든 가상 화면도) 캡처가 한 장도 오지 않는다.
    private func wakeDisplay(attempt: Int = 1) {
        if attempt == 1 && waking { return }
        waking = false
        let asleep = Self.displayAsleep
        if attempt > 1 && !asleep {
            Self.log("화면 깨움: 성공")
            return
        }
        guard attempt <= 5 else {
            Self.log("화면 깨움: 실패 (화면이 계속 꺼져 있음)")
            return
        }
        let rc = IOPMAssertionDeclareUserActivity("M_RDP 원격 접속" as CFString, kIOPMUserActiveRemote,
                                                  &userActivityAssertion)
        guard asleep || rc != kIOReturnSuccess else { return }
        if attempt == 1 { Self.log("화면이 꺼져 있어 깨움 (결과 \(rc), 덮개 \(LidWatcher.lidClosed ? "닫힘" : "열림"))") }
        waking = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
            guard let self else { return }
            guard self.state == .connected else { self.waking = false; return }
            self.wakeDisplay(attempt: attempt + 1)
        }
    }

    private static var displayAsleep: Bool {
        LidWatcher.activeDisplays().isEmpty || CGDisplayIsAsleep(CGMainDisplayID()) != 0
    }

    private func preventDisplaySleep(_ on: Bool) {
        setAssertion(&displaySleepAssertion, on: on, type: kIOPMAssertionTypePreventUserIdleDisplaySleep,
                     reason: "M_RDP 원격 접속 사용 중")
    }

    private func setAssertion(_ id: inout IOPMAssertionID, on: Bool, type: String, reason: String) {
        if on, id == 0 {
            IOPMAssertionCreateWithName(type as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn),
                                        reason as CFString, &id)
        } else if !on, id != 0 {
            IOPMAssertionRelease(id)
            id = 0
        }
    }
}
