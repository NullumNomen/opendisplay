import AVFoundation

/// Cuts captured sound into 10 ms packets and encodes them as Opus.
final class AudioEncoder {
    struct Encoded: Equatable {
        let payload: Data
        let ptsMs: Double
        let isSilent: Bool
    }

    static let bitRate = 128_000

    let channels: Int
    private let source: AVAudioFormat
    private let converter: AVAudioConverter
    private let opus: AVAudioFormat
    private var frame: AVAudioPCMBuffer
    private var frameStartMs = 0.0

    /// Nil when `source` is not 48 kHz planar float, mono or stereo: the
    /// format the capture is configured for.
    init?(source: AVAudioFormat) {
        let channels = Int(source.channelCount)
        guard (1...2).contains(channels), source.sampleRate == Double(AudioPacket.sampleRate),
              source.commonFormat == .pcmFormatFloat32, !source.isInterleaved || channels == 1,
              let opus = AudioCodec.opusFormat(channels: channels),
              let converter = AVAudioConverter(from: source, to: opus),
              let frame = Self.emptyFrame(source) else { return nil }
        converter.bitRate = Self.bitRate
        self.channels = channels
        self.source = source
        self.opus = opus
        self.converter = converter
        self.frame = frame
    }

    /// `startMs` is the capture time of the first sample in `pcm`.
    func encode(_ pcm: AVAudioPCMBuffer, startMs: Double) -> [Encoded] {
        guard pcm.format == source, let input = pcm.floatChannelData else { return [] }
        var out: [Encoded] = []
        var read = 0
        let total = Int(pcm.frameLength)
        while read < total {
            guard let data = frame.floatChannelData else { return out }
            let filled = Int(frame.frameLength)
            if filled == 0 { frameStartMs = startMs + Double(read) * 1000 / source.sampleRate }
            let count = min(total - read, AudioPacket.framesPerPacket - filled)
            for channel in 0..<channels {
                (data[channel] + filled).update(from: input[channel] + read, count: count)
            }
            frame.frameLength = AVAudioFrameCount(filled + count)
            read += count
            guard filled + count == AudioPacket.framesPerPacket else { break }
            if let encoded = encodeFrame() { out.append(encoded) }
            guard let fresh = Self.emptyFrame(source) else { return out }
            frame = fresh
        }
        return out
    }

    private func encodeFrame() -> Encoded? {
        let out = AVAudioCompressedBuffer(format: opus, packetCapacity: 1,
                                          maximumPacketSize: converter.maximumOutputPacketSize)
        guard AudioCodec.convert(converter, frame, to: out), out.byteLength > 0 else { return nil }
        return Encoded(payload: Data(bytes: out.data, count: Int(out.byteLength)),
                       ptsMs: frameStartMs, isSilent: frame.peak < 0.00002)
    }

    private static func emptyFrame(_ format: AVAudioFormat) -> AVAudioPCMBuffer? {
        AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(AudioPacket.framesPerPacket))
    }
}

/// After a second of silence nothing is sent until there is sound again.
struct SilenceGate {
    enum Verdict: Equatable { case send, sendLast, skip }
    static let packets = 100
    private var silent = Self.packets   // starts closed

    mutating func judge(silent isSilent: Bool) -> Verdict {
        guard isSilent else { silent = 0; return .send }
        guard silent < Self.packets else { return .skip }
        silent += 1
        return silent == Self.packets ? .sendLast : .send
    }
}
