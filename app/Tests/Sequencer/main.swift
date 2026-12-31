// swiftc -parse-as-library app/Sources/MRDP/InputSequencer.swift app/Sources/MRDP/SpacePosition.swift app/Tests/Sequencer/main.swift -o /tmp/input-sequence
import Foundation

@main struct Test {
    @MainActor static func main() async {
        for kind: Int32 in 0...3 {
            precondition(InputSequencer.accepts(kind, epoch: 1, current: 1))
            precondition(InputSequencer.accepts(kind, epoch: 1, current: 2) == (kind >= 2))
        }
        var t = 1.0
        var source = "ABC"
        var events: [String] = []
        let queue = InputSequencer(now: { t }, current: { source })
        func add(_ kind: Int32, _ name: String) {
            queue.submit(kind) { events.append($0 ? name : "cancel " + name) }
        }
        add(1,"left")
        add(3,"up")
        add(0,"edit")
        add(1,"right")
        add(3,"up")
        add(1,"left")
        precondition(events == ["left","up","edit"])
        t += 0.30
        queue.spaceChanged()
        precondition(events.last == "edit")
        t += 0.05
        queue.drain()
        precondition(events.suffix(2) == ["right","up"])
        t += 0.53
        queue.drain()
        precondition(events.last == "left")
        add(1,"right")
        add(3,"release")
        add(2,"sync")
        precondition(events.suffix(3) == ["cancel right","release","sync"])
        queue.expectSource("Korean")
        add(0,"typing")
        t += 0.02
        queue.drain()
        precondition(events.last == "sync")
        source = "Korean"
        queue.drain()
        precondition(events.last == "typing")
        queue.expectSource("ABC")
        add(0,"timeout")
        t += 0.121
        queue.drain()
        precondition(events.last == "timeout")
        var attempts = 0
        queue.expectSource("ABC") { attempts += 1; source = "ABC" }
        add(0,"after retry")
        t += 0.041
        queue.drain()
        precondition(events.last == "after retry" && attempts == 1)
        queue.expectSource("Korean") { attempts += 1 }
        t += 0.041
        queue.drain()
        t += 0.041
        queue.drain()
        precondition(attempts == 2)
        queue.reset()
        queue.expectSource("Korean") { attempts += 1 }
        queue.reset()
        t += 0.2
        queue.drain()
        precondition(attempts == 2)
        var copied = false
        queue.expectCopy { copied }
        add(3, "copyUp")
        queue.submit(0, paste: true) { if $0 { events.append("paste") } }
        add(3, "pasteUp")
        precondition(events.last == "copyUp")
        copied = true
        queue.drain()
        precondition(events.suffix(2) == ["paste", "pasteUp"])
        queue.expectCopy { false }
        queue.submit(0, paste: true) { if $0 { events.append("timeoutPaste") } }
        t += 0.081
        queue.drain()
        precondition(events.last == "timeoutPaste")
        queue.expectCopy { false }
        queue.submit(0, paste: true) { events.append($0 ? "leak" : "cancelled") }
        queue.reset()
        precondition(events.last == "cancelled")
        for n in 0..<50 {
            add(1, "space-\(n)")
            add(3, "up-\(n)")
        }
        for n in 0..<50 {
            precondition(events.last == "up-\(n)")
            t += 0.30
            precondition(queue.spaceChanged())
            precondition(!queue.spaceChanged())
            t += 0.05
            queue.drain()
        }
        queue.reset()
        queue.localGuest = true
        events.removeAll()
        for index in 0..<4 {
            add(1, "space-\(index)")
            add(3, "release-\(index)")
            t += 0.039
        }
        precondition(events.isEmpty)
        t += 0.010
        queue.drain()
        precondition(events.isEmpty)
        t += 0.100
        queue.drain()
        for index in 0..<4 {
            t += 0.55
            queue.drain()
            precondition(events.count == (index + 1) * 2)
            precondition(events.last == "release-\(index)")
            t += 0.50
            precondition(queue.spaceChanged())
            t += 0.05
            queue.drain()
        }
        add(1, "cancelled")
        queue.reset()
        precondition(events.last == "cancel cancelled")
        add(0, "instant")
        precondition(events.last == "instant")
        queue.reset()
        events.removeAll()
        for n in 0..<6 {
            add(1, "burst-\(n)")
            t += 0.060
        }
        precondition(events.isEmpty)
        t += 0.001
        queue.drain()
        precondition(events == ["burst-0"])
        queue.reset()
        // 빨리 누르면 밀린 전환은 둘까지만 기다린다. 키를 떼는 입력은 버리지 않는다.
        queue.localGuest = false
        queue.reset()
        t += 5
        events.removeAll()
        func space(_ step: Int32, _ name: String) {
            queue.submit(1, step: step) { events.append($0 ? name : "drop " + name) }
            queue.submit(3) { if $0 { events.append("up") } }
            queue.submit(0, step: 2) { if $0 { events.append("win") } }
        }
        func settle() { for _ in 0..<40 { t += 0.53; queue.drain() } }
        func moves() -> [String] { events.filter { $0.hasPrefix("L") || $0.hasPrefix("R") } }
        for n in 0..<30 { space(1, "R\(n)"); t += 0.01 }
        settle()
        precondition(moves() == ["R0", "R1", "R2"])
        precondition(events.filter { $0.hasPrefix("drop") }.count == 27)
        precondition(events.filter { $0 == "up" }.count == 30 && events.filter { $0 == "win" }.count == 30)
        // 반대쪽을 누르면 기다리던 것은 버리고 바로 그쪽으로 간다.
        events.removeAll()
        for n in 0..<5 { space(1, "R\(n)") }
        space(-1, "L")
        settle()
        precondition(moves() == ["R0", "L"])
        // 천천히 누르면 하나도 버리지 않는다.
        events.removeAll()
        for n in 0..<6 { space(n % 2 == 0 ? 1 : -1, n % 2 == 0 ? "R" : "L"); t += 0.53; queue.drain() }
        precondition(moves() == ["R", "L", "R", "L", "R", "L"])
        // 사이에 글자를 쳤으면 그 글자가 갈 화면이 바뀌지 않게 앞의 전환은 그대로 둔다.
        settle()
        events.removeAll()
        space(1, "R0"); space(1, "R1")
        add(0, "Text")
        space(-1, "L")
        settle()
        precondition(events.filter { $0 != "up" && $0 != "win" } == ["R0", "R1", "Text", "L"])
        queue.reset()
        // 데스크톱이 둘일 때: 갈 곳이 없는 쪽은 기다리지 않고 버리고, 전환 중에는 옛 자리를 믿지 않는다.
        var place: (index: Int, count: Int)? = (0, 2)
        let edge = InputSequencer(now: { t }, position: { place }, current: { nil })
        var moved: [String] = []
        func press(_ step: Int32) { edge.submit(1, step: step) { moved.append(($0 ? "" : "x") + (step < 0 ? "L" : "R")) } }
        t += 5
        press(-1); press(-1); press(1)
        precondition(moved == ["xL", "xL", "R"])
        // R이 아직 넘어가는 중이라 자리는 0이다. L을 버리면 안 된다.
        press(-1)
        t += 0.53
        edge.drain()
        precondition(moved == ["xL", "xL", "R", "L"])
        // 넘어간 것이 확인되면 더 갈 곳이 없는 쪽은 바로 버리고 다음 것을 보낸다.
        t += 5
        moved = []
        press(1)
        press(1)
        t += 0.30
        place = (1, 2)
        edge.spaceChanged()
        t += 0.05
        edge.drain()
        precondition(moved == ["R", "xR"])
        t += 0.01
        press(-1)
        precondition(moved == ["R", "xR", "L"])
        // 자리를 읽지 못하면 예전처럼 모두 보낸다.
        t += 5
        moved = []
        place = nil
        press(-1); t += 0.53; press(-1)
        precondition(moved == ["L", "L"])
        precondition(SpacePosition.parse([]) == nil)
        precondition(SpacePosition.parse([["Spaces": [["ManagedSpaceID": 1], ["ManagedSpaceID": 3]], "Current Space": ["ManagedSpaceID": 3]]])! == (1, 2))
        precondition(SpacePosition.parse([["Spaces": [["ManagedSpaceID": 1]], "Current Space": ["ManagedSpaceID": 9]]]) == nil)
        let live = SpacePosition.read()
        print("지금 자리:", live.map { "\($0.index + 1)/\($0.count)" } ?? "모름")
        let real = InputSequencer(current: { nil })
        var posted = 0
        real.submit(1) { if $0 { posted += 1 } }
        real.submit(1) { if $0 { posted += 1 } }
        precondition(posted == 1)
        try? await Task.sleep(nanoseconds: 650_000_000)
        precondition(posted == 2)
        print("FIFO, reset, IME confirmation, timeout and delayed delivery passed")
    }
}
