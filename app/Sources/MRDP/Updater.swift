import AppKit
import Foundation

/// GitHub 릴리스에서 새 버전을 확인하고 설치한다.
///
/// 저장소는 빌드할 때 Info.plist의 MRDPUpdateRepo("소유자/저장소")에 들어간다. 비어 있으면 기능이 꺼진다.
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
        return r.contains("/") ? r : nil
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
            var req = URLRequest(url: URL(string: "https://api.github.com/repos/\(repo)/releases/latest")!)
            req.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            req.setValue("M_RDP-updater", forHTTPHeaderField: "User-Agent")
            req.timeoutInterval = 20
            let (data, resp) = try await URLSession.shared.data(for: req)
            guard let http = resp as? HTTPURLResponse else { throw msg("응답이 없습니다") }
            if http.statusCode == 404 { throw msg("릴리스를 찾지 못했습니다") }
            guard http.statusCode == 200 else { throw msg("GitHub 응답 \(http.statusCode)") }
            let release = try JSONDecoder().decode(Release.self, from: data)
            let latest = release.tag_name.trimmingCharacters(in: CharacterSet(charactersIn: "vV "))
            guard Self.compare(latest, AppVersion.short) > 0 else {
                status = .upToDate
                return
            }
            guard let asset = release.assets.first(where: { $0.name.hasPrefix("M_RDP") && $0.name.hasSuffix(".pkg") }),
                  let url = URL(string: asset.browser_download_url), url.scheme == "https" else {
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
            let (tmp, resp) = try await URLSession.shared.download(from: url)
            guard (resp as? HTTPURLResponse)?.statusCode == 200 else { throw msg("내려받기 실패") }
            let dir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("M_RDP", isDirectory: true)
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let pkg = dir.appendingPathComponent("M_RDP-\(version).pkg")
            try? FileManager.default.removeItem(at: pkg)
            try FileManager.default.moveItem(at: tmp, to: pkg)
            try await Self.verify(pkg)

            status = .installing(version: version)
            ServerController.log("업데이트 설치 시작: \(version)")
            // 설치 스크립트가 이 앱을 끄고 새 버전을 띄운다. 암호 창에서 취소하면 그대로 남는다.
            let ok = try await Self.runInstaller(pkg: pkg, version: version)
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
    private static func verify(_ pkg: URL) async throws {
        let out = try await run("/usr/sbin/pkgutil", ["--payload-files", pkg.path])
        guard out.status == 0, out.text.contains("M_RDP.app/Contents/MacOS/MRDP") else {
            throw msg("받은 파일이 M_RDP 설치 파일이 아닙니다")
        }
    }

    /// 관리자 암호를 물어서 설치한다. 사용자가 취소하면 false.
    private static func runInstaller(pkg: URL, version: String) async throws -> Bool {
        let path = pkg.path.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        let script = """
        do shell script "/usr/sbin/installer -pkg " & quoted form of "\(path)" & " -target /" \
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
