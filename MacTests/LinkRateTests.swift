import XCTest

final class LinkRateTests: XCTestCase {
    /// Feeds a link of `capacity` Mbps for `seconds` and returns the delay of
    /// the backlog at every look. `demand` is what the stream would use.
    private func run(_ rate: inout LinkRate, capacity: Double, demand: Double = 50, seconds: Double) -> [Double] {
        let step = 0.25
        var backlog = 0.0
        return stride(from: 0, to: seconds, by: step).map { _ in
            if rate.backlogDelay <= 0.25 { backlog += min(Double(rate.bitrate), demand * 1e6) * step }
            let sent = min(backlog, capacity * 1e6 * step)
            backlog -= sent
            _ = rate.observe(.init(duration: step, sentBits: sent, backlogBits: backlog, smoothedRTT: 0.04, minimumRTT: 0.04))
            return backlog / (capacity * 1e6)
        }
    }

    func testFastLinkReachesTheCeiling() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 100, seconds: 12)
        XCTAssertEqual(rate.bitrate, 18_000_000)
    }

    func testSlowLinkIsUsedWithoutLag() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 3, seconds: 5)
        XCTAssertLessThan(run(&rate, capacity: 3, seconds: 60).max()!, 0.2)
        XCTAssertGreaterThan(rate.bitrate, 1_800_000)
        XCTAssertLessThan(rate.bitrate, 3_600_000)
    }

    func testSuddenlySlowerLinkIsFollowedWithinTwoSeconds() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 30, seconds: 20)
        let delays = run(&rate, capacity: 3, seconds: 20)
        XCTAssertLessThan(delays.dropFirst(8).max()!, 0.25)
    }

    func testNeverBelowTheFloor() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 0.3, seconds: 30)
        XCTAssertEqual(rate.bitrate, LinkRate.floor)
    }

    func testGrowingRoundTripUnderLoadLowersTheRate() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 100, seconds: 1)
        let before = rate.bitrate
        XCTAssertTrue(rate.observe(.init(duration: 0.25, sentBits: 1.2e6, backlogBits: 0, smoothedRTT: 0.4, minimumRTT: 0.04)))
        XCTAssertLessThan(rate.bitrate, before)
    }

    func testStillScreenLeavesTheRateAlone() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = run(&rate, capacity: 3, demand: 0.4, seconds: 60)
        XCTAssertEqual(rate.bitrate, LinkRate.start)
    }

    func testCeilingBelowTheStart() {
        XCTAssertEqual(LinkRate(ceiling: 4_000_000).bitrate, 4_000_000)
    }
}
