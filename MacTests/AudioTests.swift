import AVFoundation
import Network
import XCTest

final class AudioTests: XCTestCase {
    private func packet(_ sequence: UInt32, pauses: Bool = false) -> AudioPacket {
        AudioPacket(sequence: sequence, ptsMs: Double(sequence) * 10, pausesAfter: pauses, payload: Data([1]))
    }

    private func played(_ step: AudioJitterBuffer.Step?) -> UInt32? {
        if case .play(let packet)? = step { return packet.sequence }
        return nil
    }

    private func started(at first: UInt32 = 1) -> AudioJitterBuffer {
        var buffer = AudioJitterBuffer()
        for i in 0..<UInt32(AudioJitterBuffer.baseTarget) { buffer.insert(packet(first &+ i), queued: 0) }
        return buffer
    }

    // MARK: Packet

    func testPacketSurvivesTheWire() {
        let original = AudioPacket(sequence: .max, ptsMs: 1_766_534_400_123.5, channels: 1,
                                   pausesAfter: true, payload: Data([9, 8, 7]))
        // As a slice too: it must not be read from index zero.
        let wire = Data([0, 0]) + original.encoded()
        XCTAssertEqual(AudioPacket(original.encoded()), original)
        XCTAssertEqual(AudioPacket(wire.dropFirst(2)), original)
    }

    func testUnreadablePacketsAreRefused() {
        let good = packet(1).encoded()
        XCTAssertNil(AudioPacket(Data()))
        XCTAssertNil(AudioPacket(good.prefix(AudioPacket.headerSize)))
        for (index, value) in [(0, UInt8(7)), (2, 0), (2, 3)] {
            var bad = good
            bad[index] = value
            XCTAssertNil(AudioPacket(bad))
        }
    }

    // MARK: Jitter buffer

    func testWaitsForTheTargetThenPlaysInOrder() {
        var buffer = AudioJitterBuffer()
        for i in [2, 1, 4, 3] as [UInt32] {
            buffer.insert(packet(i), queued: 0)
            XCTAssertNil(buffer.next(queued: 0))
        }
        buffer.insert(packet(5), queued: 0)
        XCTAssertEqual((1...5).compactMap { _ in played(buffer.next(queued: 0)) }, [1, 2, 3, 4, 5])
    }

    func testSequenceWraps() {
        var buffer = started(at: .max - 1)
        XCTAssertEqual((1...5).compactMap { _ in played(buffer.next(queued: 0)) }, [UInt32.max - 1, .max, 0, 1, 2])
        XCTAssertEqual(buffer.lost, 0)
    }

    func testMissingPacketIsAwaitedThenConcealed() {
        var buffer = started()
        for _ in 1...5 { _ = buffer.next(queued: 0) }
        buffer.insert(packet(7), queued: 3)
        XCTAssertNil(buffer.next(queued: 3), "there is still time for it")
        XCTAssertEqual(buffer.next(queued: 1), .conceal)
        XCTAssertEqual(played(buffer.next(queued: 2)), 7)
        XCTAssertEqual(buffer.lost, 1)
        buffer.insert(packet(6), queued: 2)
        XCTAssertNil(buffer.next(queued: 2), "too late to be played")
    }

    func testUnderrunDeepensTheBufferButAPauseDoesNot() {
        var buffer = started()
        for _ in 1...5 { _ = buffer.next(queued: 0) }
        XCTAssertNil(buffer.next(queued: 2))
        XCTAssertEqual(buffer.underruns, 0, "the output still has sound")
        XCTAssertNil(buffer.next(queued: 0))
        XCTAssertEqual(buffer.underruns, 1)
        XCTAssertGreaterThan(buffer.target, AudioJitterBuffer.baseTarget)

        var paused = AudioJitterBuffer()
        paused.insert(packet(1, pauses: true), queued: 0)
        XCTAssertEqual(played(paused.next(queued: 0)), 1)
        XCTAssertNil(paused.next(queued: 0))
        XCTAssertEqual(paused.underruns, 0)
        XCTAssertEqual(paused.target, AudioJitterBuffer.baseTarget)
    }

    func testABurstDoesNotBecomeDelay() {
        var buffer = started()
        _ = buffer.next(queued: 0)
        for i in 6...60 as ClosedRange<UInt32> { buffer.insert(packet(i), queued: 0) }
        XCTAssertLessThanOrEqual(buffer.held, AudioJitterBuffer.baseTarget + AudioJitterBuffer.slack)
        XCTAssertEqual(played(buffer.next(queued: 0)).map { $0 > 40 }, true)
    }

    func testOverflowInsideTheOutputIsLeftOut() {
        var buffer = started()
        for _ in 1...5 { _ = buffer.next(queued: 0) }
        buffer.insert(packet(6), queued: 20)   // the output holds it all
        for i in 7...40 as ClosedRange<UInt32> { buffer.insert(packet(i), queued: 0) }
        while buffer.next(queued: 0) != nil {}
        XCTAssertGreaterThanOrEqual(buffer.dropped, 15)
        XCTAssertEqual(buffer.lost, 0)
    }

    func testPaceFollowsTheReserve() {
        func rate(_ depths: [Int]) -> Float? {
            var pace = PlaybackPace()
            return depths.flatMap { Array(repeating: $0, count: PlaybackPace.window) }
                .compactMap { pace.note(depth: $0) }.last
        }
        XCTAssertEqual(rate([3]), 1)
        XCTAssertEqual(try XCTUnwrap(rate([9])), 1.004, accuracy: 0.0001)
        XCTAssertEqual(try XCTUnwrap(rate([0])), 0.996, accuracy: 0.0001)
        XCTAssertEqual(rate([2, 9, 9]), 1, "it was needed a moment ago")
        XCTAssertGreaterThan(try XCTUnwrap(rate([2] + Array(repeating: 9, count: 10))), 1)
    }

