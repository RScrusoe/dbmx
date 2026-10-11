@testable import DBMSUI
import AppKit
import DBMSFFI
import XCTest

/// The grid's rendered-text memo: bounded LRU over recently seen pages,
/// shared by cell display, width sampling, and find. Entries are keyed per
/// page so tab switches back hit instead of rebuilding — and never written
/// to SQLite by construction (no persistence calls exist on the type).
final class GridRenderedTextMemoTests: XCTestCase {
    private func pageID(rowCount: Int, loadedAt: Date? = Date(timeIntervalSince1970: 1_000)) -> GridRenderedPageID {
        let source = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: Array(repeating: ["1"], count: rowCount),
            offset: 0,
            hasMore: false,
            loadedAt: loadedAt ?? .now
        )
        return GridRenderedPageID(snapshot: TableGridSnapshot(snapshot: source))
    }

    /// A row-filtered lens over one live page: the exact shape the in-page
    /// find produces, carrying which source rows survived.
    private func filteredPageID(
        sourceRowIndices: [Int],
        loadedAt: Date = Date(timeIntervalSince1970: 1_000)
    ) -> GridRenderedPageID {
        let source = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            cells: (0..<10).map { row in [.text("row \(row)", truncated: false)] },
            offset: 0,
            hasMore: false,
            loadedAt: loadedAt
        )
        return GridRenderedPageID(
            snapshot: TableGridSnapshot(
                columns: source.columns,
                cells: sourceRowIndices.map { source.cells[$0] },
                sourceTable: source.table,
                loadedAt: source.loadedAt,
                sourceRowIndices: sourceRowIndices
            )
        )
    }

    /// Two searches that match the same number of rows render different text.
    /// Without the matched indices in the key, the second search would read
    /// back the first search's matrix and the grid would show the wrong rows.
    func testTwoSearchesMatchingTheSameRowCountDoNotShareAnEntry() {
        let memo = GridRenderedTextMemo()
        let first = filteredPageID(sourceRowIndices: [1, 4])
        let second = filteredPageID(sourceRowIndices: [2, 7])
        XCTAssertEqual(first.rowCount, second.rowCount, "the regression needs equal row counts")
        XCTAssertNotEqual(first, second)

        memo.store([["Ada"], ["Grace"]], pageID: first, generation: 0, plansSignature: "sig")
        XCTAssertEqual(memo.cached(pageID: first, generation: 0, plansSignature: "sig"), [["Ada"], ["Grace"]])
        XCTAssertNil(
            memo.cached(pageID: second, generation: 0, plansSignature: "sig"),
            "a different row subset must never read another search's text"
        )
    }

    func testFilteredLensNeverCollidesWithTheFullPageItCameFrom() {
        let memo = GridRenderedTextMemo()
        let full = pageID(rowCount: 2)
        let filtered = filteredPageID(sourceRowIndices: [1, 4])
        memo.store([["Ada"], ["Grace"]], pageID: filtered, generation: 0, plansSignature: "sig")
        XCTAssertNil(memo.cached(pageID: full, generation: 0, plansSignature: "sig"))
        // The full page keeps its own matrix.
        memo.store([["Ada"], ["Grace"], ["Kay"]], pageID: pageID(rowCount: 2), generation: 0, plansSignature: "sig")
        XCTAssertEqual(
            memo.cached(pageID: filtered, generation: 0, plansSignature: "sig"),
            [["Ada"], ["Grace"]]
        )
    }

    func testStoreAndHitReturnsSameMatrix() {
        let memo = GridRenderedTextMemo()
        let id = pageID(rowCount: 2)
        memo.store([["a"], ["b"]], pageID: id, generation: 0, plansSignature: "sig")
        XCTAssertEqual(memo.cached(pageID: id, generation: 0, plansSignature: "sig"), [["a"], ["b"]])
        XCTAssertTrue(memo.hasEntry)
        XCTAssertEqual(memo.entryRowCount, 2)
    }

    func testGenerationPlansOrPageMismatchReadsAsMiss() {
        let memo = GridRenderedTextMemo()
        let id = pageID(rowCount: 2)
        memo.store([["a"], ["b"]], pageID: id, generation: 0, plansSignature: "sig")
        XCTAssertNil(memo.cached(pageID: id, generation: 1, plansSignature: "sig"))
        XCTAssertNil(memo.cached(pageID: id, generation: 0, plansSignature: "other"))
        XCTAssertNil(memo.cached(pageID: pageID(rowCount: 3), generation: 0, plansSignature: "sig"))
        XCTAssertNil(
            memo.cached(
                pageID: pageID(rowCount: 2, loadedAt: Date(timeIntervalSince1970: 2_000)),
                generation: 0,
                plansSignature: "sig"
            )
        )
    }

    func testEntriesCoexistUpToCapacityThenEvictLRU() {
        let memo = GridRenderedTextMemo()
        var ids: [GridRenderedPageID] = []
        for seconds in 1...(GridRenderedTextMemo.maximumPages + 1) {
            ids.append(pageID(rowCount: 2, loadedAt: Date(timeIntervalSince1970: TimeInterval(1_000 * seconds))))
        }
        for (index, id) in ids.enumerated() {
            memo.store([["v\(index)"]], pageID: id, generation: 0, plansSignature: "sig")
        }
        // The least recently used page falls out; every newer page stays, so
        // switching back across all live tabs hits.
        XCTAssertNil(memo.cached(pageID: ids[0], generation: 0, plansSignature: "sig"))
        for (index, id) in ids.enumerated().dropFirst() {
            XCTAssertEqual(memo.cached(pageID: id, generation: 0, plansSignature: "sig"), [["v\(index)"]])
        }
    }

    func testOverBoundPageIsRefusedWithoutDisturbingHeldPages() {
        let memo = GridRenderedTextMemo()
        let small = pageID(rowCount: 2)
        memo.store([["a"], ["b"]], pageID: small, generation: 0, plansSignature: "sig")
        let big = pageID(rowCount: GridRenderedTextMemo.maxRows + 1)
        memo.store(
            Array(repeating: ["z"], count: GridRenderedTextMemo.maxRows + 1),
            pageID: big,
            generation: 0,
            plansSignature: "sig"
        )
        XCTAssertTrue(memo.hasEntry)
        XCTAssertEqual(memo.cached(pageID: small, generation: 0, plansSignature: "sig"), [["a"], ["b"]])
        XCTAssertNil(memo.cached(pageID: big, generation: 0, plansSignature: "sig"))
    }

    func testClearDropsEntry() {
        let memo = GridRenderedTextMemo()
        let id = pageID(rowCount: 1)
        memo.store([["a"]], pageID: id, generation: 0, plansSignature: "sig")
        memo.clear()
        XCTAssertFalse(memo.hasEntry)
        XCTAssertNil(memo.cached(pageID: id, generation: 0, plansSignature: "sig"))
    }

    func testTextsBuildsOncePerPageIncludingRelativeLabels() {
        let memo = GridRenderedTextMemo()
        let id = pageID(rowCount: 1)
        var builds = 0
        let formatter = TimestampFormatter()
        let first = memo.texts(pageID: id, generation: 0, plansSignature: "rel") {
            builds += 1
            // Relative labels depend on `now` and are never memoized inside
            // the formatter; the page memo freezes one rendering per page so
            // cell display, width sampling, and find always agree.
            return [[formatter.render(
                rawValue: "2024-03-01 12:00:00",
                columnKind: .dateTime,
                interpretation: .utc,
                mode: .relative,
                now: Date(timeIntervalSince1970: 1_709_251_200)
            )]]
        }
        let second = memo.texts(pageID: id, generation: 0, plansSignature: "rel") {
            builds += 1
            return [["recomputed"]]
        }
        XCTAssertEqual(builds, 1)
        XCTAssertEqual(first, second)
        XCTAssertFalse(first[0][0].isEmpty)
        XCTAssertNotEqual(first[0][0], "2024-03-01 12:00:00")
    }

    func testFindOverMemoMatrixAgreesWithDisplayedText() {
        let source = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [
                ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false),
                ExplorerColumn(name: "created_at", type: "DATETIME", isNullable: false),
            ],
            cells: [
                [.text("Ada", truncated: false), .dateTime("2024-03-01 12:34:56")],
                [.text("Grace", truncated: false), .dateTime("2024-03-02 08:00:00")],
            ],
            offset: 0,
            hasMore: false,
            loadedAt: Date(timeIntervalSince1970: 1_000)
        )
        let grid = TableGridSnapshot(snapshot: source)
        let formatter = TimestampFormatter()
        let memo = GridRenderedTextMemo()
        let id = GridRenderedPageID(snapshot: grid)
        let matrix = memo.texts(pageID: id, generation: 0, plansSignature: "ts") {
            grid.cells.map { row in
                row.enumerated().map { _, cell in
                    formatter.render(cell: cell, columnKind: .dateTime, interpretation: .utc, mode: .utc)
                }
            }
        }
        // UTC rendering keeps the calendar date visible, so a date query
        // matches the timestamp column exactly as displayed.
        XCTAssertEqual(
            GridFind.matches(displayTexts: matrix, query: "2024-03-01"),
            [GridFindMatch(row: 0, column: 1)]
        )
        XCTAssertEqual(
            GridFind.matches(displayTexts: matrix, query: "ada"),
            [GridFindMatch(row: 0, column: 0)]
        )
    }
}

