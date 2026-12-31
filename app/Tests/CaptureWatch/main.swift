// swiftc -parse-as-library app/Sources/MRDP/CaptureWatch.swift app/Tests/CaptureWatch/main.swift -o /tmp/capture-watch
@main struct Test {
    static func main() {
        // 정상 접속: 첫 화면이 오면 아무것도 하지 않는다. 그 뒤 화면이 멈춰 있어도 마찬가지다.
        var w = CaptureWatch()
        w.began(at: 0)
        precondition(w.overdue(at: 0.7) == nil && w.waiting)
        precondition(w.arrived() == 0 && !w.waiting)
        precondition(w.overdue(at: 1000) == nil)

        // 화면이 오지 않음: 2초마다 번갈아 시도한다. 다시 시작해도 횟수가 이어진다.
        var steps: [CaptureWatch.Step] = []
        var t = 0.0
        w.began(at: t)
        for _ in 0..<6 {
            precondition(w.overdue(at: t + 1.9) == nil)
            t += 2
            steps.append(w.overdue(at: t)!)
            w.ended()
            precondition(w.overdue(at: t + 100) == nil)   // 캡처가 없는 동안은 기다리지 않는다
            w.began(at: t)
        }
        precondition(steps == [.restart, .rebuild, .restart, .rebuild, .restart, .rebuild])

        // 그 뒤에는 10초마다 캡처만 다시 시작하고 로그를 줄인다.
        var logged = 0
        for _ in 0..<60 {
            precondition(w.overdue(at: t + 9.9) == nil)
            t += 10
            precondition(w.overdue(at: t) == .restart)
            if w.shouldLog { logged += 1 }
        }
        precondition(logged == 2)
        precondition(w.arrived() == 66 && w.attempts == 0)

        // 새 접속은 처음부터 센다.
        w.began(at: t)
        _ = w.overdue(at: t + 2)
        w.reset()
        precondition(w.attempts == 0 && !w.waiting)
        print("capture watch passed")
    }
}
