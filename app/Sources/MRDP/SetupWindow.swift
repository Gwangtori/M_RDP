import AppKit
import SwiftUI

// MARK: - 모델

/// 설정 창의 상태. 첫 실행 안내(권한 → 계정 → 완료)와 계정 변경에 함께 쓴다.
@MainActor
final class SetupModel: ObservableObject {
    enum Page: Int, CaseIterable { case permissions, account, done }
    enum Mode { case onboarding, editAccount }

    @Published var page: Page
    @Published var screenOK = Permissions.screenRecording
    @Published var axOK = Permissions.accessibility
    @Published var username = Account.username
    @Published var password = ""
    @Published var confirm = ""
    @Published var triedSave = false

    let mode: Mode
    var onSave: (String, String) -> Void = { _, _ in }
    var onClose: () -> Void = {}
    private var timer: Timer?

    init(mode: Mode) {
        self.mode = mode
        switch mode {
        case .editAccount: page = .account
        case .onboarding: page = Permissions.allGranted ? (Account.isConfigured ? .done : .account) : .permissions
        }
        // 시스템 설정에서 권한을 켜면 바로 반영되도록 1초마다 확인한다.
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.refreshPermissions() }
        }
    }

    deinit { timer?.invalidate() }

    @Published var relaunching = false
    private var checkingScreen = false

    func refreshPermissions() {
        let s = Permissions.screenRecording, a = Permissions.accessibility
        if s != screenOK { screenOK = s }
        if a != axOK { axOK = a }

        // 화면 기록은 앱이 기억한 값이 늦게 바뀌므로, "허용…"을 누른 뒤에는 실제 상태를 직접 확인한다.
        guard !screenOK, Permissions.screenRequested, !checkingScreen else { return }
        checkingScreen = true
        Task { @MainActor in
            let ok = await Permissions.checkScreenRecordingLive()
            checkingScreen = false
            guard ok, !screenOK else { return }
            screenOK = true
            // 실제로는 허용됐는데 앱이 아직 모른다 → 적용하려고 다시 연다.
            if !Permissions.screenRecordingEffective && !relaunching {
                relaunching = true
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { AppRelauncher.relaunch() }
            }
        }
    }

    // 입력 검사 (틀리면 해당 칸 아래에 바로 표시)
    var usernameError: String? {
        let name = username.trimmingCharacters(in: .whitespaces)
        if name.isEmpty { return "사용자 이름을 입력하세요." }
        if name.contains("\\") { return "\\ 문자는 쓸 수 없습니다." }
        return nil
    }
    var passwordError: String? {
        password.count < 8 ? "8자 이상 입력하세요." : nil
    }
    var confirmError: String? {
        !confirm.isEmpty && confirm != password ? "비밀번호가 서로 다릅니다." : nil
    }
    var canSave: Bool {
        usernameError == nil && passwordError == nil && confirm == password
    }

    func save() {
        triedSave = true
        guard canSave else { NSSound.beep(); return }
        onSave(username.trimmingCharacters(in: .whitespaces), password)
        password = ""
        confirm = ""
        if mode == .onboarding { withAnimation(.easeInOut(duration: 0.25)) { page = .done } } else { onClose() }
    }

    func next() {
        withAnimation(.easeInOut(duration: 0.25)) {
            page = (page == .permissions && Account.isConfigured) ? .done : Page(rawValue: page.rawValue + 1) ?? .done
        }
    }
}

// MARK: - 창

@MainActor
final class SetupWindowController: NSWindowController, NSWindowDelegate {
    let model: SetupModel

