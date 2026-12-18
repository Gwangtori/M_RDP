import Carbon

/// 한/영 입력 소스 전환 (PLAN.md 4.3).
/// Caps Lock 키 이벤트를 Mac에 넘기는 대신 TIS API로 입력 소스를 직접 바꾼다.
enum InputSourceSwitcher {
    struct Source {
        let id: String
        let ref: TISInputSource
        var isKorean: Bool { id.contains("Korean") }
    }

    /// 현재 활성화되어 선택 가능한 키보드 입력 소스 목록
    static func enabledSources() -> [Source] {
        let filter: [String: Any] = [
            kTISPropertyInputSourceCategory as String: kTISCategoryKeyboardInputSource as String,
            kTISPropertyInputSourceIsSelectCapable as String: true,
        ]
        guard let list = TISCreateInputSourceList(filter as CFDictionary, false)?
            .takeRetainedValue() as? [TISInputSource] else { return [] }
        return list.compactMap { src in
            guard let id = stringProperty(src, kTISPropertyInputSourceID) else { return nil }
            return Source(id: id, ref: src)
        }
    }

    static func currentSourceID() -> String? {
        guard let cur = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue() else { return nil }
        return stringProperty(cur, kTISPropertyInputSourceID)
    }

    static var isKoreanActive: Bool { currentSourceID()?.contains("Korean") ?? false }

    /// 한글 ↔ 영문 전환. 성공하면 바뀐 입력 소스 ID를 돌려준다.
    @discardableResult
    static func toggle() -> String? {
        let sources = enabledSources()
        let target: Source?
        if isKoreanActive {
            target = sources.first { $0.id == "com.apple.keylayout.ABC" }
                ?? sources.first { $0.id.hasPrefix("com.apple.keylayout.") }
        } else {
            target = sources.first { $0.id == "com.apple.inputmethod.Korean.2SetKorean" }
                ?? sources.first { $0.isKorean }
        }
        guard let t = target, TISSelectInputSource(t.ref) == noErr else { return nil }
        return t.id
    }

    static func reselect(_ id: String) {
        guard currentSourceID() != id, let target = enabledSources().first(where: { $0.id == id }) else { return }
        TISSelectInputSource(target.ref)
    }

    private static func stringProperty(_ src: TISInputSource, _ key: CFString) -> String? {
        guard let ptr = TISGetInputSourceProperty(src, key) else { return nil }
        return Unmanaged<CFString>.fromOpaque(ptr).takeUnretainedValue() as String
    }
}
