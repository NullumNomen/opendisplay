import XCTest

final class DirectInputTests: XCTestCase {
    private var log: [String] = []
    private let live = NSObject()
    private let old = NSObject()

    private func make() -> DirectInput {
        DirectInput(sink: .init(
            key: { self.log.append("key \($0.code)") },
            pointer: { self.log.append("pointer \($0.phase)") },
            relativePointer: { _ in self.log.append("relative") },
            scroll: { _ in self.log.append("scroll") },
            preciseScroll: { _ in self.log.append("precise") },
            releaseAll: { self.log.append("release") }))
    }

    private let move = Data(#"{"type":"pointer","phase":"moved","x":0.5,"y":0.5,"button":1,"clicks":0,"mod":0}"#.utf8)
    private let key = Data(#"{"type":"key","code":4,"down":true,"mod":0}"#.utf8)

    func testTakesInputOfTheLiveConnectionOnly() {
        let input = make()
        XCTAssertTrue(input.take(move, from: live), "before the hello it is dropped, not passed on")
        input.open(for: live, version: WireProtocol.hardwareInputWireVersion)
        XCTAssertTrue(input.take(move, from: live))
        XCTAssertTrue(input.take(key, from: live))
        XCTAssertTrue(input.take(key, from: old))
        XCTAssertEqual(log, ["pointer moved", "key 4"])
    }

    func testCloseReleasesAndStopsInput() {
        let input = make()
        input.open(for: live, version: WireProtocol.hardwareInputWireVersion)
        input.close()
        XCTAssertTrue(input.take(key, from: live))
        XCTAssertEqual(log, ["release"])
    }

    func testAnOlderReceiverMayNotType() {
        let input = make()
        input.open(for: live, version: WireProtocol.hardwareInputWireVersion - 1)
        XCTAssertTrue(input.take(key, from: live))
        XCTAssertEqual(log, [])
    }

    func testResetReleasesAndEverythingElseIsPassedOn() {
        let input = make()
        input.open(for: live, version: WireProtocol.hardwareInputWireVersion)
        XCTAssertTrue(input.take(Data(#"{"type":"inputReset"}"#.utf8), from: live))
        XCTAssertFalse(input.take(Data(#"{"type":"ping","t":1}"#.utf8), from: live))
        XCTAssertFalse(input.take(Data(#"{"type":"touch","phase":"began","x":0,"y":0}"#.utf8), from: live))
        XCTAssertFalse(input.take(Data("junk".utf8), from: live))
        XCTAssertEqual(log, ["release"])
    }
}
