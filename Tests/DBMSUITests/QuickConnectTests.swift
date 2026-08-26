@testable import DBMSUI
import XCTest

final class QuickConnectTests: XCTestCase {
    private func destination(_ index: Int, table: String = "events") -> RecentQuickConnect {
        RecentQuickConnect(
            profileID: "profile-\(index)",
            databaseName: "tenant_\(index)",
            tableName: table
        )
    }

    func testSnapshotDeduplicatesPairsKeepsNewestTableAndCapsAtTen() {
        let duplicate = destination(1, table: "orders")
        let entries = [
            duplicate,
            destination(1, table: "events"),
            destination(2),
            destination(3),
            destination(4),
            destination(5),
            destination(6),
            destination(7),
            destination(8),
            destination(9),
            destination(10),
            destination(11)
        ]

        let snapshot = RecentQuickConnectSnapshot(entries: entries)

        XCTAssertEqual(snapshot.entries.count, 10)
        XCTAssertEqual(snapshot.entries.first, duplicate)
        XCTAssertEqual(snapshot.entries.filter { $0.id == duplicate.id }.count, 1)
        XCTAssertFalse(snapshot.entries.contains(destination(11)))
    }

    func testPromotionMovesPairToFrontAndReplacesOnlyItsTable() {
        var snapshot = RecentQuickConnectSnapshot(entries: [destination(1), destination(2)])
        snapshot.promote(destination(2, table: "users"))

        XCTAssertEqual(snapshot.entries.map(\.id), [destination(2).id, destination(1).id])
        XCTAssertEqual(snapshot.entries.first?.tableName, "users")
    }

    func testSnapshotDropsInvalidEntriesAndRoundTripsBoundedJSON() throws {
        let snapshot = RecentQuickConnectSnapshot(entries: [
            RecentQuickConnect(profileID: "", databaseName: "tenant", tableName: "events"),
            RecentQuickConnect(profileID: "profile", databaseName: "", tableName: "events"),
            destination(1)
        ])

        let json = try XCTUnwrap(snapshot.encodedJSON())
        let decoded = try XCTUnwrap(RecentQuickConnectSnapshot.decode(json))

        XCTAssertEqual(decoded, RecentQuickConnectSnapshot(entries: [destination(1)]))
        XCTAssertNil(RecentQuickConnectSnapshot.decode("not-json"))
    }
}
