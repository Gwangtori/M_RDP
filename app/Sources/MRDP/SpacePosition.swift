import Foundation

/// 지금 데스크톱이 몇 번째인지 읽는다. 끝에서 더 넘기려는 단축키는 아무 일도 하지 않으므로 기다릴 필요가 없다.
/// 공개된 방법이 없어 macOS 내부 함수를 찾아 쓴다. 없거나 모르는 모양이면 nil이고, 그러면 예전처럼 기다린다.
@MainActor
enum SpacePosition {
    private typealias Connection = @convention(c) () -> Int32
    private typealias CopySpaces = @convention(c) (Int32) -> Unmanaged<CFArray>?

    private static let functions: (Connection, CopySpaces)? = {
        guard let library = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY),
              let connection = dlsym(library, "SLSMainConnectionID"),
              let copy = dlsym(library, "SLSCopyManagedDisplaySpaces") else { return nil }
        return (unsafeBitCast(connection, to: Connection.self), unsafeBitCast(copy, to: CopySpaces.self))
    }()

    static func read() -> (index: Int, count: Int)? {
        guard let (connection, copy) = functions,
              let displays = copy(connection())?.takeRetainedValue() as? [[String: Any]] else { return nil }
        return parse(displays)
    }

    /// 화면이 여럿이면 어느 화면이 넘어갈지 알 수 없다.
    nonisolated static func parse(_ displays: [[String: Any]]) -> (index: Int, count: Int)? {
        guard displays.count == 1,
              let spaces = displays[0]["Spaces"] as? [[String: Any]],
              let current = (displays[0]["Current Space"] as? [String: Any])?["ManagedSpaceID"] as? Int,
              let index = spaces.firstIndex(where: { $0["ManagedSpaceID"] as? Int == current }) else { return nil }
        return (index, spaces.count)
    }
}
