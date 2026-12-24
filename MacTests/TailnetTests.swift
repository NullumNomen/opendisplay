import XCTest

final class TailnetTests: XCTestCase {
    private func peers(_ json: String) -> [Tailnet.Peer] {
        Tailnet.mobilePeers(statusJSON: Data(json.utf8))
    }

    func testOnlyPhonesAndTabletsAreProbedAtTheirIPv4Address() {
        XCTAssertEqual(peers("""
        {"BackendState":"Running","Peer":{
          "a":{"HostName":"localhost","DNSName":"my-ipad.example.ts.net.","OS":"iOS","TailscaleIPs":["fd7a::1","100.64.0.1"],"Online":false},
          "b":{"HostName":"pixel","OS":"android","TailscaleIPs":["100.64.0.2"],"Online":true},
          "c":{"HostName":"server","OS":"linux","TailscaleIPs":["100.64.0.3"],"Online":true},
          "d":{"HostName":"no-address","OS":"iOS","TailscaleIPs":null}}}
        """), [.init(name: "my-ipad", ip: "100.64.0.1"), .init(name: "pixel", ip: "100.64.0.2")])
    }

    func testNothingIsProbedWhenTailscaleIsNotRunning() {
        XCTAssertEqual(peers(#"{"BackendState":"Stopped","Peer":{"a":{"OS":"iOS","TailscaleIPs":["100.64.0.1"]}}}"#), [])
        XCTAssertEqual(peers(#"{"BackendState":"Running","Peer":null}"#), [])
        XCTAssertEqual(peers("not json"), [])
    }

    private func framed(_ json: String) -> Data {
        Data([0, 0, 0, UInt8(json.utf8.count)]) + Data(json.utf8)
    }

    func testHelloIsReadOnceComplete() throws {
        let data = framed(#"{"type":"hello","id":"x"}"#)
        XCTAssertNil(try Tailnet.firstMessage(in: data.prefix(3)))
        XCTAssertNil(try Tailnet.firstMessage(in: data.dropLast()))
        let message = try XCTUnwrap(try Tailnet.firstMessage(in: data + Data([0, 0])))
        XCTAssertEqual(Tailnet.installID(inHello: message), "x")
    }

    func testAnotherServiceOnThePortIsNotAReceiver() {
        XCTAssertThrowsError(try Tailnet.firstMessage(in: Data("HTTP/1.1 400".utf8)))
        XCTAssertThrowsError(try Tailnet.firstMessage(in: Data([0, 0, 0, 0])))
        XCTAssertNil(Tailnet.installID(inHello: Data(#"{"type":"ping","id":"x"}"#.utf8)))
    }

    func testAppearingAndLeavingTakeTwoLooks() {
        var sightings = TailnetSightings()
        sightings.looked(found: ["x"])
        XCTAssertFalse(sightings.confirmed("x"))
        sightings.looked(found: ["x"])
        XCTAssertTrue(sightings.confirmed("x"))
        sightings.looked(found: [])
        XCTAssertEqual(sightings.present, ["x"], "one lost probe is not a quit app")
        sightings.looked(found: [])
        XCTAssertEqual(sightings.present, [])
        sightings.looked(found: ["x"])
        XCTAssertFalse(sightings.confirmed("x"))
    }

    /// Disconnected on the Mac: stays so until the app was closed.
    func testLostProbeDoesNotReleaseAUserDisconnect() {
        var sightings = TailnetSightings(), policy = OpenToConnectPolicy()
        sightings.looked(found: ["x"])
        policy.receiversVisible(sightings.present)
        policy.holdUntilReopened("x")
        for found: Set<String> in [[], ["x"]] {
            sightings.looked(found: found)
            policy.receiversVisible(sightings.present)
        }
        XCTAssertFalse(policy.shouldConnect("x", known: ["x"]))
    }
}
