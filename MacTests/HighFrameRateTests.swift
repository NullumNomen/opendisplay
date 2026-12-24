import XCTest

final class HighFrameRateTests: XCTestCase {
    private func rate(_ on: Bool, display: Int?, hevc: Int?) -> Int {
        VideoStreamConfiguration.framesPerSecond(
            highRequested: on, displayMaxFrameRate: display,
            receiverCapabilities: hevc.map { [VideoCapability(codec: "hevc", maxFrameRate: $0)] })
    }

    func testOnlyWhenAskedForAndTheReceiverCan() {
        XCTAssertEqual(rate(true, display: 120, hevc: 120), 120)
        XCTAssertEqual(rate(false, display: 120, hevc: 120), 60)
        XCTAssertEqual(rate(true, display: 60, hevc: 120), 60)
        XCTAssertEqual(rate(true, display: 120, hevc: 60), 60, "an app from before 120 fps")
        XCTAssertEqual(rate(true, display: nil, hevc: nil), 60)
    }

    func testStreamRunsAtTheRequestedRate() throws {
        let panel = PixelSize(width: 2732, height: 2048)
        let caps = [VideoCapability(codec: "hevc", maxFrameRate: 120)]
        for (asked, expected) in [(120, 120), (60, 60)] {
            let made = try VideoStreamConfiguration.makeForCanvas(
                panel, panel: panel, quality: .best, codec: "hevc", receiverCapabilities: caps,
                displayMaxFrameRate: 120, requestedFramesPerSecond: asked)
            XCTAssertEqual(made.framesPerSecond, expected)
            XCTAssertEqual(made.encodedSize, panel)
        }
    }
}
