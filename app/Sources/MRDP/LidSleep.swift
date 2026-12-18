import Foundation

/// 노트북 덮개를 닫아도 잠들지 않게 한다 (`pmset -a disablesleep`).
/// 일반 앱의 잠자기 방지는 덮개를 닫으면 무시되기 때문에 시스템 설정을 바꿔야 하고,
/// 시스템 설정은 앱을 꺼도, 재시동해도 남는다. 앱을 끈 줄 알고 가방에 넣었는데 잠들지 않으면
/// 뜨거워지고 배터리가 닳으므로, 앱이 꺼질 때 되돌리고 앱이 켜질 때 사용자가 고른 대로 다시 건다.
enum LidSleep {
    /// 사용자가 고른 값 (앱이 켜져 있는 동안에만 시스템에 건다)
    static var wanted: Bool {
        get {
            let d = UserDefaults.standard
            // 이 값이 생기기 전 버전에서 켜 둔 경우: 지금 걸려 있으면 켜 둔 것으로 본다.
            if d.object(forKey: "lidSleepWanted") == nil { return isDisabled }
            return d.bool(forKey: "lidSleepWanted")
        }
        set { UserDefaults.standard.set(newValue, forKey: "lidSleepWanted") }
    }

    /// 앱이 켜질 때: 사용자가 켜 둔 경우에만 암호 없이 다시 건다 (규칙이 없으면 조용히 넘어감).
    static func restoreAtLaunch() {
        let want = wanted
        wanted = want // 예전 버전에서 넘어온 값을 저장해 둔다
        guard want, !isDisabled else { return }
        let ok = runSync("/usr/bin/sudo", ["-n", "/usr/bin/pmset", "-a", "disablesleep", "1"])
        ServerController.log("덮어도 잠자기 안 함 다시 켬: \(ok ? "성공" : "실패 (설정에서 다시 켜 주세요)")")
    }

    /// 앱이 꺼질 때: 걸려 있으면 푼다. 종료를 오래 막지 않게 암호 없이만 시도한다.
    static func releaseAtQuit() {
        guard isDisabled else { return }
        let ok = runSync("/usr/bin/sudo", ["-n", "/usr/bin/pmset", "-a", "disablesleep", "0"])
        ServerController.log("앱 종료: 덮어도 잠자기 안 함 해제 \(ok ? "성공" : "실패")")
    }

    private static func runSync(_ exe: String, _ args: [String]) -> Bool {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: exe)
        p.arguments = args
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        p.standardInput = FileHandle.nullDevice
        guard (try? p.run()) != nil else { return false }
        p.waitUntilExit()
        return p.terminationStatus == 0
    }

    /// 지금 시스템에 잠자기 끄기가 걸려 있는지 (`pmset -g`의 SleepDisabled 1)
    static var isDisabled: Bool {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/pmset")
        p.arguments = ["-g"]
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = Pipe()
        guard (try? p.run()) != nil else { return false }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return String(decoding: data, as: UTF8.self)
            .split(separator: "\n")
            .contains { line in
                let parts = line.split(whereSeparator: { $0 == " " || $0 == "\t" })
                return parts.count >= 2 && parts[0] == "SleepDisabled" && parts[1] == "1"
            }
    }

    enum Result { case done, cancelled, failed(String) }

    /// 켜거나 끈다. 설치 때 넣은 규칙(/etc/sudoers.d/mrdp)으로 암호 없이 하고,
    /// 규칙이 없으면(암호 없는 업데이트로 받아 설치 스크립트가 안 돈 경우) 한 번만 암호를 물어
    /// 바꾸면서 규칙도 넣는다. 그 뒤로는 묻지 않는다.
    static func set(_ disabled: Bool) async -> Result {
        let value = disabled ? "1" : "0"
        if await run("/usr/bin/sudo", ["-n", "/usr/bin/pmset", "-a", "disablesleep", value]).status == 0 {
            return .done
        }
        let shell = """
        f=$(/usr/bin/mktemp) && printf '%s\\n' '# M_RDP: lid sleep toggle without password (only these two exact commands)' \
        '%admin ALL=(root) NOPASSWD: /usr/bin/pmset -a disablesleep 0, /usr/bin/pmset -a disablesleep 1' > "$f" \
        && /bin/chmod 0440 "$f" && /usr/sbin/visudo -cf "$f" \
        && /usr/bin/install -m 0440 -o root -g wheel "$f" /etc/sudoers.d/mrdp \
        && { /usr/sbin/visudo -c >/dev/null || /bin/rm -f /etc/sudoers.d/mrdp; }; \
        /bin/rm -f "$f"; /usr/bin/pmset -a disablesleep \(value)
        """
        let quoted = shell.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        let script = """
        do shell script "\(quoted)" \
        with prompt "덮개를 닫아도 잠들지 않게 하는 설정을 바꿉니다. 처음 한 번만 묻습니다." with administrator privileges
        """
        let out = await run("/usr/bin/osascript", ["-e", script])
        let ruleOK = await run("/usr/bin/sudo", ["-n", "-l", "/usr/bin/pmset", "-a", "disablesleep", value]).status == 0
        ServerController.log("덮어도 잠자기: 암호 없이 바꾸는 규칙 \(ruleOK ? "설치됨" : "설치 안 됨: \(out.text)")")
        if out.status == 0 { return .done }
        if out.text.contains("-128") { return .cancelled }
        return .failed(out.text.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    private static func run(_ exe: String, _ args: [String]) async -> (status: Int32, text: String) {
        await withCheckedContinuation { cont in
            let p = Process()
            p.executableURL = URL(fileURLWithPath: exe)
            p.arguments = args
            let pipe = Pipe()
            p.standardOutput = pipe
            p.standardError = pipe
            p.standardInput = FileHandle.nullDevice
            p.terminationHandler = { proc in
                let text = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                cont.resume(returning: (proc.terminationStatus, text))
            }
            do { try p.run() } catch { cont.resume(returning: (-1, error.localizedDescription)) }
        }
    }
}
