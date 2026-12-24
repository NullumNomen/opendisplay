// Compiled into the sender and both receivers. Foundation only.
import Foundation

/// Decides which packet plays next. Packets leave the sender evenly spaced and
/// arrive in bursts; the output consumes them at a fixed rate. Holding a few
/// before starting gives a late one time to arrive.
///
/// "Queued" is what the output already took and has not played, so the delay
/// this adds is always `held + queued` packets. Not thread-safe.
struct AudioJitterBuffer {
    enum Step: Equatable {
        case play(AudioPacket)
        /// This packet is lost: play one packet of silence to keep the timing.
        case conceal
    }

    static let baseTarget = 5          // 50 ms
    static let maxTarget = 20          // 200 ms: later than this is worse than a gap
    static let slack = 8               // above the target before the oldest are dropped
    static let maxConcealed: Int32 = 5
    static let calmPackets = 3_000     // half a minute without a gap: ask for less again

    private var packets: [AudioPacket] = []
    private var expected: UInt32?
    private var started = false
    private var lastPlayedPauses = false
    private var sinceUnderrun = 0
    /// Packets still to be left out, because the output already has the rest.
    private var toSkip = 0

    /// Packets to collect before playback starts. Grows when the link proves
    /// too uneven, shrinks when it has been calm.
    private(set) var target = Self.baseTarget
    private(set) var underruns = 0
    private(set) var lost = 0
    private(set) var dropped = 0
    var held: Int { packets.count }

    mutating func insert(_ packet: AudioPacket, queued: Int) {
        if let expected, Int32(bitPattern: packet.sequence &- expected) < 0 {
            // Its turn has passed. A sender that starts over is far behind instead.
            if Int32(bitPattern: packet.sequence &- expected) > -1_000 { dropped += 1; return }
            reset()
        }
        sinceUnderrun += 1
        if sinceUnderrun % Self.calmPackets == 0 { target = max(Self.baseTarget, target - 1) }
        let index = packets.lastIndex { Int32(bitPattern: $0.sequence &- packet.sequence) <= 0 }
        if let index, packets[index].sequence == packet.sequence { return }
        packets.insert(packet, at: index.map { $0 + 1 } ?? 0)
        let depth = packets.count + queued - toSkip
        if depth > target + Self.slack { skip(depth - target) }
    }

    /// The next thing to hand to the output, or nil to wait.
    mutating func next(queued: Int) -> Step? {
        if !started {
            guard packets.count >= target || packets.last?.pausesAfter == true else { return nil }
            // There is silence now anyway: the moment to drop what is too old.
            if packets.count > target { skip(packets.count - target) }
            started = true
            expected = packets.first?.sequence
        }
        guard let first = packets.first else {
            if queued == 0 {
                started = false
                toSkip = 0
                if !lastPlayedPauses {
                    underruns += 1
                    sinceUnderrun = 0
                    target = min(Self.maxTarget, target + 2)
                }
            }
            return nil
        }
        if let expected, first.sequence != expected {
            let missing = Int32(bitPattern: first.sequence &- expected)
            if missing <= Self.maxConcealed {
                if queued > 2 { return nil }   // it may still arrive
                self.expected = expected &+ 1
                lost += 1
                return .conceal
            }
            lost += Int(missing)
        }
        packets.removeFirst()
        expected = first.sequence &+ 1
        if toSkip > 0 {
            toSkip -= 1
            dropped += 1
            return next(queued: queued)
        }
        lastPlayedPauses = first.pausesAfter
        return .play(first)
    }

    /// Forget the held packets, not what was learned about the link.
    mutating func reset() {
        packets.removeAll(keepingCapacity: true)
        expected = nil
        started = false
        lastPlayedPauses = false
        toSkip = 0
    }

    mutating func resetCounters() { underruns = 0; lost = 0; dropped = 0 }

    private mutating func skip(_ count: Int) {
        let skipped = packets.prefix(count)
        toSkip += count - skipped.count
        guard let last = skipped.last else { return }
        packets.removeFirst(skipped.count)
        dropped += skipped.count
        expected = packets.first?.sequence ?? last.sequence &+ 1
    }
}

/// How fast to play. Two clocks never agree, and one bad moment leaves the
/// buffer deeper than it needs to be. Playing up to 0.4 % faster or slower
/// corrects both without a cut; nobody hears it.
///
/// It looks at the packets left just before each arrival, the least the buffer
/// holds: that many were not needed, and those that are too few are missed.
struct PlaybackPace {
    static let window = 100            // packets, one second
    static let remembered = 10         // windows
    private var lowest = Int.max
    private var count = 0
    private var history: [Int] = []

    /// A new rate once per window, else nil.
    mutating func note(depth: Int) -> Float? {
        lowest = min(lowest, depth)
        count += 1
        guard count >= Self.window else { return nil }
        history.append(lowest)
        if history.count > Self.remembered { history.removeFirst() }
        lowest = .max
        count = 0
        // Quick to add a reserve, slow to take one away.
        if let latest = history.last, latest <= 1 { return 0.996 }
        switch history.min() ?? 0 {
        case ...3: return 1
        case 4: return 1.002
        default: return 1.004
        }
    }
}
