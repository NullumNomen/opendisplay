import AVFoundation
import CoreMedia
import Network
import ScreenCaptureKit

/// The Mac's sound to the receiver, over its own UDP flow (PROTOCOL.md 6.9).
/// It shares nothing with the video path but the capture stream, so trouble
/// here costs the sound and never the picture.
final class AudioSender: NSObject, SCStreamOutput {
    let queue = DispatchQueue(label: "mac.audio", qos: .userInteractive)
    private let networkQueue = DispatchQueue(label: "mac.audio.network", qos: .userInteractive)

    // Everything below only on `queue`.
    private var encoder: AudioEncoder?
    private var refusedFormat = false
    private var heardSound = false
    private var gate = SilenceGate()
    private var sequence: UInt32 = 0
    private var flow: NWConnection?
    private var port: NWEndpoint.Port?
    private var ready = false
    private var sent = 0

    static func configure(_ config: SCStreamConfiguration) {
        config.capturesAudio = true
        config.sampleRate = AudioPacket.sampleRate
        config.channelCount = 2
        // Sound this app plays itself must not come back around.
        config.excludesCurrentProcessAudio = true
    }

    // MARK: - Network

    /// Send to `port` on the host the video connection reached. A repeated
    /// hello keeps the flow it has.
    func open(host: NWEndpoint.Host, port rawPort: Int) {
        queue.async { [self] in
            guard let value = UInt16(exactly: rawPort), value > 0,
                  let port = NWEndpoint.Port(rawValue: value) else { return dropFlow() }
            if let flow, self.port == port {
                switch flow.state {
                case .failed, .cancelled: break
                default: return
                }
            }
            dropFlow()
            let params = NWParameters.udp
            params.serviceClass = .interactiveVoice
            let flow = NWConnection(host: host, port: port, using: params)
            self.flow = flow
            self.port = port
            flow.stateUpdateHandler = { [weak self, weak flow] state in
                guard let self else { return }
                self.queue.async {
                    guard let flow, self.flow === flow else { return }
                    self.ready = state == .ready
                    switch state {
                    case .ready: Log.info("audio: channel open")
                    case .failed(let error), .waiting(let error): Log.info("audio: channel down (\(error))")
                    default: break
                    }
                }
            }
            flow.start(queue: networkQueue)
        }
    }

    func close() { queue.async { self.dropFlow() } }

    private func dropFlow() {
        flow?.cancel()
        flow = nil
        port = nil
        ready = false
    }

    // MARK: - Capture (on `queue`)

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of type: SCStreamOutputType) {
        guard type == .audio, let pcm = Self.pcm(from: sampleBuffer) else { return }
        if encoder == nil, !refusedFormat {
            encoder = AudioEncoder(source: pcm.format)
            refusedFormat = encoder == nil
            Log.info("audio: capturing \(pcm.format)\(refusedFormat ? " (cannot be encoded, no sound)" : "")")
        }
        guard let encoder else { return }
        if !heardSound, pcm.peak > 0.001 {
            heardSound = true
            Log.info(String(format: "audio: the Mac is playing sound (peak %.3f)", pcm.peak))
        }
        for encoded in encoder.encode(pcm, startMs: Self.wallClockMs(of: sampleBuffer)) {
            let verdict = gate.judge(silent: encoded.isSilent)
            guard verdict != .skip, ready, let flow else { continue }
            sequence &+= 1
            sent += 1
            let packet = AudioPacket(sequence: sequence, ptsMs: encoded.ptsMs, channels: encoder.channels,
                                     pausesAfter: verdict == .sendLast, payload: encoded.payload)
            flow.send(content: packet.encoded(), completion: .idempotent)
        }
    }

    /// Packets sent since the last call, to hold against what arrived.
    func takeSent(_ body: @escaping (Int) -> Void) {
        queue.async { body(self.sent); self.sent = 0 }
    }

    /// Capture time on the clock the video frames are stamped with.
    private static func wallClockMs(of sampleBuffer: CMSampleBuffer) -> Double {
        let age = CMClockGetTime(CMClockGetHostTimeClock())
            .seconds - CMSampleBufferGetPresentationTimeStamp(sampleBuffer).seconds
        let now = Date().timeIntervalSince1970
        return (age.isFinite && abs(age) < 5 ? now - age : now) * 1000
    }

    private static func pcm(from sampleBuffer: CMSampleBuffer) -> AVAudioPCMBuffer? {
        guard CMSampleBufferIsValid(sampleBuffer),
              let description = CMSampleBufferGetFormatDescription(sampleBuffer) else { return nil }
        let frames = AVAudioFrameCount(CMSampleBufferGetNumSamples(sampleBuffer))
        let format = AVAudioFormat(cmAudioFormatDescription: description)
        guard frames > 0, let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames) else { return nil }
        pcm.frameLength = frames
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(
            sampleBuffer, at: 0, frameCount: Int32(frames), into: pcm.mutableAudioBufferList) == noErr
        else { return nil }
        return pcm
    }
}
