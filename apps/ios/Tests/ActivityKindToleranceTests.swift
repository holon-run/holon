import Foundation
import HolonClient
import XCTest
@testable import Holon

final class ActivityKindToleranceTests: XCTestCase {
    private func activity(
        kind: String,
        id: String,
        sequence: Int64,
        revision: Int64 = 1,
        fields: [String: JSONValue] = [:]
    ) -> JSONValue {
        .object([
            "id": .string(id),
            "kind": .string(kind),
            "key": .object(["event_seq": .integer(sequence), "activity_id": .string(id)]),
            "revision": .integer(revision),
            "summary": .string("UNTRUSTED SUMMARY")
        ].merging(fields) { _, new in new })
    }

    private func request(
        status: JSONValue = .string("succeeded"),
        duration: JSONValue = .integer(12),
        failure: JSONValue = .null,
        revision: Int64 = 2
    ) -> JSONValue {
        activity(kind: "model_request", id: "model_request:turn:1:1", sequence: 5, revision: revision, fields: [
            "provider": .string("fixture"),
            "model_ref": .string("fixture@default/primary-model"),
            "status": status,
            "duration_ms": duration,
            "failure_kind": failure
        ])
    }

    func testRequestUpdatesInPlaceAndReplayDoesNotRestoreInFlight() throws {
        let start = request(status: .string("in_flight"), duration: .null, revision: 1)
        let end = request()
        let startActivity = try ReadingActivity(start)
        let endActivity = try ReadingActivity(end)
        XCTAssertEqual(startActivity.id, endActivity.id)
        XCTAssertEqual(startActivity.sequence, endActivity.sequence)
        XCTAssertNil(endActivity.detailID)
        XCTAssertEqual(ModelActivityPresentation(startActivity, turnIsTerminal: false),
                       .request(route: "fixture@default/primary-model", status: .inFlight, durationMS: nil, reasonKey: nil))

        let current = JSONValue.object([
            "detail_revision": .integer(1),
            "next_before_cursor": .string("cursor-old"),
            "activities": .array([end])
        ])
        let older = JSONValue.object([
            "detail_revision": .integer(1),
            "next_before_cursor": .string("cursor-older"),
            "activities": .array([start, end])
        ])
        let merged = try ActivityPresentation.merging(older, into: current, requestedCursor: "cursor-old")
        XCTAssertEqual(ActivityPresentation.items(merged), [endActivity])
        XCTAssertEqual(ModelActivityPresentation(endActivity, turnIsTerminal: false),
                       .request(route: "fixture@default/primary-model", status: .succeeded, durationMS: 12, reasonKey: nil))
    }

    func testFailedRequestThenSwitchThenSuccessRemainSeparateRows() {
        let switchEvent = activity(kind: "model_switch", id: "model_switch:turn:1", sequence: 6, fields: [
            "from_provider": .string("fixture"),
            "from_model_ref": .string("fixture@default/primary-model"),
            "to_provider": .string("backup"),
            "to_model_ref": .string("secondary"),
            "reason_category": .string("timeout")
        ])
        let success = activity(kind: "model_request", id: "model_request:turn:2:1", sequence: 7, fields: [
            "provider": .string("backup"), "model_ref": .string("secondary"),
            "status": .string("succeeded"), "duration_ms": .integer(1200)
        ])
        let page: JSONValue = .object([
            "activities": .array([request(status: .string("failed"), failure: .string("timeout")), switchEvent, success])
        ])
        let rows = ActivityPresentation.items(page)
        XCTAssertEqual(Set(rows.map(\.id)).count, 3)
        XCTAssertEqual(rows.compactMap { ModelActivityPresentation($0, turnIsTerminal: true) }, [
            .request(route: "fixture@default/primary-model", status: .failed, durationMS: 12, reasonKey: "reading.modelReason.timeout"),
            .routeSwitch(from: "fixture@default/primary-model", to: "backup / secondary", reasonKey: "reading.modelReason.timeout"),
            .request(route: "backup / secondary", status: .succeeded, durationMS: 1200, reasonKey: nil)
        ])
    }

    func testTerminalMissingFinishAndFutureStatusAreNeutral() throws {
        for status in ["in_flight", "unfinished"] {
            let pending = try ReadingActivity(request(status: .string(status)))
            XCTAssertEqual(ModelActivityPresentation(pending, turnIsTerminal: true),
                           .request(route: "fixture@default/primary-model", status: .unfinished, durationMS: nil, reasonKey: nil))
        }
        let unknown = try ReadingActivity(request(status: .string("future_status"), failure: .string("PRIVATE ERROR")))
        XCTAssertEqual(ModelActivityPresentation(unknown, turnIsTerminal: true),
                       .request(route: "fixture@default/primary-model", status: .unknown, durationMS: nil, reasonKey: nil))
        let missing = try ReadingActivity(activity(kind: "model_request", id: "missing", sequence: 0))
        XCTAssertEqual(ModelActivityPresentation(missing, turnIsTerminal: false),
                       .request(route: nil, status: .unknown, durationMS: nil, reasonKey: nil))
        let aborted = try ReadingActivity(request(status: .string("aborted"), duration: .integer(-1), failure: .string("timeout")))
        XCTAssertEqual(ModelActivityPresentation(aborted, turnIsTerminal: false),
                       .request(route: "fixture@default/primary-model", status: .aborted, durationMS: nil, reasonKey: nil))
        let unknownFailure = try ReadingActivity(request(status: .string("failed"), failure: .string("PRIVATE ERROR")))
        XCTAssertEqual(ModelActivityPresentation(unknownFailure, turnIsTerminal: true),
                       .request(route: "fixture@default/primary-model", status: .failed, durationMS: 12, reasonKey: nil))
        let unknownActivity = try ReadingActivity(activity(kind: "future_activity", id: "future", sequence: 10))
        XCTAssertNil(ModelActivityPresentation(unknownActivity, turnIsTerminal: false))
    }
}