    func testRestartedSenderIsHeard() {
        var buffer = started(at: 500_000)
        _ = buffer.next(queued: 0)
        for i in 1...5 as ClosedRange<UInt32> { buffer.insert(packet(i), queued: 0) }
        XCTAssertEqual(played(buffer.next(queued: 0)), 1)
    }

    /// Any arrival order, loss and output depth: nothing plays twice or backwards.
    func testNeverPlaysOutOfOrder() {
        var random = SystemRandomNumberGenerator()
        var buffer = AudioJitterBuffer()
        var pending: [(at: Int, packet: AudioPacket)] = []
        var queued = 0
        var last: UInt32?
        var count = 0
        for tick in 0..<40_000 {
            let sequence = UInt32.max - 20_000 &+ UInt32(tick)
            if Int.random(in: 0..<50, using: &random) > 0 {
                pending.append((tick + Int.random(in: 0...(tick % 9_000 < 500 ? 30 : 4), using: &random), packet(sequence)))
            }
            for item in pending where item.at <= tick { buffer.insert(item.packet, queued: queued) }
            pending.removeAll { $0.at <= tick }
            queued = max(0, queued - 1)
            while queued < 4, let step = buffer.next(queued: queued) {
                queued += 1
                guard let sequence = played(step) else { continue }
                if let last { XCTAssertGreaterThan(Int32(bitPattern: sequence &- last), 0) }
                last = sequence
                count += 1
            }
            XCTAssertLessThanOrEqual(buffer.held + queued, buffer.target + AudioJitterBuffer.slack + 1)
        }
        XCTAssertGreaterThan(count, 34_000)
    }

    // MARK: Silence

    func testGateClosesAfterASecondAndOpensAtOnce() {
        var gate = SilenceGate()
        XCTAssertEqual(gate.judge(silent: true), .skip, "nothing has played yet")
        XCTAssertEqual(gate.judge(silent: false), .send)
        let verdicts = (0..<SilenceGate.packets + 1).map { _ in gate.judge(silent: true) }
        XCTAssertEqual(verdicts.filter { $0 == .sendLast }.count, 1)
        XCTAssertEqual(verdicts.suffix(2), [.sendLast, .skip])
        XCTAssertEqual(gate.judge(silent: false), .send)
    }

    // MARK: Codec

    func testSoundSurvivesUnevenChunksOnBothChannels() throws {
        let format = try XCTUnwrap(AudioCodec.pcmFormat(channels: 2))
        let encoder = try XCTUnwrap(AudioEncoder(source: format))
        let decoder = try XCTUnwrap(AudioDecoder(channels: 2))
        var position = 0
        var energy = [Float](repeating: 0, count: 2)
        var encoded: [AudioEncoder.Encoded] = []
        for size in Array(repeating: [960, 333, 1024, 7], count: 20).flatMap({ $0 }) {
            let pcm = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(size)))
            pcm.frameLength = AVAudioFrameCount(size)
            for i in 0..<size {
                let phase = 2 * Float.pi * 440 * Float((position + i) % 48_000) / 48_000
                pcm.floatChannelData![0][i] = 0.5 * sin(phase)
                pcm.floatChannelData![1][i] = 0.1 * sin(phase)
            }
            encoded += encoder.encode(pcm, startMs: 1000 + Double(position) / 48)
            position += size
        }
        XCTAssertEqual(encoded.count, position / AudioPacket.framesPerPacket)
        for (index, item) in encoded.enumerated() {
            XCTAssertEqual(item.ptsMs, 1000 + Double(index * 10), accuracy: 0.01)
            XCTAssertLessThan(item.payload.count, 1200)
            let pcm = try XCTUnwrap(decoder.decode(item.payload))
            for channel in 0...1 {
                for i in 0..<Int(pcm.frameLength) { energy[channel] = max(energy[channel], abs(pcm.floatChannelData![channel][i])) }
            }
        }
        XCTAssertEqual(energy[0], 0.5, accuracy: 0.1)
        XCTAssertEqual(energy[1], 0.1, accuracy: 0.05)
    }

    func testSilenceIsRecognized() throws {
        let format = try XCTUnwrap(AudioCodec.pcmFormat(channels: 2))
        let encoder = try XCTUnwrap(AudioEncoder(source: format))
        let quiet = try XCTUnwrap(AudioDecoder(channels: 2)?.silence())
        XCTAssertEqual(encoder.encode(quiet, startMs: 0).map(\.isSilent), [true])
    }

    func testGarbageDoesNotCrashTheDecoder() throws {
        let decoder = try XCTUnwrap(AudioDecoder(channels: 2))
        XCTAssertNil(decoder.decode(Data()))
        for seed in 0..<50 { _ = decoder.decode(Data((0..<40).map { UInt8(truncatingIfNeeded: $0 * 31 + seed * 17) })) }
    }

    // MARK: Who may be heard

    func testOnlyTheSessionsHostMatches() throws {
        let v4 = try XCTUnwrap(IPv4Address("192.0.2.7"))
        let mapped = try XCTUnwrap(IPv6Address("::ffff:192.0.2.7"))
        XCTAssertTrue(AudioReceiver.sameHost(.ipv4(v4), .ipv6(mapped)))
        XCTAssertFalse(AudioReceiver.sameHost(.ipv4(v4), .ipv4(IPv4Address("192.0.2.8")!)))
        XCTAssertFalse(AudioReceiver.sameHost(.name("a", nil), .name("a", nil)))
    }
}
