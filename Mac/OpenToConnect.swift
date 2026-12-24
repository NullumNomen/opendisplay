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
