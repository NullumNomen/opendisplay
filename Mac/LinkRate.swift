import Foundation

/// The bitrate for a link of unknown and changing speed (a hotspot, someone
/// else's WiFi), from regular looks at the connection.
///
/// A slow link first shows as a backlog: bytes the stack accepted but has not
/// put on the network. The send buffer takes hundreds of KB before a send has
/// to wait, which on a 3 Mbps link is most of a second of delay, so waiting
/// for that is too late. While there is a backlog the network runs at its
/// limit, so what went out is also a measurement of that limit: go just below
/// it in one step. Rising again is quick at first and careful near the last
/// known limit, and only happens while the stream makes use of the rate: a
/// still screen says nothing about what the link can carry.
struct LinkRate {
    struct Look {
        var duration: TimeInterval
        /// Bits that went out on the network.
        var sentBits: Double
        /// Bits accepted and not out yet, at the end of the look.
        var backlogBits: Double
        /// nil when nothing was measured.
        var smoothedRTT: TimeInterval?
        var minimumRTT: TimeInterval?
    }

    static let floor = 1_500_000
    static let start = 6_000_000
    /// More delay than this in the backlog is a link that cannot keep up.
    static let tolerableDelay: TimeInterval = 0.1

    let ceiling: Int
    private(set) var bitrate: Int
    /// Time the backlog needs to drain at the speed last seen.
    private(set) var backlogDelay: TimeInterval = 0
    private var baselineRTT: TimeInterval?
    private var limit: Double?               // bits/s, last measured
    private var sinceLimit: TimeInterval = 0

    init(ceiling: Int) {
        self.ceiling = max(ceiling, Self.floor)
        bitrate = min(self.ceiling, Self.start)
    }

    /// Returns whether `bitrate` changed.
    mutating func observe(_ look: Look) -> Bool {
        guard look.duration > 0 else { return false }
        if let rtt = look.minimumRTT, rtt > 0 { baselineRTT = min(baselineRTT ?? rtt, rtt) }
        let before = bitrate
        let speed = look.sentBits / look.duration
        backlogDelay = look.backlogBits / max(speed, Double(Self.floor) / 2)
        // The queue can also be in the network. A mobile network's round trip
        // jumps by itself: only ours to answer for while we send a fair amount.
        var queuedInNetwork = false
        if let rtt = look.smoothedRTT, let baselineRTT, speed > Double(bitrate) * 0.25 {
            queuedInNetwork = rtt > baselineRTT * 2 + 0.1
        }
        sinceLimit += look.duration
        if backlogDelay > Self.tolerableDelay || queuedInNetwork {
            limit = speed
            sinceLimit = 0
            // Never up, and not to nothing on one bad look.
            let target = min(Double(bitrate) * 0.9, max(speed * 0.8, Double(bitrate) * 0.4))
            bitrate = max(Self.floor, Int(target))
        } else if sinceLimit > 1, speed > Double(bitrate) * 0.5 {
            if sinceLimit > 20 { limit = nil }   // networks change
            let nearLimit = limit.map { Double(bitrate) > $0 * 0.75 } ?? false
            bitrate = min(ceiling, Int(Double(bitrate) * pow(nearLimit ? 1.03 : 1.25, look.duration)))
        }
        return bitrate != before
    }
}
