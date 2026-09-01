@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

@MainActor
final class RowDetailModelCacheTests: XCTestCase {
    private let snapshot = ExplorerTableSnapshot(
        table: ExplorerTable(
            database: ExplorerDatabase(profileID: "profile", name: "tenant"),
            name: "events"
        ),
        columns: [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
            ExplorerColumn(name: "payload", type: "JSON", isNullable: true),
            ExplorerColumn(name: "created", type: "DATETIME", isNullable: true)
        ],
        cells: [
            [.signedInteger(1), .json("{\"k\":\"v\"}", truncated: false), .dateTime("2024-01-01 00:00:00")],
            [.signedInteger(2), .text("preview…", truncated: true), .dateTime("2024-02-02 10:00:00")]
        ],
        offset: 0,
        hasMore: false
    )

    func testUnchangedInputsReuseBuiltModelInstance() {
        let cache = RowDetailModelCache()
        let first = cache.model(snapshot: snapshot, rowIndex: 0)
        let second = cache.model(snapshot: snapshot, rowIndex: 0)

        XCTAssertNotNil(first)
        XCTAssertEqual(first, second)
        XCTAssertEqual(cache.buildCount, 1, "unchanged inputs must reuse the built model")

        for _ in 0..<5 {
            XCTAssertEqual(cache.model(snapshot: snapshot, rowIndex: 0), first)
        }
        XCTAssertEqual(cache.buildCount, 1)
    }

    func testChangedRowIndexRebuilds() {
        let cache = RowDetailModelCache()
        let rowZero = cache.model(snapshot: snapshot, rowIndex: 0)
        let rowOne = cache.model(snapshot: snapshot, rowIndex: 1)

        XCTAssertEqual(rowZero?.rowIndex, 0)
        XCTAssertEqual(rowOne?.rowIndex, 1)

        let rowZeroAgain = cache.model(snapshot: snapshot, rowIndex: 0)
        XCTAssertEqual(rowZeroAgain?.fields.first?.renderedText, "1")
    }

    func testResolvedValuesChangeRebuildsTruncatedField() {
        let cache = RowDetailModelCache()
        let pending = cache.model(snapshot: snapshot, rowIndex: 1)
        XCTAssertEqual(cache.buildCount, 1)
        XCTAssertTrue(pending?.fields[1].isTruncatedPreview ?? false)

        let resolved = cache.model(
            snapshot: snapshot,
            rowIndex: 1,
            resolvedValues: [1: "{\"resolved\":true}"]
        )
        XCTAssertEqual(cache.buildCount, 2)
        XCTAssertFalse(resolved?.fields[1].isTruncatedPreview ?? true)
        XCTAssertEqual(resolved?.fields[1].renderedText, "{\"resolved\":true}")
        XCTAssertTrue(resolved?.fields[1].isJSONTreeEligible ?? false)
    }

    func testDisplayGenerationBumpRebuildsWithSameInputs() {
        let cache = RowDetailModelCache()
        var renderCalls = 0
        let renderer: RowDetailModel.TimestampRenderer = { _, _ in
            renderCalls += 1
            return .init(text: "rendered")
        }

        _ = cache.model(snapshot: snapshot, rowIndex: 0, timestampRenderer: renderer)
        XCTAssertEqual(renderCalls, 1)
        XCTAssertEqual(cache.buildCount, 1)

        for _ in 0..<3 {
            _ = cache.model(snapshot: snapshot, rowIndex: 0, timestampRenderer: renderer)
        }
        XCTAssertEqual(renderCalls, 1, "unchanged inputs must not re-run the renderer")
        XCTAssertEqual(cache.buildCount, 1)

        let after = cache.model(snapshot: snapshot, rowIndex: 0, displayGeneration: 1, timestampRenderer: renderer)

        XCTAssertEqual(renderCalls, 2, "generation bump must rebuild through the renderer once more")
        XCTAssertEqual(cache.buildCount, 2)
        XCTAssertEqual(after?.fields.count, 3)
    }

    func testSnapshotRefreshInvalidatesViaLoadedAt() throws {
        let cache = RowDetailModelCache()
        _ = cache.model(snapshot: snapshot, rowIndex: 0)
        let refreshed = ExplorerTableSnapshot(
            table: snapshot.table,
            columns: snapshot.columns,
            cells: [[.signedInteger(99), .null, .dateTime("2024-03-03 00:00:00")]],
            offset: 0,
            hasMore: false,
            loadedAt: snapshot.loadedAt.addingTimeInterval(5)
        )
        let model = try XCTUnwrap(cache.model(snapshot: refreshed, rowIndex: 0))
        XCTAssertEqual(model.fields.first?.renderedText, "99")
    }
}
