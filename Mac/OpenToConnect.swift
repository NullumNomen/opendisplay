import Foundation

/// Decides when a receiver that shows up on the network is connected without a
/// click on the Mac ("open the app on the iPad to connect").
///
/// Receivers are known by install id, never by service name: iOS advertises
/// every iPad as "iPad", so a name would match a stranger's device as well.
struct OpenToConnectPolicy {
    /// How long a receiver that just left is ignored. Its Bonjour record
    /// outlives the app by about a second. A record still there afterwards
    /// belongs to an app that is running again.
    static let settleSeconds: TimeInterval = 5

    private enum Hold: Equatable {
        /// The receiver left (app quit, link lost).
        case until(Date)
        /// The user disconnected it on the Mac, or the session could not
        /// start. Holds until the app goes away, so only opening it again
        /// connects.
        case untilGone
    }

    private var holds: [String: Hold] = [:]
    private var visible: Set<String> = []

    /// The install ids currently advertised. A record that went away releases
    /// its hold: the next time it appears, the app was opened again.
    mutating func receiversVisible(_ ids: Set<String>) {
        visible = ids
        holds = holds.filter { ids.contains($0.key) }
    }

    mutating func receiverLeft(_ id: String, now: Date = Date()) {
        guard visible.contains(id), holds[id] != .untilGone else { return }
        holds[id] = .until(now.addingTimeInterval(Self.settleSeconds))
    }

    mutating func holdUntilReopened(_ id: String) {
        guard visible.contains(id) else { return }
        holds[id] = .untilGone
    }

    /// Connecting by hand overrules any hold.
    mutating func userConnected(_ id: String) {
        holds[id] = nil
    }

    func shouldConnect(_ id: String, known: Set<String>, now: Date = Date()) -> Bool {
        guard known.contains(id), visible.contains(id) else { return false }
        switch holds[id] {
        case nil: return true
        case .until(let date): return now >= date
        case .untilGone: return false
        }
    }
}

/// Which receivers are open on the tailnet, from repeated looks. Nothing
/// announces a change there and a probe can get lost on a mobile network, so
/// both appearing and leaving take two looks in a row. The second look also
/// gives a device that is on this network the time to announce itself.
struct TailnetSightings {
    private var hits: [String: Int] = [:]
    private var misses: [String: Int] = [:]

    /// Receivers seen and not yet known to be gone.
    var present: Set<String> { Set(hits.keys) }

    mutating func looked(found: Set<String>) {
        for id in found {
            hits[id, default: 0] += 1
            misses[id] = nil
        }
        for id in present.subtracting(found) {
            misses[id, default: 0] += 1
            if misses[id, default: 0] >= 2 {
                hits[id] = nil
                misses[id] = nil
            }
        }
    }

    func confirmed(_ id: String) -> Bool { hits[id, default: 0] >= 2 }
}
