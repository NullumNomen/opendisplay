// Compiled into the sender and both receivers.
import AVFoundation
import Foundation
import Network

/// Receives and plays the sender's sound (PROTOCOL.md 6.9). It runs beside the
/// video on its own queue: a device that cannot play still shows the picture.
final class AudioReceiver {
    /// The port that can be offered in `hello`, or nil while nothing listens.
    var onPortChange: ((UInt16?) -> Void)?
    /// Health of the last five seconds, only while sound arrives.
    var onReport: (([String: Any]) -> Void)?

    private let port: UInt16
    private let queue = DispatchQueue(label: "receiver.audio", qos: .userInteractive)

    // Everything below only on `queue`.
    private var listener: NWListener?
    private var flow: NWConnection?
    private var peer: NWEndpoint.Host?
    private var paused = false
    private var clockOffsetMs: Double?

    private var buffer = AudioJitterBuffer()
    private var decoder: AudioDecoder?
    private var engine: AVAudioEngine?
    private var player = AVAudioPlayerNode()
    private var speed = AVAudioUnitVarispeed()
    private var pace = PlaybackPace()
    private var queued = 0
    /// Buffers of a stopped player still report back; they belong to an old run.
    private var run = 0
    private var retryAfter = Date.distantPast
    private var configurationObserver: NSObjectProtocol?

    private var received = 0
    private var undecodable = 0
    private var restarts = 0
    private var consumed = 0          // packets the output has finished since it started
    private var slippedMs = 0.0       // silence the output had to add since it started
    private var peak: Float = 0
    private var delays: [Double] = []
    private var reportedAt = Date()

    /// Packets the output may hold. It takes several at once and says so late:
    /// with only a few it could run dry while more were waiting.
    private static let maxQueued = 12

    init(port: UInt16) { self.port = port }

    // MARK: - Listening

    func listen() {
        queue.async { [self] in
            stopListening()
            let params = NWParameters.udp
            params.allowLocalEndpointReuse = true
            params.serviceClass = .interactiveVoice
            guard let nwPort = NWEndpoint.Port(rawValue: port),
                  let listener = try? NWListener(using: params, on: nwPort) else {
                Log.info("audio: cannot listen on udp :\(port)")
                return
            }
            self.listener = listener
            listener.newConnectionHandler = { [weak self, weak listener] flow in
                guard let self, let listener, self.listener === listener,
                      case .hostPort(let host, _) = flow.endpoint,
                      let peer = self.peer, Self.sameHost(host, peer) else { flow.cancel(); return }
                self.flow?.cancel()
                self.flow = flow
                self.buffer.reset()
                Log.info("audio: receiving")
                flow.start(queue: self.queue)
                self.receive(on: flow)
            }
            listener.stateUpdateHandler = { [weak self, weak listener] state in
                guard let self, let listener, self.listener === listener else { return }
                switch state {
                case .ready: self.onPortChange?(self.port)
                case .failed(let error):
                    Log.info("audio: listener failed (\(error))")
                    self.stopListening()
                default: break
                }
            }
            listener.start(queue: queue)
        }
    }

    func stop() {
        queue.async { [self] in
            stopListening()
            peer = nil
            stopPlayback()
        }
    }

    private func stopListening() {
        flow?.cancel()
        flow = nil
        guard listener != nil else { return }
        listener?.cancel()
        listener = nil
        onPortChange?(nil)
    }

    /// Only this host may be heard: the one the video session is with.
    func beginSession(with host: NWEndpoint.Host?) {
        queue.async { [self] in
            flow?.cancel()
            flow = nil
            peer = host
            clockOffsetMs = nil
            buffer = AudioJitterBuffer()   // maybe another network
            stopPlayback()
        }
    }

    func setPaused(_ paused: Bool) {
        queue.async { [self] in
            self.paused = paused
            if paused { stopPlayback() }
        }
    }

    /// Sender's clock minus ours, from the video session's pings.
    func setClockOffset(_ offset: Double) { queue.async { self.clockOffsetMs = offset } }

    /// The same machine can show up as IPv4 and as IPv4 mapped into IPv6.
    static func sameHost(_ a: NWEndpoint.Host, _ b: NWEndpoint.Host) -> Bool {
        func key(_ host: NWEndpoint.Host) -> Data? {
            switch host {
            case .ipv4(let address): return address.rawValue
            case .ipv6(let address): return address.asIPv4?.rawValue ?? address.rawValue
            default: return nil
            }
        }
        guard let a = key(a), let b = key(b) else { return false }
        return a == b
    }

    private func receive(on flow: NWConnection) {
        flow.receiveMessage { [weak self] data, _, _, error in
            guard let self, self.flow === flow else { return }
            if let error {
                Log.info("audio: receive error (\(error))")
                flow.cancel()
                self.flow = nil
                return
            }
            if let data, let packet = AudioPacket(data) { self.accept(packet) }
            self.receive(on: flow)
        }
    }

    // MARK: - Playback

    private func accept(_ packet: AudioPacket) {
        received += 1
        if !paused {
            if let engine, !engine.isRunning { stopPlayback(); restarts += 1 }   // interrupted
            if engine != nil, let rate = pace.note(depth: buffer.held + queued), rate != speed.rate {
                speed.rate = rate
            }
            buffer.insert(packet, queued: queued)
            fill()
        }
        reportIfDue()
    }

