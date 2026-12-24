import XCTest

final class LinkRateTests: XCTestCase {
    private func second(_ mbps: Double, wait: TimeInterval = 0, rtt: TimeInterval = 0.04) -> LinkRate.Second {
        .init(sentBits: mbps * 1e6, worstSendWait: wait, smoothedRTT: rtt, minimumRTT: min(rtt, 0.04))
    }

    /// A stream that always wants more, on a link of `capacity` Mbps.
    private func settle(_ rate: inout LinkRate, capacity: Double, seconds: Int) -> [Double] {
        (0..<seconds).map { _ in
            let target = Double(rate.bitrate) / 1e6
            _ = rate.observe(second(min(target, capacity), wait: target > capacity ? 0.3 : 0.01))
            return Double(rate.bitrate) / 1e6
        }
    }

    func testFastLinkReachesTheCeiling() {
        var rate = LinkRate(ceiling: 18_000_000)
        XCTAssertEqual(rate.bitrate, LinkRate.start)
        XCTAssertEqual(settle(&rate, capacity: 100, seconds: 10).last, 18)
    }

    func testSlowLinkSettlesAroundItsCapacity() {
        var rate = LinkRate(ceiling: 18_000_000)
        let late = settle(&rate, capacity: 6, seconds: 60).suffix(30)
        XCTAssertLessThan(late.max()!, 6 * 1.2 + 0.01)
        XCTAssertGreaterThan(late.min()!, 6 * 0.6)
    }

    func testNeverBelowTheFloor() {
        var rate = LinkRate(ceiling: 18_000_000)
        XCTAssertEqual(settle(&rate, capacity: 0.5, seconds: 30).last, 3)
    }

    func testOneSlowSecondIsNotASlowLink() {
        var rate = LinkRate(ceiling: 18_000_000)
        XCTAssertFalse(rate.observe(second(8, wait: 0.4)))
        XCTAssertEqual(rate.bitrate, LinkRate.start)
    }

    func testGrowingRoundTripUnderLoadLowersTheRate() {
        var rate = LinkRate(ceiling: 18_000_000)
        for _ in 0..<2 { _ = rate.observe(second(8)) }
        for _ in 0..<2 { _ = rate.observe(second(8, rtt: 0.3)) }
        XCTAssertLessThan(rate.bitrate, LinkRate.start)
    }

    func testStillScreenLeavesTheRateAlone() {
        var rate = LinkRate(ceiling: 18_000_000)
        _ = rate.observe(second(0.4))
        for _ in 0..<60 { XCTAssertFalse(rate.observe(second(0.4, rtt: 0.3))) }
        XCTAssertEqual(rate.bitrate, LinkRate.start)
    }

    func testCeilingBelowTheStart() {
        XCTAssertEqual(LinkRate(ceiling: 6_000_000).bitrate, 6_000_000)
    }
}
