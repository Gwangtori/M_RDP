import CMRDPCore
import Foundation
import Security

/// 접속 계정 (PLAN.md 6.1).
///
/// 비밀번호는 평문으로 저장하지 않는다. NT 해시(`$NTLM$:<hex>`)만
/// `~/Library/Application Support/M_RDP/credential`에 본인만 읽을 수 있게(600) 둔다.
/// NLA(NTLM) 인증에는 이 해시면 충분하다.
///
/// 키체인을 쓰지 않는 이유: Apple 개발자 서명이 없는 앱은 키체인 항목이 빌드의 해시에 묶여서,
/// 업데이트할 때마다 "키체인 접근 허용" 창이 뜬다. 접근 목록을 열어도 macOS가 붙이는
/// partition 검사는 끌 수 없다.
@MainActor
enum Account {
    private static let userKey = "rdpUsername"
    private static var cached: String?
    private static var loaded = false

    static var username: String {
        get { UserDefaults.standard.string(forKey: userKey) ?? NSUserName() }
        set { UserDefaults.standard.set(newValue, forKey: userKey) }
    }

    private static var fileURL: URL {
        ServerController.dataDir.appendingPathComponent("credential")
    }

    /// 서버에 넘길 인증 비밀 (`$NTLM$:<hex>`)
    static var secret: String? {
        if !loaded {
            cached = readFile() ?? migrateFromKeychain()
            loaded = true
        }
        return cached
    }

    static var isConfigured: Bool { !(secret ?? "").isEmpty }

    @discardableResult
    static func save(username: String, password: String) -> Bool {
        self.username = username
        guard let s = ntHash(password) else { return false }
        cached = s
        loaded = true
        return writeFile(s)
    }

    // MARK: 파일

    private static func readFile() -> String? {
        guard let s = try? String(contentsOf: fileURL, encoding: .utf8) else { return nil }
        let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.hasPrefix("$NTLM$:") ? t : nil
    }

    private static func writeFile(_ s: String) -> Bool {
        let fm = FileManager.default
        try? fm.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        // 먼저 600으로 만든 뒤 내용을 쓴다 (잠깐이라도 다른 사용자가 읽을 수 있는 틈이 없게)
        if !fm.fileExists(atPath: fileURL.path) {
            fm.createFile(atPath: fileURL.path, contents: nil, attributes: [.posixPermissions: 0o600])
        }
        try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: fileURL.path)
        do {
            let h = try FileHandle(forWritingTo: fileURL)
            defer { try? h.close() }
            try h.truncate(atOffset: 0)
            try h.write(contentsOf: Data(s.utf8))
            return true
        } catch {
            return false
        }
    }

    private static func ntHash(_ password: String) -> String? {
        var buf = [CChar](repeating: 0, count: 64)
        let n = password.withCString { mrdp_nt_hash($0, &buf, buf.count) }
        return n > 0 ? String(cString: buf) : nil
    }

    // MARK: 예전 버전(키체인)에서 옮기기 — 한 번만

    private static let legacyQuery: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "M_RDP",
        kSecAttrAccount as String: "rdp",
    ]

    /// 0.2.5 이하가 키체인에 넣어 둔 비밀번호를 해시로 바꿔 파일에 옮기고 키체인 항목은 지운다.
    /// 이때 키체인 허용 창이 마지막으로 한 번 뜰 수 있다.
    private static func migrateFromKeychain() -> String? {
        let key = "keychainMigrated"
        guard !UserDefaults.standard.bool(forKey: key) else { return nil }
        UserDefaults.standard.set(true, forKey: key)

        var query = legacyQuery
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data, let pw = String(data: data, encoding: .utf8), !pw.isEmpty,
              let s = ntHash(pw) else { return nil }
        guard writeFile(s) else { return nil }
        SecItemDelete(legacyQuery as CFDictionary)
        return s
    }
}
