// Compiled into the sender and both receivers.
import AVFoundation

/// Opus through AVAudioConverter, one packet at a time. Opus because it adds
/// 4 ms; AAC-LC adds 44 ms.
enum AudioCodec {
    static func pcmFormat(channels: Int) -> AVAudioFormat? {
        AVAudioFormat(standardFormatWithSampleRate: Double(AudioPacket.sampleRate),
                      channels: AVAudioChannelCount(channels))
    }

    static func opusFormat(channels: Int) -> AVAudioFormat? {
        var description = AudioStreamBasicDescription(
            mSampleRate: Double(AudioPacket.sampleRate), mFormatID: kAudioFormatOpus,
            mFormatFlags: 0, mBytesPerPacket: 0,
            mFramesPerPacket: UInt32(AudioPacket.framesPerPacket),
            mBytesPerFrame: 0, mChannelsPerFrame: UInt32(channels),
            mBitsPerChannel: 0, mReserved: 0)
        return AVAudioFormat(streamDescription: &description)
    }

    /// Run the converter over exactly one input buffer.
    static func convert(_ converter: AVAudioConverter, _ input: AVAudioBuffer,
                        to output: AVAudioBuffer) -> Bool {
        var supplied = false
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, inputStatus in
            if supplied {
                inputStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            inputStatus.pointee = .haveData
            return input
        }
        return status != .error && error == nil
    }
}

final class AudioDecoder {
    let channels: Int
    let format: AVAudioFormat
    private let opus: AVAudioFormat
    private let converter: AVAudioConverter

    init?(channels: Int) {
        guard let opus = AudioCodec.opusFormat(channels: channels),
              let format = AudioCodec.pcmFormat(channels: channels),
              let converter = AVAudioConverter(from: opus, to: format) else { return nil }
        self.channels = channels
        self.format = format
        self.opus = opus
        self.converter = converter
    }

    func decode(_ payload: Data) -> AVAudioPCMBuffer? {
        guard !payload.isEmpty,
              let pcm = AVAudioPCMBuffer(pcmFormat: format,
                                         frameCapacity: AVAudioFrameCount(AudioPacket.framesPerPacket))
        else { return nil }
        let input = AVAudioCompressedBuffer(format: opus, packetCapacity: 1,
                                            maximumPacketSize: payload.count)
        payload.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            input.data.copyMemory(from: base, byteCount: payload.count)
        }
        input.byteLength = UInt32(payload.count)
        input.packetCount = 1
        input.packetDescriptions?.pointee = AudioStreamPacketDescription(
            mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(payload.count))
        guard AudioCodec.convert(converter, input, to: pcm), pcm.frameLength > 0 else { return nil }
        return pcm
    }

    func silence() -> AVAudioPCMBuffer? {
        let frames = AVAudioFrameCount(AudioPacket.framesPerPacket)
        guard let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames),
              let data = pcm.floatChannelData else { return nil }
        pcm.frameLength = frames
        for channel in 0..<channels { data[channel].update(repeating: 0, count: Int(frames)) }
        return pcm
    }
}

extension AVAudioPCMBuffer {
    /// Loudest sample, 0...1. Float formats only.
    var peak: Float {
        guard let data = floatChannelData else { return 0 }
        let samples = Int(frameLength) * (format.isInterleaved ? Int(format.channelCount) : 1)
        var peak: Float = 0
        for channel in 0..<(format.isInterleaved ? 1 : Int(format.channelCount)) {
            for i in 0..<samples { peak = max(peak, abs(data[channel][i])) }
        }
        return peak
    }
}
