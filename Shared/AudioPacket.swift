// Compiled into the sender and both receivers. Foundation only.
import Foundation

/// One datagram of the audio side channel (PROTOCOL.md 6.9), big-endian:
///
/// ```
/// [1] codec      1 = Opus, 48 kHz, 10 ms per packet
/// [1] flags      bit 0 = pause: silence follows, nothing more until there is sound
/// [1] channels
/// [1] reserved   0
/// [4] sequence   +1 per packet, wraps
/// [8] ptsMs      IEEE 754 double: capture time of the first sample, sender's clock
/// [.] payload    one Opus packet
/// ```
struct AudioPacket: Equatable {
    static let opus: UInt8 = 1
    static let sampleRate = 48_000
    static let framesPerPacket = 480
    static let milliseconds = 10
    static let headerSize = 16

    var sequence: UInt32
    var ptsMs: Double
    var channels = 2
    var pausesAfter = false
    var payload: Data

    func encoded() -> Data {
        var out = Data(capacity: Self.headerSize + payload.count)
        out.append(contentsOf: [Self.opus, pausesAfter ? 1 : 0, UInt8(clamping: channels), 0])
        withUnsafeBytes(of: sequence.bigEndian) { out.append(contentsOf: $0) }
        withUnsafeBytes(of: ptsMs.bitPattern.bigEndian) { out.append(contentsOf: $0) }
        out.append(payload)
        return out
    }

    /// Nil for anything this build cannot play. The bytes come from the
    /// network: a bad packet is dropped like a lost one.
    init?(_ data: Data) {
        let bytes = [UInt8](data.prefix(Self.headerSize))
        guard bytes.count == Self.headerSize, data.count > Self.headerSize,
              bytes[0] == Self.opus, (1...2).contains(bytes[2]) else { return nil }
        pausesAfter = bytes[1] & 1 != 0
        channels = Int(bytes[2])
        sequence = bytes[4..<8].reduce(0) { $0 << 8 | UInt32($1) }
        ptsMs = Double(bitPattern: bytes[8..<16].reduce(0) { $0 << 8 | UInt64($1) })
        guard ptsMs.isFinite else { return nil }
        payload = Data(data.dropFirst(Self.headerSize))
    }

    init(sequence: UInt32, ptsMs: Double, channels: Int = 2, pausesAfter: Bool = false, payload: Data) {
        self.sequence = sequence
        self.ptsMs = ptsMs
        self.channels = channels
        self.pausesAfter = pausesAfter
        self.payload = payload
    }
}
