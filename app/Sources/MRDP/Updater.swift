import AppKit
import CryptoKit
import Foundation

/// GitHub 릴리스에서 새 버전을 확인하고 설치한다.
///
/// 저장소는 빌드할 때 Info.plist의 MRDPUpdateRepo(저장소 번호 또는 "소유자/저장소")에 들어간다. 비어 있으면 기능이 꺼진다.
/// 최신 릴리스(태그 vX.Y.Z)에 붙은 M_RDP-X.Y.Z.pkg를 받아서 관리자 암호를 묻고 설치한다.
/// 설치 스크립트가 실행 중인 앱을 끄고 새 버전을 다시 띄운다.
@MainActor
final class Updater {
    enum Status: Equatable {
        case idle
        case checking
        case upToDate
        case available(version: String)
        case downloading(version: String)
        case installing(version: String)
        case failed(String)
    }

    static let repo: String? = {
        let r = (Bundle.main.object(forInfoDictionaryKey: "MRDPUpdateRepo") as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if let id = UInt64(r), id > 0 { return "repositories/\(id)" }
        return r.contains("/") ? "repos/\(r)" : nil
    }()

    static var isConfigured: Bool { repo != nil }

    private(set) var status: Status = .idle { didSet { onChange(status) } }
    var onChange: (Status) -> Void = { _ in }

    private var assetURL: URL?
    private var timer: Timer?

    /// 켜진 뒤 잠시 있다가 한 번, 그 뒤로 12시간마다 확인한다.
    func startAutomaticChecks() {
        guard Self.isConfigured else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self] in
            Task { await self?.check(userInitiated: false) }
        }
        timer = Timer.scheduledTimer(withTimeInterval: 12 * 3600, repeats: true) { [weak self] _ in
            Task { await self?.check(userInitiated: false) }
        }
    }

    func check(userInitiated: Bool) async {
        guard let repo = Self.repo else { return }
        switch status {
        case .checking, .downloading, .installing: return
        default: break
        }
        status = .checking
        do {
            var req = URLRequest(url: URL(string: "https://api.github.com/\(repo)/releases/latest")!)
            req.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            req.setValue("M_RDP-updater", forHTTPHeaderField: "User-Agent")
            req.timeoutInterval = 20
            let (data, resp) = try await URLSession.shared.data(for: req)
            guard let http = resp as? HTTPURLResponse else { throw msg("응답이 없습니다") }
            if http.statusCode == 404 { throw msg("릴리스를 찾지 못했습니다") }
            guard http.statusCode == 200 else { throw msg("GitHub 응답 \(http.statusCode)") }
            let release = try JSONDecoder().decode(Release.self, from: data)
            let latest = release.tag_name.trimmingCharacters(in: CharacterSet(charactersIn: "vV "))
            // 버전은 파일 이름·암호 창 문구에 들어가므로 숫자와 점만 받는다.
            guard Self.isPlainVersion(latest) else { throw msg("릴리스 버전 형식이 이상합니다: \(latest)") }
            guard Self.compare(latest, AppVersion.short) > 0 else {
                status = .upToDate
                return
            }
            // 태그와 같은 버전의 설치 파일만 받는다 (잘못 올린 예전 파일로 내려가지 않게).
            guard let asset = release.assets.first(where: { $0.name == "M_RDP-\(latest).pkg" }),
                  let url = URL(string: asset.browser_download_url), url.scheme == "https", url.host == "github.com" else {
                throw msg("새 버전 \(latest)에 설치 파일이 없습니다")
            }
            assetURL = url
            status = .available(version: latest)
            ServerController.log("업데이트 있음: \(AppVersion.short) → \(latest)")
        } catch {
            // 자동 확인이 실패하면(오프라인 등) 조용히 넘어간다.
            status = userInitiated ? .failed(error.localizedDescription) : .idle
        }
    }

    func install() async {
        guard case .available(let version) = status, let url = assetURL else { return }
        status = .downloading(version: version)
        do {
            // 메모리로 받아 바로 해시를 낸다. 파일은 사용자 폴더에 있어서 나중에 바뀔 수 있으므로,
            // 관리자 권한으로 설치할 때 이 해시와 다시 맞춰 본다.
            let (data, resp) = try await URLSession.shared.data(from: url)
            guard (resp as? HTTPURLResponse)?.statusCode == 200, !data.isEmpty else { throw msg("내려받기 실패") }
            let digest = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
            let dir = Self.cacheDir
            try? FileManager.default.removeItem(at: dir) // 예전에 받은 설치 파일도 같이 지운다
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700])
            let pkg = dir.appendingPathComponent("M_RDP-\(version).pkg")
            try data.write(to: pkg, options: .withoutOverwriting)
            defer { try? FileManager.default.removeItem(at: dir) }
            try await Self.verify(pkg)

            status = .installing(version: version)
            ServerController.log("업데이트 설치 시작: \(version)")
            // 먼저 암호 없이 앱만 바꿔 끼운다. 안 되면 설치 프로그램(암호 필요)으로.
            do {
                try await Self.replaceInPlace(pkg: pkg, version: version)
                return
            } catch {
                ServerController.log("암호 없는 업데이트 실패, 설치 프로그램으로: \(error.localizedDescription)")
            }
            // 설치 스크립트가 이 앱을 끄고 새 버전을 띄운다. 암호 창에서 취소하면 그대로 남는다.
            let ok = try await Self.runInstaller(pkg: pkg, version: version, sha256: digest)
            if !ok {
                status = .available(version: version)
            }
        } catch {
            ServerController.log("업데이트 실패: \(error.localizedDescription)")
            status = .failed(error.localizedDescription)
            DispatchQueue.main.asyncAfter(deadline: .now() + 6) { [weak self] in
                if case .failed = self?.status { self?.status = .available(version: version) }
            }
        }
    }

    // MARK: 도우미

    /// 받은 파일이 M_RDP 설치 패키지인지 확인한다 (다른 패키지가 설치되지 않도록).
    /// 암호 없이 업데이트: 설치 파일을 풀어 새 앱을 /Applications에 복사하고 이름만 바꿔 끼운다.
    /// /Applications는 관리자 그룹이 쓸 수 있어서 이름 바꾸기는 암호 없이 된다 (예전 앱이 root 소유여도).
    private static func replaceInPlace(pkg: URL, version: String) async throws {
        let fm = FileManager.default
        let apps = URL(fileURLWithPath: "/Applications")
        let current = apps.appendingPathComponent("M_RDP.app")
        guard Bundle.main.bundleURL.standardizedFileURL == current.standardizedFileURL else {
            throw msg("/Applications에서 실행 중이 아님")
        }
        let work = fm.temporaryDirectory.appendingPathComponent("M_RDP-update-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: work) }
        let ex = try await run("/usr/sbin/pkgutil", ["--expand-full", pkg.path, work.path])
        guard ex.status == 0 else { throw msg("설치 파일 풀기 실패") }
        let found = fm.enumerator(at: work, includingPropertiesForKeys: nil)?
            .compactMap { $0 as? URL }
            .first { $0.lastPathComponent == "M_RDP.app" && $0.path.contains("/Payload/") }
        guard let newApp = found else { throw msg("설치 파일에 앱이 없음") }
        let newVersion = Bundle(url: newApp)?.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        guard newVersion == version else { throw msg("설치 파일 버전(\(newVersion ?? "?"))이 릴리스(\(version))와 다름") }
        let sig = try await run("/usr/bin/codesign", ["--verify", "--strict", newApp.path])
        guard sig.status == 0 else { throw msg("새 앱 서명 확인 실패") }

        let staged = apps.appendingPathComponent(".M_RDP-\(version)-new.app")
        let old = apps.appendingPathComponent(".M_RDP-old-\(Int(Date().timeIntervalSince1970)).app")
        try? fm.removeItem(at: staged)
        let cp = try await run("/usr/bin/ditto", [newApp.path, staged.path])
        guard cp.status == 0 else { try? fm.removeItem(at: staged); throw msg("새 앱 복사 실패") }
        do {
            try fm.moveItem(at: current, to: old)
        } catch {
            try? fm.removeItem(at: staged)
            throw error
        }
        do {
            try fm.moveItem(at: staged, to: current)
        } catch {
            try? fm.moveItem(at: old, to: current)
            try? fm.removeItem(at: staged)
            throw error
        }
        // 예전 앱은 지운다 (root 소유라 못 지우면 숨김 이름으로 남고, 다음 설치 때 지워진다)
        try? fm.removeItem(at: old)
        cleanupOldCopies()
        ServerController.log("업데이트 완료(암호 없이): \(version), 다시 실행")
        // 이 앱이 꺼진 뒤 새 앱을 띄운다
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = ["-c", "sleep 1.5; /usr/bin/open \"$0\"", current.path]
        try p.run()
        await MainActor.run { NSApp.terminate(nil) }
    }

    /// 예전 업데이트에서 남은 숨김 앱 지우기 (지울 수 있는 것만)
    static func cleanupOldCopies() {
        let fm = FileManager.default
        let apps = URL(fileURLWithPath: "/Applications")
        for name in (try? fm.contentsOfDirectory(atPath: apps.path)) ?? [] where name.hasPrefix(".M_RDP-") {
            try? fm.removeItem(at: apps.appendingPathComponent(name))
        }
    }

    private static func verify(_ pkg: URL) async throws {
        let out = try await run("/usr/sbin/pkgutil", ["--payload-files", pkg.path])
        guard out.status == 0, out.text.contains("M_RDP.app/Contents/MacOS/MRDP") else {
            throw msg("받은 파일이 M_RDP 설치 파일이 아닙니다")
        }
    }

    /// 관리자 암호를 물어서 설치한다. 사용자가 취소하면 false.
    /// 설치 파일은 사용자 폴더에 있어 다른 프로그램이 바꿔 넣을 수 있으므로, root만 쓸 수 있는 곳에
    /// 복사한 뒤 받을 때 낸 해시와 같은지 확인하고 그 복사본을 설치한다.
    private static func runInstaller(pkg: URL, version: String, sha256: String) async throws -> Bool {
        guard isPlainVersion(version), sha256.count == 64, sha256.allSatisfy(\.isHexDigit) else {
            throw msg("설치 정보가 이상합니다")
        }
        let path = pkg.path.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        let shell = "d=$(/usr/bin/mktemp -d /private/tmp/mrdp-update.XXXXXX) || exit 1; " +
            "/bin/cp \"$0\" \"$d/u.pkg\" && " +
            "[ \"$(/usr/bin/shasum -a 256 \"$d/u.pkg\" | /usr/bin/cut -d \" \" -f 1)\" = \(sha256) ] " +
            "|| { /bin/rm -rf \"$d\"; echo 'M_RDP: 설치 파일 해시가 다름'; exit 3; }; " +
            "/usr/sbin/installer -pkg \"$d/u.pkg\" -target /; rc=$?; /bin/rm -rf \"$d\"; exit $rc"
        let script = """
        do shell script "/bin/sh -c " & quoted form of "\(shell.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))" & " " & quoted form of "\(path)" \
        with prompt "M_RDP를 \(version) 버전으로 업데이트합니다." with administrator privileges
        """
        let out = try await run("/usr/bin/osascript", ["-e", script])
        if out.status == 0 { return true }
        if out.text.contains("-128") { return false } // 사용자가 취소
        throw msg("설치 실패: \(out.text.trimmingCharacters(in: .whitespacesAndNewlines))")
    }

    private static func run(_ exe: String, _ args: [String]) async throws -> (status: Int32, text: String) {
        try await withCheckedThrowingContinuation { cont in
            let p = Process()
            p.executableURL = URL(fileURLWithPath: exe)
            p.arguments = args
            let pipe = Pipe()
            p.standardOutput = pipe
            p.standardError = pipe
            p.terminationHandler = { proc in
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                cont.resume(returning: (proc.terminationStatus, String(decoding: data, as: UTF8.self)))
            }
            do { try p.run() } catch { cont.resume(throwing: error) }
        }
    }

    static var cacheDir: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("M_RDP", isDirectory: true)
    }

    /// 숫자와 점만 (예: 0.2.97)
    nonisolated static func isPlainVersion(_ v: String) -> Bool {
        let parts = v.split(separator: ".", omittingEmptySubsequences: false)
        return (1...4).contains(parts.count) && parts.allSatisfy { !$0.isEmpty && $0.count <= 6 && $0.allSatisfy(\.isASCII) && $0.allSatisfy(\.isNumber) }
    }

    /// "0.2.10" 과 "0.2.9" 비교: 양수면 a가 더 새 버전
    nonisolated static func compare(_ a: String, _ b: String) -> Int {
        let pa = a.split(separator: ".").map { Int($0) ?? 0 }
        let pb = b.split(separator: ".").map { Int($0) ?? 0 }
        for i in 0..<max(pa.count, pb.count) {
            let x = i < pa.count ? pa[i] : 0
            let y = i < pb.count ? pb[i] : 0
            if x != y { return x < y ? -1 : 1 }
        }
        return 0
    }

    private struct Release: Decodable {
        let tag_name: String
        let assets: [Asset]
    }

    private struct Asset: Decodable {
        let name: String
        let browser_download_url: String
    }
}

private func msg(_ s: String) -> NSError {
    NSError(domain: "M_RDP.update", code: 1, userInfo: [NSLocalizedDescriptionKey: s])
}