    init(mode: SetupModel.Mode, onSave: @escaping (String, String) -> Void, onClose: @escaping () -> Void) {
        model = SetupModel(mode: mode)
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 520, height: mode == .editAccount ? 420 : 510),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.isMovableByWindowBackground = true
        window.isReleasedWhenClosed = false
        window.title = "M_RDP"
        super.init(window: window)
        window.delegate = self
        model.onSave = onSave
        model.onClose = { [weak self] in self?.close() }
        let host = NSHostingView(rootView: SetupView(model: model))
        host.sizingOptions = [.preferredContentSize]
        // Header already reserves the title bar in this full-size content view.
        host.safeAreaRegions = []
        window.contentView = host
        window.center()
        closeHandler = onClose
    }

    private var closeHandler: () -> Void = {}

    required init?(coder: NSCoder) { fatalError() }

    func present() {
        NSApp.activate(ignoringOtherApps: true)
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
    }

    func windowWillClose(_ notification: Notification) { closeHandler() }

    /// 화면 기록 권한 없이 창 내용을 PNG로 저장한다 (디자인 확인용).
    func snapshot(to url: URL) {
        guard let view = window?.contentView else { return }
        view.layoutSubtreeIfNeeded()
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: url)
    }
}

// MARK: - 화면

struct SetupView: View {
    @ObservedObject var model: SetupModel

    var body: some View {
        VStack(spacing: 0) {
            Header(model: model)
                .padding(.top, 32)
                .padding(.bottom, 22)

            Group {
                switch model.page {
                case .permissions: PermissionsPage(model: model)
                case .account: AccountPage(model: model)
                case .done: DonePage(model: model)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .padding(.horizontal, 32)
            .transition(.asymmetric(insertion: .move(edge: .trailing).combined(with: .opacity),
                                    removal: .move(edge: .leading).combined(with: .opacity)))
            .id(model.page)

            Divider()
            Footer(model: model)
                .padding(.horizontal, 24)
                .padding(.vertical, 16)
        }
        .frame(width: 520, height: model.mode == .editAccount ? 420 : 510)
        .background(Color(nsColor: .windowBackgroundColor))
    }
}

private struct Header: View {
    @ObservedObject var model: SetupModel

    var body: some View {
        VStack(spacing: 12) {
            Image(nsImage: AppMark.icon)
                .resizable()
                .frame(width: 72, height: 72)
                .accessibilityLabel("M_RDP")
                .overlay(alignment: .bottomTrailing) {
                    Image(systemName: icon)
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(.white)
                        .frame(width: 26, height: 26)
                        .background(Color(red: 0.12, green: 0.42, blue: 0.83), in: Circle())
                        .overlay(Circle().stroke(Color(nsColor: .windowBackgroundColor), lineWidth: 2))
                        .offset(x: 6, y: 3)
                        .accessibilityHidden(true)
                }
            VStack(spacing: 4) {
                Text(title).font(.system(size: 20, weight: .semibold))
                Text(subtitle)
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.horizontal, 40)
            if model.mode == .onboarding {
                StepDots(current: model.page.rawValue, count: SetupModel.Page.allCases.count)
                    .padding(.top, 4)
            }
        }
    }

    private var icon: String {
        switch model.page {
        case .permissions: return "lock.shield"
        case .account: return "person.badge.key"
        case .done: return "checkmark"
        }
    }

    private var title: String {
        switch model.page {
        case .permissions: return "권한 허용"
        case .account: return model.mode == .editAccount ? "접속 계정 변경" : "접속 계정 만들기"
        case .done: return "준비 완료"
        }
    }

    private var subtitle: String {
        switch model.page {
        case .permissions: return "Windows에서 이 Mac을 보고 조작하려면 두 가지 권한이 필요합니다."
        case .account: return "Windows 원격 데스크톱 연결에서 입력할 이름과 비밀번호입니다."
        case .done: return "이제 Windows에서 바로 접속할 수 있습니다."
        }
    }
}

private struct StepDots: View {
    let current: Int
    let count: Int

    var body: some View {
        HStack(spacing: 6) {
            ForEach(0..<count, id: \.self) { i in
                Capsule()
                    .fill(i == current ? Color.accentColor : Color.secondary.opacity(0.25))
                    .frame(width: i == current ? 18 : 6, height: 6)
            }
        }
        .animation(.easeInOut(duration: 0.25), value: current)
    }
}

// MARK: 1단계: 권한

private struct PermissionsPage: View {
    @ObservedObject var model: SetupModel

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Card {
                PermissionRow(icon: "rectangle.dashed.badge.record", tint: .pink,
                              title: "화면 기록", detail: "Mac 화면을 Windows로 보냅니다.",
                              granted: model.screenOK, action: Permissions.requestScreenRecording)
                Divider().padding(.leading, 56)
                PermissionRow(icon: "keyboard", tint: .indigo,
                              title: "손쉬운 사용", detail: "Windows의 키보드와 마우스 입력을 Mac에 전달합니다.",
                              granted: model.axOK, action: Permissions.requestAccessibility)
            }
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if model.relaunching {
                    ProgressView().controlSize(.small)
                    Text("화면 기록이 켜졌습니다. 적용하려고 M_RDP를 다시 엽니다…")
                } else {
                    Image(systemName: "info.circle")
                    Text("시스템 설정에서 켜면 자동으로 반영됩니다. 시스템 설정에 M_RDP가 이미 켜져 있는데도 여기서 허용이 안 되면 \"허용…\"을 다시 누르세요. 예전 항목을 지우고 새로 등록합니다.")
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .foregroundStyle(.secondary)
            .font(.system(size: 12))
            .padding(.horizontal, 4)
        }
    }
}

private struct PermissionRow: View {
    let icon: String
    let tint: Color
    let title: String
    let detail: String
    let granted: Bool
    let action: () -> Void

