import Foundation
import Network

/// Finding receivers over Tailscale. Bonjour does not cross a tailnet, so the
/// tailnet's phones and tablets are dialed on the receiver port, and the ones
/// whose first message is a `hello` (PROTOCOL.md 6.1) are receivers. Same idea
/// as linux/crates/od-sender/src/tailscale.rs.
///
/// A probe reads the `hello` and closes without sending a byte. A receiver
/// parks such a newcomer while it has a session, so a probe never takes one over.
enum Tailnet {
    struct Peer: Equatable {
        let name: String
        let ip: String
    }

    struct Receiver: Hashable {
        let installID: String
        let name: String
        let ip: String
    }

    static let receiverPort: UInt16 = 9000
    private static let maxPeers = 16
    /// Longer than a LAN needs: the first packet to a peer may have to set up
    /// the tunnel over a mobile network.
    private static let probeTimeout: TimeInterval = 3

    // MARK: - Peers

    private struct Status: Decodable {
        let BackendState: String?
        let Peer: [String: PeerStatus]?   // null when there are none
    }

    private struct PeerStatus: Decodable {
        let HostName: String?
        let DNSName: String?
        let OS: String?
        let TailscaleIPs: [String]?
    }

    /// The phones and tablets in `tailscale status --json`, by name. Peers
    /// marked offline are included: that mark lags behind a device that just
    /// woke up. Computers are left alone, this runs every few seconds.
    static func mobilePeers(statusJSON: Data) -> [Peer] {
        guard let status = try? JSONDecoder().decode(Status.self, from: statusJSON),
              status.BackendState == "Running" else { return [] }
        let peers = (status.Peer ?? [:]).values.compactMap { peer -> Peer? in
            guard ["ios", "android"].contains(peer.OS?.lowercased() ?? ""),
                  let ips = peer.TailscaleIPs,
                  let ip = ips.first(where: { !$0.contains(":") }) ?? ips.first else { return nil }
            // iOS reports "localhost" as its host name; the DNS name is the
            // one shown in the Tailscale app.
            let dns = peer.DNSName?.split(separator: ".").first.map(String.init)
            let name = dns ?? peer.HostName ?? ip
            return Peer(name: name, ip: ip)
        }
        return Array(peers.sorted { ($0.name, $0.ip) < ($1.name, $1.ip) }.prefix(maxPeers))
    }

    private static let cliPaths = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]

    /// `tailscale status --json`, or nil when the CLI is missing, fails or hangs.
    private static func statusJSON() async -> Data? {
        guard let path = cliPaths.first(where: FileManager.default.isExecutableFile(atPath:)) else { return nil }
        return await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                let process = Process()
                process.executableURL = URL(fileURLWithPath: path)
                process.arguments = ["status", "--json"]
                // The app's own binary is the CLI only when told so; otherwise
                // it could open the app.
                process.environment = ProcessInfo.processInfo.environment
                    .merging(["TAILSCALE_BE_CLI": "1"]) { $1 }
                let output = Pipe()
                process.standardOutput = output
                process.standardError = FileHandle.nullDevice
                process.standardInput = FileHandle.nullDevice
                guard (try? process.run()) != nil else { return continuation.resume(returning: nil) }
                let kill = DispatchWorkItem { process.terminate() }
                DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 2, execute: kill)
                let data = output.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                kill.cancel()
                continuation.resume(returning: process.terminationStatus == 0 ? data : nil)
            }
        }
    }

    // MARK: - Probe

    /// The payload of the first message in `buffer`; nil while it is incomplete.
    /// Throws when it cannot be a control message.
    static func firstMessage(in buffer: Data) throws -> Data? {
        guard buffer.count >= 4 else { return nil }
        let length = buffer.prefix(4).reduce(0) { $0 << 8 | Int($1) }
        guard length > 0, length < 1 << 20 else { throw CocoaError(.fileReadCorruptFile) }
        guard buffer.count >= 4 + length else { return nil }
        return Data(buffer.dropFirst(4).prefix(length))
    }

    /// The install id in a `hello`; nil for any other message.
    static func installID(inHello message: Data) -> String? {
        struct Hello: Decodable { let type: String; let id: String? }
        guard let hello = try? JSONDecoder().decode(Hello.self, from: message),
              hello.type == "hello" else { return nil }
        return hello.id
    }

    private static func probe(_ peer: Peer) async -> Receiver? {
        guard let port = NWEndpoint.Port(rawValue: receiverPort) else { return nil }
        let queue = DispatchQueue(label: "tailnet-probe")
        let params = NWParameters.tcp
        params.preferNoProxies = true
        let connection = NWConnection(host: NWEndpoint.Host(peer.ip), port: port, using: params)
        return await withCheckedContinuation { continuation in
            var finished = false   // only touched on `queue`
            func finish(_ id: String?) {
                guard !finished else { return }
                finished = true
                connection.stateUpdateHandler = nil
                connection.cancel()
                continuation.resume(returning: id.map { Receiver(installID: $0, name: peer.name, ip: peer.ip) })
            }
            var buffer = Data()
            func receive() {
                connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { data, _, isComplete, error in
                    buffer.append(data ?? Data())
                    do {
                        if let message = try firstMessage(in: buffer) { return finish(installID(inHello: message)) }
                    } catch { return finish(nil) }
                    if isComplete || error != nil { finish(nil) } else { receive() }
                }
            }
            connection.stateUpdateHandler = { state in
                switch state {
                case .ready: receive()
                case .failed, .waiting, .cancelled: finish(nil)
                default: break
                }
            }
            queue.asyncAfter(deadline: .now() + probeTimeout) { finish(nil) }
            connection.start(queue: queue)
        }
    }

    /// Every receiver app running on the tailnet right now, except on the
    /// addresses in `skipping`.
    static func receivers(skipping: Set<String> = []) async -> [Receiver] {
        guard let json = await statusJSON() else { return [] }
        return await withTaskGroup(of: Receiver?.self) { group in
            for peer in mobilePeers(statusJSON: json) where !skipping.contains(peer.ip) {
                group.addTask { await probe(peer) }
            }
            var found: [Receiver] = []
            for await case let receiver? in group { found.append(receiver) }
            return found.sorted { $0.name < $1.name }
        }
    }
}
