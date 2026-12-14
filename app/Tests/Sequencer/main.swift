// swiftc -parse-as-library app/Sources/MRDP/InputSequencer.swift app/Tests/Sequencer/main.swift -o /tmp/input-sequence
import Foundation

@main struct Test {
    @MainActor static func main() async {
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
        t += 0.5
        queue.drain()
        precondition(events.suffix(2) == ["right","up"])
        t += 0.5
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