    var body: some View {
        HStack(spacing: 14) {
            IconTile(systemName: icon, tint: tint)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.system(size: 13, weight: .semibold))
                Text(detail).font(.system(size: 12)).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 8)
            if granted {
                Label("허용됨", systemImage: "checkmark.circle.fill")
                    .labelStyle(.titleAndIcon)
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.green)
            } else {
                Button("허용…", action: action)
                    .controlSize(.regular)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .animation(.easeInOut(duration: 0.2), value: granted)
    }
}

// MARK: 2단계: 계정

private struct AccountPage: View {
    @ObservedObject var model: SetupModel
    @FocusState private var focus: Field?
    enum Field { case user, pw, confirm }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Card {
                InputRow(label: "사용자 이름", error: model.triedSave ? model.usernameError : nil) {
                    TextField("", text: $model.username, prompt: Text("사용자 이름"))
                        .focused($focus, equals: .user)
                }
                Divider().padding(.leading, 14)
                InputRow(label: "비밀번호", error: model.triedSave ? model.passwordError : nil) {
                    SecureField("", text: $model.password, prompt: Text("8자 이상"))
                        .focused($focus, equals: .pw)
                }
                Divider().padding(.leading, 14)
                InputRow(label: "비밀번호 확인", error: model.confirmError) {
                    SecureField("", text: $model.confirm, prompt: Text("한 번 더 입력"))
                        .focused($focus, equals: .confirm)
                        .onSubmit { model.save() }
                }
            }
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "lock").foregroundStyle(.secondary)
                Text("비밀번호는 저장하지 않고, 확인용 해시만 이 Mac에 본인만 읽을 수 있게 보관합니다. Mac 로그인 비밀번호와는 다르게 정하는 것을 권합니다.")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .font(.system(size: 12))
            .padding(.horizontal, 4)
        }
        .onAppear { focus = .pw }
    }
}

private struct InputRow<Field: View>: View {
    let label: String
    let error: String?
    @ViewBuilder var field: Field

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 12) {
                Text(label)
                    .font(.system(size: 13))
                    .frame(width: 92, alignment: .leading)
                field
                    .textFieldStyle(.plain)
                    .font(.system(size: 13))
            }
            if let error {
                Text(error)
                    .font(.system(size: 11))
                    .foregroundStyle(.red)
                    .padding(.leading, 104)
                    .transition(.opacity)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .animation(.easeInOut(duration: 0.15), value: error)
    }
}

