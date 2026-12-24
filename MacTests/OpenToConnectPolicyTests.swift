import XCTest

final class OpenToConnectPolicyTests: XCTestCase {
    private let ipad = "ipad-id"
    private let now = Date(timeIntervalSince1970: 1_000)

    private func policy(visible: Set<String>) -> OpenToConnectPolicy {
        var policy = OpenToConnectPolicy()
        policy.receiversVisible(visible)
        return policy
    }

    func testKnownReceiverConnectsWhenItAppears() {
        XCTAssertTrue(policy(visible: [ipad]).shouldConnect(ipad, known: [ipad], now: now))
    }

    func testUnknownReceiverNeverConnects() {
        XCTAssertFalse(policy(visible: ["stranger"]).shouldConnect("stranger", known: [ipad], now: now))
    }

    func testReceiverThatIsNotAdvertisedDoesNotConnect() {
        XCTAssertFalse(policy(visible: []).shouldConnect(ipad, known: [ipad], now: now))
    }

    func testLeftoverRecordOfAQuitAppDoesNotConnect() {
        var policy = policy(visible: [ipad])
        policy.receiverLeft(ipad, now: now)
        XCTAssertFalse(policy.shouldConnect(ipad, known: [ipad], now: now.addingTimeInterval(1)))
    }

    func testReopeningRightAfterQuittingConnects() {
        var policy = policy(visible: [ipad])
        policy.receiverLeft(ipad, now: now)
        policy.receiversVisible([])
        policy.receiversVisible([ipad])
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad], now: now.addingTimeInterval(1)))
    }

    /// A reopen so quick that the record never went away, or a lost link whose
    /// record stayed cached.
    func testRecordThatStaysConnectsAfterSettling() {
        var policy = policy(visible: [ipad])
        policy.receiverLeft(ipad, now: now)
        let settled = now.addingTimeInterval(OpenToConnectPolicy.settleSeconds)
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad], now: settled))
    }

    /// The record can go away before the goodbye is handled; a hold set then
    /// would block the next open.
    func testLeavingAfterTheRecordIsGoneHoldsNothing() {
        var policy = policy(visible: [])
        policy.receiverLeft(ipad, now: now)
        policy.holdUntilReopened(ipad)
        policy.receiversVisible([ipad])
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad], now: now))
    }

    func testDisconnectOnTheMacHoldsUntilTheAppIsReopened() {
        var policy = policy(visible: [ipad])
        policy.holdUntilReopened(ipad)
        policy.receiverLeft(ipad, now: now)   // the session ending must not shorten it
        XCTAssertFalse(policy.shouldConnect(ipad, known: [ipad], now: now.addingTimeInterval(3_600)))
        policy.receiversVisible([])
        policy.receiversVisible([ipad])
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad], now: now))
    }

    func testConnectingByHandClearsTheHold() {
        var policy = policy(visible: [ipad])
        policy.holdUntilReopened(ipad)
        policy.userConnected(ipad)
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad], now: now))
    }

    func testOneReceiverLeavingDoesNotHoldAnother() {
        var policy = policy(visible: [ipad, "other"])
        policy.holdUntilReopened("other")
        XCTAssertTrue(policy.shouldConnect(ipad, known: [ipad, "other"], now: now))
    }
}
