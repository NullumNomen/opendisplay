import Foundation

/// The bitrate for a link of unknown and changing speed (a hotspot, someone
/// else's WiFi), from one look at the connection per second.
///
/// A too slow link shows in two places: frames wait on the Mac for room in the
/// send buffer, or they queue in the network and the round trip grows. One such
/// second can be a single keyframe, so it takes two in a row. The rate rises
/// again only while the stream makes use of it: a still screen says nothing
/// about what the link can carry.
struct LinkRate {
    struct Second {
        /// Bits handed to the network.
        var sentBits: Double
        /// The longest a frame waited to be taken off the Mac's hands.
        var worstSendWait: TimeInterval
        /// nil when nothing was measured.
        var smoothedRTT: TimeInterval?
        var minimumRTT: TimeInterval?
    }

    /// Text in motion is still readable at native resolution here.
    static let floor = 3_000_000
    static let start = 10_000_000

    let ceiling: Int
    private(set) var bitrate: Int
    private var baselineRTT: TimeInterval?
    private var slowSeconds = 0
    private var secondsSinceCut = 0

    init(ceiling: Int) {
        self.ceiling = max(ceiling, Self.floor)
        bitrate = min(self.ceiling, Self.start)
    }

    /// Returns whether `bitrate` changed.
    mutating func observe(_ second: Second) -> Bool {
        if let rtt = second.minimumRTT, rtt > 0 { baselineRTT = min(baselineRTT ?? rtt, rtt) }
        let load = second.sentBits / Double(bitrate)
        var slow = second.worstSendWait > 0.1
        // A mobile network's round trip jumps by itself: only ours to answer
        // for while we send a fair amount.
        if let rtt = second.smoothedRTT, let baselineRTT, load > 0.25 {
            slow = slow || rtt > baselineRTT * 1.5 + 0.06
        }
        let before = bitrate
        secondsSinceCut += 1
        if slow {
            slowSeconds += 1
            guard slowSeconds >= 2 else { return false }
            bitrate = max(Self.floor, Int(Double(bitrate) * (second.worstSendWait > 0.5 ? 0.5 : 0.7)))
            secondsSinceCut = 0
        } else {
            slowSeconds = 0
            guard secondsSinceCut >= 3, load > 0.4 else { return false }
            bitrate = min(ceiling, Int(Double(bitrate) * 1.2))
        }
        return bitrate != before
    }
}
