import XCTest

final class PencilPressTests: XCTestCase {
    private func at(_ x: CGFloat, _ y: CGFloat = 0, pressure: Double = 0.3) -> PencilPress.Sample {
        .init(location: CGPoint(x: x, y: y), x: x / 1000, y: y / 1000, pressure: pressure)
    }

    func testATapClicksWhereItLanded() {
        var press = PencilPress(at(100))
        XCTAssertEqual(press.moved([at(102), at(103)]), [])
        XCTAssertEqual(press.ended(at(104)), [.click(at(100))])
    }

    func testHoldingStillRightClicksOnceAndNeverClicks() {
        var press = PencilPress(at(100))
        XCTAssertEqual(press.moved([at(101)]), [])
        XCTAssertEqual(press.held(), [.secondaryClick(at(100))])
        XCTAssertEqual(press.held(), [])
        XCTAssertEqual(press.moved([at(150), at(160)]), [.point(at(160))])
        XCTAssertEqual(press.ended(at(160)), [.point(at(160))])
    }

    func testAStrokeStartsWhereItLandedAndLosesNothing() {
        var press = PencilPress(at(100, pressure: 0.1))
        XCTAssertEqual(press.moved([at(103, pressure: 0.2)]), [])
        XCTAssertEqual(press.moved([at(108, pressure: 0.4)]),
                       [.down(at(100, pressure: 0.1)), .drag(at(103, pressure: 0.2)),
                        .drag(at(108, pressure: 0.4))])
        XCTAssertEqual(press.held(), [])   // resting in the middle of a stroke
        XCTAssertEqual(press.moved([at(101)]), [.drag(at(101))])
        XCTAssertEqual(press.ended(at(101)), [.drag(at(101)), .up(at(101))])
    }

    func testAFlickThatOnlyShowsWhenLiftedIsAStroke() {
        var press = PencilPress(at(100))
        XCTAssertEqual(press.ended(at(130)), [.down(at(100)), .drag(at(130)), .up(at(130))])
    }

    func testCancelReleasesAStrokeButNeverClicks() {
        var press = PencilPress(at(100))
        XCTAssertEqual(press.cancelled(at(100)), [])
        XCTAssertEqual(press.held(), [])
        var stroke = PencilPress(at(100))
        _ = stroke.moved([at(120)])
        XCTAssertEqual(stroke.cancelled(at(120)), [.up(at(120))])
    }
}