    private func fill() {
        while queued < Self.maxQueued, let step = buffer.next(queued: queued) {
            switch step {
            case .conceal:
                if let silence = decoder?.silence() { schedule(silence) }
            case .play(let packet):
                if decoder?.channels != packet.channels {
                    stopPlayback(keepingBuffer: true)
                    decoder = AudioDecoder(channels: packet.channels)
                }
                guard let decoder, let pcm = decoder.decode(packet.payload) else { undecodable += 1; continue }
                if engine == nil {
                    // Starting takes longer than the buffer lasts: collect anew.
                    _ = startEngine(for: decoder.format)
                    buffer.reset()
                    return
                }
                peak = max(peak, pcm.peak)
                if let clockOffsetMs {
                    let now = Date().timeIntervalSince1970 * 1000 + clockOffsetMs
                    delays.append(now - packet.ptsMs + Double(queued * AudioPacket.milliseconds) + outputLatencyMs)
                }
                schedule(pcm)
            }
        }
    }

    private func schedule(_ pcm: AVAudioPCMBuffer) {
        guard engine?.isRunning == true else { return }
        queued += 1
        let run = self.run
        player.scheduleBuffer(pcm) { [weak self] in
            guard let self else { return }
            self.queue.async {
                guard run == self.run else { return }
                self.queued -= 1
                self.consumed += 1
                self.fill()
            }
        }
    }

    private func startEngine(for format: AVAudioFormat) -> Bool {
        if let engine, engine.isRunning { return true }
        guard Date() >= retryAfter else { return false }
        #if os(iOS)
        let session = AVAudioSession.sharedInstance()
        do {
            // Mixing: a second display should not stop the music already playing.
            try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try session.setPreferredIOBufferDuration(0.01)
            try session.setActive(true)
        } catch {
            Log.info("audio: session refused (\(error))")
        }
        #endif
        let engine = AVAudioEngine()
        player = AVAudioPlayerNode()
        speed = AVAudioUnitVarispeed()
        pace = PlaybackPace()
        engine.attach(player)
        engine.attach(speed)
        engine.connect(player, to: speed, format: format)
        engine.connect(speed, to: engine.mainMixerNode, format: format)
        do {
            try engine.start()
        } catch {
            Log.info("audio: output would not start (\(error))")
            retryAfter = Date().addingTimeInterval(2)
            return false
        }
        self.engine = engine
        // Headphones came or went: the engine stops and is wired for the old output.
        configurationObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil) { [weak self] _ in
                guard let self else { return }
                self.queue.async {
                    guard self.engine === engine else { return }
                    self.restarts += 1
                    self.stopPlayback()
                }
            }
        player.play()
        Log.info("audio: playing")
        return true
    }

    private func stopPlayback(keepingBuffer: Bool = false) {
        run += 1
        queued = 0
        consumed = 0
        slippedMs = 0
        if !keepingBuffer { buffer.reset() }
        if let configurationObserver { NotificationCenter.default.removeObserver(configurationObserver) }
        configurationObserver = nil
        guard let engine else { return }
        self.engine = nil
        player.stop()
        engine.stop()
    }

    /// Silence the output added in this window because it had nothing to play:
    /// its clock runs on while the count of finished packets stands still.
    private func takeSlip() -> Double {
        guard let node = player.lastRenderTime, node.isSampleTimeValid,
              let time = player.playerTime(forNodeTime: node), time.sampleRate > 0 else { return 0 }
        let total = Double(time.sampleTime) / time.sampleRate * 1000
            - Double(consumed * AudioPacket.milliseconds)
        defer { slippedMs = total }
        return total - slippedMs
    }

    private var outputLatencyMs: Double {
        #if os(iOS)
        let session = AVAudioSession.sharedInstance()
        return (session.outputLatency + session.ioBufferDuration) * 1000
        #else
        return (engine?.outputNode.presentationLatency ?? 0) * 1000
        #endif
    }

    private func reportIfDue() {
        let elapsed = Date().timeIntervalSince(reportedAt)
        guard elapsed >= 5 else { return }
        // After a pause the window is old: start over instead of reporting it.
        if elapsed < 10 {
            let sorted = delays.sorted()
            onReport?([
                "type": "audioStats", "got": received, "lost": buffer.lost, "gaps": buffer.underruns,
                "dropped": buffer.dropped, "bad": undecodable, "restarts": restarts,
                "target": buffer.target * AudioPacket.milliseconds,
                "delay": sorted.isEmpty ? 0 : sorted[sorted.count / 2].rounded(),
                "peak": (Double(peak) * 1000).rounded() / 1000,
                "playing": engine?.isRunning == true,
                "silence": takeSlip().rounded(), "output": outputLatencyMs.rounded(),
                "rate": (Double(speed.rate) * 1000).rounded() / 1000,
            ])
        }
        buffer.resetCounters()
        received = 0; undecodable = 0; restarts = 0; peak = 0
        delays.removeAll(keepingCapacity: true)
        reportedAt = Date()
    }
}