@MainActor
final class GridMemoCoordinatorTests: XCTestCase {
    private func liveGrid(rows: [[String]], loadedAt: TimeInterval) -> TableGridSnapshot {
        let source = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: rows,
            offset: 0,
            hasMore: false,
            loadedAt: Date(timeIntervalSince1970: loadedAt)
        )
        return TableGridSnapshot(snapshot: source)
    }

    private func installedTable(for coordinator: TableGridView.Coordinator) -> NSTableView {
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        return tableView
    }

    func testCellRenderPopulatesSharedMemo() throws {
        let memo = GridRenderedTextMemo()
        let snapshot = liveGrid(rows: [["Ada"], ["Grace"]], loadedAt: 1_000)
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            displayTextOverride: { _, cell in cell.displayText.uppercased() },
            renderedTextMemo: memo,
            renderSignature: "upper"
        )
        let tableView = installedTable(for: coordinator)

        let cell = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 1) as? TableGridCellView
        )
        XCTAssertEqual(cell.gridTextField.stringValue, "GRACE")
        let cached = try XCTUnwrap(memo.cached(
            pageID: GridRenderedPageID(snapshot: snapshot),
            generation: 0,
            plansSignature: "upper"
        ))
        XCTAssertEqual(cached, [["ADA"], ["GRACE"]])
    }

    func testPageChangeKeepsBothPagesCachedForSwitchingBack() throws {
        let memo = GridRenderedTextMemo()
        let first = liveGrid(rows: [["Ada"]], loadedAt: 1_000)
        let coordinator = TableGridView.Coordinator(
            snapshot: first,
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        _ = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 0) as? TableGridCellView
        )
        XCTAssertTrue(memo.hasEntry)

        let second = liveGrid(rows: [["Ada"]], loadedAt: 2_000)
        coordinator.update(
            snapshot: second,
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        _ = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 0) as? TableGridCellView
        )
        // Both pages stay cached under their own identities so switching
        // tabs back never rebuilds the matrix on the main thread.
        XCTAssertEqual(
            memo.cached(pageID: GridRenderedPageID(snapshot: first), generation: 0, plansSignature: "sig"),
            [["Ada"]]
        )
        XCTAssertEqual(
            memo.cached(pageID: GridRenderedPageID(snapshot: second), generation: 0, plansSignature: "sig"),
            [["Ada"]]
        )
    }

    func testDataOnlyUpdateKeepsColumnIdentities() {
        let coordinator = TableGridView.Coordinator(snapshot: liveGrid(rows: [["a"]], loadedAt: 1_000))
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        let before = tableView.tableColumns.map(ObjectIdentifier.init)

        // Same columns, new page: widths may grow, but no teardown/rebuild.
        coordinator.update(snapshot: liveGrid(rows: [["a"], ["b"]], loadedAt: 2_000), tableView: tableView)

        XCTAssertEqual(tableView.tableColumns.map(ObjectIdentifier.init), before)
        XCTAssertEqual(tableView.numberOfRows, 2)
    }

    func testStoredWidthsAreReusedAcrossCoordinators() {
        let store = GridColumnWidthStore()
        let snapshot = TableGridSnapshot.sample
        let first = TableGridView.Coordinator(snapshot: snapshot, widthStore: store)
        let firstView = NSTableView()
        firstView.dataSource = first
        first.installColumns(on: firstView)
        // A manual resize persists per session through the store.
        firstView.tableColumns[0].width = 321
        first.tableViewColumnDidResize(Notification(
            name: NSTableView.columnDidResizeNotification,
            object: firstView,
            userInfo: ["NSTableColumn": firstView.tableColumns[0]]
        ))

        let second = TableGridView.Coordinator(snapshot: snapshot, widthStore: store)
        let secondView = NSTableView()
        secondView.dataSource = second
        second.installColumns(on: secondView)

        XCTAssertEqual(secondView.tableColumns[0].width, 321)
    }

    func testSamePageRedeliverySkipsColumnAndWidthWork() {
        let first = liveGrid(rows: [["a"]], loadedAt: 1_000)
        let coordinator = TableGridView.Coordinator(snapshot: first)
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        let beforeColumns = tableView.tableColumns.map(ObjectIdentifier.init)
        let beforeWidths = tableView.tableColumns.map(\.width)

        // SwiftUI re-delivers the identical page on unrelated state changes;
        // the grid must not rebuild columns or re-measure widths for it.
        coordinator.update(snapshot: liveGrid(rows: [["a"]], loadedAt: 1_000), tableView: tableView)

        XCTAssertEqual(tableView.tableColumns.map(ObjectIdentifier.init), beforeColumns)
        XCTAssertEqual(tableView.tableColumns.map(\.width), beforeWidths)
    }
}
