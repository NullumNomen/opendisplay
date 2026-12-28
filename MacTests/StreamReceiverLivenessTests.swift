import AVFoundation
import Combine
import Network
import XCTest

/// A connection the kernel accepted while the app was suspended still holds
/// the video sent back then. Its picture must stay hidden on return.
final class StreamReceiverLivenessTests: XCTestCase {
    private var receiver: StreamReceiver!
    private var states: [Bool] = []
    private var watch: AnyCancellable?
    private var port: UInt16 = 0

    override func setUp() {
        super.setUp()
        port = UInt16.random(in: 42000...48000)
        receiver = StreamReceiver(displayLayer: AVSampleBufferDisplayLayer(),
                                  deviceKind: "Test", fallbackServiceName: "Test")
        receiver.isAdvertised = false
        watch = receiver.$connected.dropFirst().sink { [weak self] in self?.states.append($0) }
        receiver.start(port: port)
        wait(0.3)
    }

    override func tearDown() {
        watch = nil
        receiver.stop()
        wait(0.1)
        receiver = nil
        super.tearDown()
    }

    func testVideoFromASenderThatIsGoneIsNeverShown() {
        let sender = FakeSender(port: port, answersPings: false)
        sender.sendVideo()
        sender.finish()
        wait(1.5)
        XCTAssertFalse(states.contains(true))
    }

    func testASenderThatAnswersIsShownAtOnce() {
        let sender = FakeSender(port: port, answersPings: true)
        sender.sendVideo()
        wait(0.6)
        XCTAssertEqual(states.last, true)
        sender.finish()
    }

    func testALiveSenderIsShownAfterAStoredOne() {
        let old = FakeSender(port: port, answersPings: false)
        old.sendVideo()
        old.finish()
        let new = FakeSender(port: port, answersPings: true)
        new.sendVideo()
        wait(1)
        XCTAssertEqual(states.filter { $0 }.count, 1)
        XCTAssertEqual(states.last, true)
        new.finish()
    }

    func testASenderThatNeverAnswersButKeepsSendingIsShown() {
        let sender = FakeSender(port: port, answersPings: false)
        for _ in 0..<12 {
            sender.sendVideo()
            wait(0.2)
        }
        XCTAssertEqual(states.last, true)
        sender.finish()
    }

    private func wait(_ seconds: TimeInterval) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
    }
}

/// The sending side, as far as the receiver's liveness check can see it.
private final class FakeSender {
    private let connection: NWConnection
    private let answersPings: Bool
    private var buffer = Data()

    init(port: UInt16, answersPings: Bool) {
        self.answersPings = answersPings
        connection = NWConnection(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!, using: .tcp)
        connection.start(queue: DispatchQueue(label: "test.sender"))
        receive()
    }

    /// A length-prefixed payload that is not JSON, so it takes the video path.
    func sendVideo() { send(Data([0, 0, 0, 1, 0x09, 0x10])) }

    func finish() {
        connection.send(content: nil, contentContext: .finalMessage, isComplete: true,
                        completion: .contentProcessed { _ in })
    }

    private func send(_ payload: Data) {
        var length = UInt32(payload.count).bigEndian
        connection.send(content: Data(bytes: &length, count: 4) + payload,
                        completion: .contentProcessed { _ in })
    }

    private func receive() {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { [weak self] data, _, done, error in
            guard let self else { return }
            if let data { self.buffer.append(data) }
            self.answer()
            if !done, error == nil { self.receive() }
        }
    }

    private func answer() {
        while buffer.count >= 4 {
            let length = buffer.prefix(4).reduce(0) { $0 << 8 | Int($1) }
            guard buffer.count >= 4 + length else { return }
            let payload = Data(buffer.dropFirst(4).prefix(length))
            buffer = Data(buffer.dropFirst(4 + length))
            guard answersPings,
                  let message = try? JSONSerialization.jsonObject(with: payload) as? [String: Any],
                  message["type"] as? String == "ping", let t = message["t"] as? Double,
                  let pong = try? JSONSerialization.data(
                    withJSONObject: ["type": "pong", "t": t, "mt": t]) else { continue }
            send(pong)
        }
    }
}
