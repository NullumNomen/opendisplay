import XCTest

final class PencilPressTests: XCTestCase {
    private func at(_ x: CGFloat, _ y: CGFloat = 0, pressure: Double = 0.3) -> PencilPress.Sample {
        .init(location: CGPoint(x: x, y: y), x: x / 1000, y: y / 1000, pressure: pressure)
    }

    func testATapClicksWhereItLanded() {
        var press = PencilPress(at(100), style: .drag)
        XCTAssertEqual(press.moved([at(102), at(103)]), [])
        XCTAssertEqual(press.ended(at(104)), [.click(at(100))])
    }

    func testHoldingStillRightClicksOnceAndNeverClicks() {
        var press = PencilPress(at(100), style: .drag)
        XCTAssertEqual(press.moved([at(101)]), [])
        XCTAssertEqual(press.held(), [.secondaryClick(at(100))])
        XCTAssertEqual(press.held(), [])
        XCTAssertEqual(press.moved([at(150), at(160)]), [.point(at(160))])
        XCTAssertEqual(press.ended(at(160)), [.point(at(160))])
    }

    func testAStrokeStartsWhereItLandedAndLosesNothing() {
        var press = PencilPress(at(100, pressure: 0.1), style: .drag)
        XCTAssertEqual(press.moved([at(103, pressure: 0.2)]), [])
        XCTAssertEqual(press.moved([at(108, pressure: 0.4)]),
                       [.down(at(100, pressure: 0.1)), .drag(at(103, pressure: 0.2)),
                        .drag(at(108, pressure: 0.4))])
        XCTAssertEqual(press.held(), [])   // resting in the middle of a stroke
        XCTAssertEqual(press.moved([at(101)]), [.drag(at(101))])
        XCTAssertEqual(press.ended(at(101)), [.drag(at(101)), .up(at(101))])
    }

    func testAFlickThatOnlyShowsWhenLiftedIsAStroke() {
        var press = PencilPress(at(100), style: .drag)
        XCTAssertEqual(press.ended(at(130)), [.down(at(100)), .drag(at(130)), .up(at(130))])
    }

    func testCancelReleasesAStrokeButNeverClicks() {
        var press = PencilPress(at(100), style: .drag)
        XCTAssertEqual(press.cancelled(at(100)), [])
        XCTAssertEqual(press.held(), [])
        var stroke = PencilPress(at(100), style: .drag)
        _ = stroke.moved([at(120)])
        XCTAssertEqual(stroke.cancelled(at(120)), [.up(at(120))])
    }

    func testGlidingMovesThePointerAndPressesNothing() {
        var press = PencilPress(at(100), style: .glide)
        XCTAssertEqual(press.moved([at(103)]), [])
        XCTAssertEqual(press.moved([at(108), at(112)]), [.point(at(112))])
        XCTAssertEqual(press.held(), [])   // resting on a button shows its tip
        XCTAssertEqual(press.moved([at(101)]), [.point(at(101))])
        XCTAssertEqual(press.ended(at(101)), [.point(at(101))])
    }

    func testGlideStillClicksAndRightClicks() {
        var tap = PencilPress(at(100), style: .glide)
        XCTAssertEqual(tap.ended(at(101)), [.click(at(100))])
        var hold = PencilPress(at(100), style: .glide)
        XCTAssertEqual(hold.held(), [.secondaryClick(at(100))])
        XCTAssertEqual(hold.cancelled(at(100)), [])
    }

    func testAfterATapMovingOrHoldingDragsAndLiftingClicks() {
        var moved = PencilPress(at(100), style: .grab)
        XCTAssertEqual(moved.moved([at(110)]), [.down(at(100)), .drag(at(110))])
        XCTAssertEqual(moved.ended(at(120)), [.drag(at(120)), .up(at(120))])
        var held = PencilPress(at(100), style: .grab)
        XCTAssertEqual(held.held(), [.down(at(100))])
        XCTAssertEqual(held.moved([at(101)]), [.drag(at(101))])
        XCTAssertEqual(held.cancelled(at(101)), [.up(at(101))])
        var again = PencilPress(at(100), style: .grab)
        XCTAssertEqual(again.ended(at(100)), [.click(at(100))])
    }

    func testOnlyASoonAndNearContactFollowsATap() {
        let tap = PencilPress.Tap(time: 10, location: CGPoint(x: 100, y: 100), count: 1)
        XCTAssertTrue(tap.isFollowed(by: CGPoint(x: 110, y: 100), at: 10.2))
        XCTAssertFalse(tap.isFollowed(by: CGPoint(x: 110, y: 100), at: 10.5))
        XCTAssertFalse(tap.isFollowed(by: CGPoint(x: 130, y: 100), at: 10.2))
    }
}
