import XCTest

final class ControlInboxTests: XCTestCase {
    private func frame(_ json: String) -> Data {
        var length = UInt32(json.utf8.count).bigEndian
        return Data(bytes: &length, count: 4) + Data(json.utf8)
    }

    private func text(_ messages: [Data]?) -> [String]? {
        messages?.map { String(decoding: $0, as: UTF8.self) }
    }

    func testMessagesComeOutWholeHoweverTheyArrive() {
        let all = frame(#"{"type":"kf"}"#) + frame(#"{"type":"ping"}"#) + frame(#"{"a":1}"#)
        let want = [#"{"type":"kf"}"#, #"{"type":"ping"}"#, #"{"a":1}"#]
        var whole = ControlInbox()
        XCTAssertEqual(text(whole.take(all)), want)
        var bytes = ControlInbox()
        XCTAssertEqual(all.flatMap { text(bytes.take(Data([$0])))! }, want)
        var split = ControlInbox()
        XCTAssertEqual(text(split.take(all.prefix(20))), [want[0]])
        XCTAssertEqual(text(split.take(all.dropFirst(20))), Array(want[1...]))
    }

    func testAnImpossibleLengthEndsTheStream() {
        var zero = ControlInbox(), huge = ControlInbox()
        XCTAssertNil(zero.take(Data([0, 0, 0, 0])))
        XCTAssertNil(huge.take(Data([0, 0x10, 0, 0])))
    }

    func testOnlyMovesThatAnotherMoveFollowsAreLeftOut() {
        func pointer(_ phase: String, _ x: Int) -> Data {
            Data(#"{"type":"pointer","phase":"\#(phase)","x":\#(x)}"#.utf8)
        }
        let key = Data(#"{"type":"key","code":4,"down":true,"mod":0}"#.utf8)
        let relative = Data(#"{"type":"pointerRelative","phase":"moved","dx":1}"#.utf8)
        let junk = Data("junk".utf8)
        let all = [pointer("moved", 1), pointer("moved", 2), pointer("began", 2), pointer("moved", 3),
                   key, pointer("moved", 4), pointer("moved", 5), pointer("ended", 5),
                   relative, relative, junk, pointer("moved", 6)]
        XCTAssertEqual(ControlInbox.withoutPassedMoves(all), [1, 2, 3, 4, 6, 7, 8, 9, 10, 11].map { all[$0] })
        XCTAssertEqual(ControlInbox.withoutPassedMoves([]), [])
    }
}