// MARK: 3단계: 완료

private struct DonePage: View {
    @ObservedObject var model: SetupModel

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Card {
                if let host = NetworkInfo.localHostName {
                    CopyRow(label: "주소", value: host)
                    Divider().padding(.leading, 14)
                }
                if let ip = NetworkInfo.ipv4Addresses.first {
                    CopyRow(label: "IP 주소", value: ip)
                    Divider().padding(.leading, 14)
                }
                CopyRow(label: "사용자 이름", value: Account.username)
            }
            VStack(alignment: .leading, spacing: 8) {
                Step(n: 1, text: "Windows에서 **원격 데스크톱 연결**(mstsc)을 엽니다.")
                Step(n: 2, text: "위 주소를 입력하고 연결합니다.")
                Step(n: 3, text: "전용 계정으로 로그인하고 Mac과 인증서 지문이 같을 때만 연결하세요.")
            }
            .padding(.horizontal, 4)
            Text("이 정보는 메뉴바의 M_RDP 아이콘에서 언제든 다시 볼 수 있습니다.")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 4)
        }
    }
}

private struct Step: View {
    let n: Int
    let text: LocalizedStringKey

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(n)")
                .font(.system(size: 11, weight: .bold))
                .foregroundStyle(.white)
                .frame(width: 18, height: 18)
                .background(Circle().fill(Color.accentColor))
                .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
            Text(text).font(.system(size: 13))
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

@MainActor
final class CopyFlag: ObservableObject {
    @Published var copied = false
}

struct CopyRow: View {
    let label: String
    let value: String
    var labelWidth: CGFloat = 92
    var fontSize: CGFloat = 13
    var monospaced = true
    @StateObject private var flag = CopyFlag()

    var body: some View {
        HStack(spacing: 12) {
            Text(label)
                .font(.system(size: fontSize))
                .foregroundStyle(.secondary)
                .frame(width: labelWidth, alignment: .leading)
            Text(value)
                .font(.system(size: fontSize, weight: .medium, design: monospaced ? .monospaced : .default))
                .textSelection(.enabled)
                .lineLimit(1)
                .minimumScaleFactor(0.75)
                .truncationMode(.middle)
            Spacer(minLength: 8)
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(value, forType: .string)
                flag.copied = true
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { flag.copied = false }
            } label: {
                Image(systemName: flag.copied ? "checkmark" : "doc.on.doc")
                    .frame(width: 16)
                    .foregroundStyle(flag.copied ? Color.green : Color.secondary)
            }
            .buttonStyle(.borderless)
            .help("복사")
        }
        .padding(.horizontal, fontSize < 13 ? 12 : 14)
        .padding(.vertical, fontSize < 13 ? 8 : 11)
    }
}

// MARK: 하단 버튼

private struct Footer: View {
    @ObservedObject var model: SetupModel

    var body: some View {
        HStack {
            switch model.page {
            case .permissions:
                Button("나중에") { model.next() }
                Spacer()
                Button("계속") { model.next() }
                    .buttonStyle(.borderedProminent)
                    .disabled(!(model.screenOK && model.axOK))
                    .keyboardShortcut(.defaultAction)
            case .account:
                if model.mode == .editAccount {
                    Spacer()
                    Button("취소") { model.onClose() }
                        .keyboardShortcut(.cancelAction)
                } else {
                    Spacer()
                }
                Button(model.mode == .editAccount ? "저장" : "계정 만들기") { model.save() }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
            case .done:
                Spacer()
                Button("완료") { model.onClose() }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .controlSize(.large)
    }
}

// MARK: 공통 부품

private struct Card<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        VStack(spacing: 0) { content }
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color(nsColor: .controlBackgroundColor))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(Color.primary.opacity(0.08))
            )
    }
}

struct IconTile: View {
    let systemName: String
    let tint: Color

    var body: some View {
        Image(systemName: systemName)
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(.white)
            .frame(width: 30, height: 30)
            .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(tint.gradient))
    }
}
