/// 캡처를 시작했는데 화면이 한 장도 오지 않는 상태를 알아챈다.
/// 덮개를 닫은 채 꺼져 있던 화면을 깨우면 macOS가 캡처는 시작시키고 화면은 주지 않는 일이 있다.
struct CaptureWatch {
    enum Step: Equatable { case restart, rebuild }

    private var since: Double?
    /// 화면이 오지 않아 다시 시도한 횟수
    private(set) var attempts = 0

    var waiting: Bool { since != nil }

    /// 새 접속
    mutating func reset() { since = nil; attempts = 0 }

    /// 캡처가 시작됨: 첫 화면을 기다린다. 다시 시작한 것이면 횟수는 이어진다.
    mutating func began(at now: Double) { since = now }

    /// 캡처가 멈춤: 기다릴 것이 없다.
    mutating func ended() { since = nil }

    /// 첫 화면이 옴. 그동안 다시 시도한 횟수를 돌려준다.
    mutating func arrived() -> Int {
        defer { reset() }
        return attempts
    }

    /// 기다릴 만큼 기다렸으면 할 일을 돌려준다. 캡처 다시 시작과 가상 화면 다시 만들기를 번갈아 하고,
    /// 여섯 번이 지나면 창이 계속 옮겨 다니지 않게 10초마다 캡처만 다시 시작한다.
    mutating func overdue(at now: Double) -> Step? {
        guard let since, now - since >= (attempts < 6 ? 2 : 10) else { return nil }
        attempts += 1
        self.since = now
        return attempts <= 6 && attempts % 2 == 0 ? .rebuild : .restart
    }

    /// 오래 안 될 때 로그가 쌓이지 않게 한다.
    var shouldLog: Bool { attempts <= 6 || attempts % 30 == 0 }
}
