import Foundation

/// Keep input in wire order while Spaces, the input source or a copy settles.
@MainActor
final class InputSequencer {
    nonisolated static func accepts(_ kind: Int32, epoch: UInt64, current: UInt64) -> Bool {
        kind == 2 || kind == 3 || epoch == current
    }

    private struct Entry {
        let kind: Int32
        let paste: Bool
        /// -1 / 1 왼쪽 / 오른쪽 화면 전환, 2 순서가 바뀌어도 되는 입력, 0 그 밖
        let step: Int32
        let post: (Bool) -> Void
    }
    private var pending: [Entry] = []
    // A local VM loses keyboard focus as soon as its own Space moves.
    // Only that peer needs a short window to receive the rest of a burst.
    var localGuest = false
    private var burstLimit: TimeInterval?
    private var nextSpace: TimeInterval = 0
    private var spaceStarted: TimeInterval?
    private var copy: (deadline: TimeInterval, ready: () -> Bool)?
    private var ime: (id: String, retryAt: TimeInterval, deadline: TimeInterval, retry: (() -> Void)?)?
    private var wake: DispatchSourceTimer?
    private var draining = false
    private let now: () -> TimeInterval
    private let current: () -> String?
    /// 지금 데스크톱의 자리와 개수. 모르면 nil
    private let position: () -> (index: Int, count: Int)?
    /// 마지막 전환이 끝나면 있을 자리와, 그 전환을 보낸 시각
    private var expected: Int?
    private var lastSpace: TimeInterval = -1
    /// 이만큼 지나면 전환이 끝난 것으로 보고 지금 자리를 믿는다.
    private static let settled: TimeInterval = 1.0

    init(now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         position: @escaping () -> (index: Int, count: Int)? = { nil },
         current: @escaping () -> String?) {
        self.now = now
        self.position = position
        self.current = current
    }

    func expectSource(_ id: String, retry: (() -> Void)? = nil) {
        let start = now()
        ime = (id, start + 0.040, start + 0.120, retry)
        // Confirm even if no following key arrives. Never toggle a second time.
        if !draining { drain() }
    }

    @discardableResult
    func spaceChanged() -> Bool {
        guard let start = spaceStarted, now() <= nextSpace else { return false }
        spaceStarted = nil
        // A notification may arrive early in the animation. Give the
        // compositor two more frames, without waiting the full timeout.
        nextSpace = min(nextSpace, max(start + 0.25, now() + 0.040))
        if !pending.isEmpty { drain() }
        return true
    }

    func expectCopy(ready: @escaping () -> Bool) {
        copy = (now() + 0.080, ready)
    }

    func reset() {
        wake?.cancel()
        wake = nil
        nextSpace = 0
        burstLimit = nil
        spaceStarted = nil
        expected = nil
        copy = nil
        ime = nil
        let old = pending
        pending.removeAll()
        // Release already posted keys even when focus or the connection is lost.
        for item in old { item.post(item.kind == 3) }
    }

    /// 화면 전환은 한 번에 0.25~0.5초가 걸려, 빨리 누르면 몇십 번이 밀려 손을 뗀 뒤에도 계속 넘어간다.
    /// 기다리는 전환은 둘까지만 두고, 반대쪽을 누르면 기다리던 것을 버리고 새 방향으로 간다.
    private static let maxWaitingSpaces = 2

    /// 새 전환을 줄에 넣을지. 글자 입력이나 클릭보다 앞에 있는 전환은 건드리지 않는다.
    private func admitSpace(_ step: Int32) -> Bool {
        var waiting = 0
        var dropped: [Entry] = []
        for index in pending.indices.reversed() {
            let item = pending[index]
            if item.kind == 1 && item.step == step { waiting += 1 }
            else if item.kind == 1 && item.step == -step { dropped.append(pending.remove(at: index)) }
            else if item.kind != 3 && item.step != 2 { break }
        }
        for item in dropped { item.post(false) }
        return waiting < Self.maxWaitingSpaces
    }

    func submit(_ kind: Int32, paste: Bool = false, step: Int32 = 0, _ post: @escaping (Bool) -> Void) {
        if kind == 2 { reset(); post(true); return }
        if kind == 1 && localGuest {
            let time = now()
            if let limit = burstLimit {
                // Don't let the first switch take focus in the middle of a
                // burst. A held key cannot extend the deadline indefinitely.
                nextSpace = min(limit, max(nextSpace, time + 0.140))
            } else if pending.isEmpty && time >= nextSpace {
                spaceStarted = nil
                burstLimit = time + 0.360
                nextSpace = time + 0.160
            }
        }
        if kind == 1 && step != 0 && !localGuest && !admitSpace(step) { post(false); return }
        pending.append(Entry(kind: kind, paste: paste, step: step, post: post))
        if wake == nil || pending.count >= 512 { drain() }
    }

    /// 이 방향으로 넘어갈 데스크톱이 있는지. 앞의 전환이 끝났는지 모르면 있다고 본다 (단축키를 잃지 않게).
    private func moves(_ step: Int32, at time: TimeInterval) -> Bool {
        guard let place = position() else { expected = nil; lastSpace = time; return true }
        let known = expected == nil ? time - lastSpace >= Self.settled || lastSpace < 0
            : place.index == expected || time - lastSpace >= Self.settled
        let from = known ? place.index : (expected ?? place.index)
        let to = from + Int(step)
        if known && !(0..<place.count).contains(to) { return false }
        expected = min(max(to, 0), place.count - 1)
        lastSpace = time
        return true
    }

    func drain() {
        guard !draining else { return }
        draining = true
        defer { draining = false }
        wake?.cancel()
        wake = nil
        while !pending.isEmpty || ime != nil {
            let time = now()
            var wait: TimeInterval = 0
            if let target = ime {
                if current() == target.id || time >= target.deadline { ime = nil }
                else {
                    if time >= target.retryAt, let retry = target.retry {
                        ime?.retry = nil
                        retry()
                        continue
                    }
                    wait = 0.006
                }
            }
            if pending.first?.kind == 1 { wait = max(wait, nextSpace - time) }
            if pending.first?.paste == true, let target = copy {
                if time >= target.deadline || target.ready() { copy = nil }
                else { wait = max(wait, 0.004) }
            }
            // Bound memory even if a client floods us while waiting.
            if wait > 0 && pending.count < 512 {
                // asyncAfter는 기다리는 시간의 10%까지 늦게 깨운다.
                let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .main)
                timer.schedule(deadline: .now() + wait, leeway: .milliseconds(1))
                timer.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.drain() } }
                wake = timer
                timer.resume()
                return
            }
            guard !pending.isEmpty else { return }
            let item = pending.removeFirst()
            if item.kind == 1 {
                if item.step != 0 && !localGuest && !moves(item.step, at: time) { item.post(false); continue }
                burstLimit = nil
                spaceStarted = time
                nextSpace = time + (localGuest ? 1.25 : 0.52)
            }
            item.post(true)
        }
    }
}
