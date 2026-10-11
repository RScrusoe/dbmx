@testable import DBMSUI
import AppKit
import DBMSFFI
import XCTest

/// Regression pins for the a47b836 grid perf changes in FixtureTableView.swift.
///
/// The coordinator keeps a local copy of the current page's rendered-text
/// matrix so repeated cell reads build the page identity at most once, and
/// the column-width sampler memoizes repeated sample texts in a per-call
/// dictionary instead of calling `GridColumnWidthEstimator.measure` per row.
@MainActor
final class GridRenderedMatrixTests: XCTestCase {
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

    private func textGrid(values: [String]) -> TableGridSnapshot {
        TableGridSnapshot(
            columns: [ExplorerColumn(name: "value", type: "VARCHAR(255)", isNullable: true)],
            cells: values.map { [.text($0, truncated: false)] }
        )
    }

    private func installedTable(for coordinator: TableGridView.Coordinator) -> NSTableView {
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        return tableView
    }

    private func renderedCellText(
        _ coordinator: TableGridView.Coordinator,
        _ tableView: NSTableView,
        row: Int,
        column: Int = 0
    ) throws -> String {
        let view = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[column], row: row)
                as? TableGridCellView
        )
        return view.gridTextField.stringValue
    }

    /// Two in-page find results that match the same number of rows.
    ///
    /// Before the matched source rows joined the page identity, both lenses
    /// hashed to the same key, so the second search's grid painted the first
    /// search's text.
    func testTwoFindResultsWithEqualMatchCountsRenderTheirOwnRows() throws {
        let memo = GridRenderedTextMemo()
        let table = ExplorerTable(
            database: ExplorerDatabase(profileID: "p", name: "tenant"),
            name: "events"
        )
        let columns = [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)]
        let source = ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: [
                [.text("Ada", truncated: false)],
                [.text("Bob", truncated: false)],
                [.text("Cleo", truncated: false)],
                [.text("Dana", truncated: false)]
            ],
            offset: 0,
            hasMore: false,
            loadedAt: Date(timeIntervalSince1970: 1_000)
        )

        func lens(_ sourceRows: [Int]) -> TableGridSnapshot {
            TableGridSnapshot(
                columns: columns,
                cells: sourceRows.map { source.cells[$0] },
                sourceTable: table,
                loadedAt: source.loadedAt,
                sourceRowIndices: sourceRows
            )
        }

        let coordinator = TableGridView.Coordinator(
            snapshot: lens([0, 2]),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Cleo")

        // The second search also matches two rows, but different ones.
        coordinator.update(
            snapshot: lens([1, 3]),
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Bob")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Dana")

        // Returning to the first search still reads its own cached text.
        coordinator.update(
            snapshot: lens([0, 2]),
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Cleo")
    }

    /// Same recipe as the coordinator's private `normalFont`
    /// (`monoDataFont(weight: .regular)`): system size, monospaced design.
    private func normalFont() -> NSFont {
        let base = NSFont.systemFont(ofSize: NSFont.systemFontSize, weight: .regular)
        guard let descriptor = base.fontDescriptor.withDesign(.monospaced) else { return base }
        return NSFont(descriptor: descriptor, size: base.pointSize) ?? base
    }

    // MARK: - Coordinator-local rendered-text matrix

    func testRepeatedReadsOnSamePageBuildIdentityAtMostOnce() throws {
        let memo = GridRenderedTextMemo()
        let snapshot = liveGrid(rows: [["Ada"], ["Grace"]], loadedAt: 1_000)
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        let buildsAfterInstall = coordinator.renderedPageIDBuildCount

        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Grace")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Grace")

        // The width sampling during install may build once; cell reads after
        // that must all be served by the local matrix without rebuilding.
        XCTAssertLessThanOrEqual(buildsAfterInstall, 1)
        XCTAssertEqual(coordinator.renderedPageIDBuildCount, buildsAfterInstall)
    }

    func testPageChangeDropsLocalMatrixAndServesNewText() throws {
        let memo = GridRenderedTextMemo()
        let first = liveGrid(rows: [["Ada"], ["Grace"]], loadedAt: 1_000)
        let coordinator = TableGridView.Coordinator(
            snapshot: first,
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        let buildsBeforeUpdate = coordinator.renderedPageIDBuildCount

        // Same columns, same row count, genuinely different rows and a new
        // fetch identity: the local matrix must be dropped.
        let second = liveGrid(rows: [["Hopper"], ["Lovelace"]], loadedAt: 2_000)
        coordinator.update(
            snapshot: second,
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        XCTAssertEqual(tableView.numberOfRows, 2)

        let textAfterChange = try renderedCellText(coordinator, tableView, row: 0)
        XCTAssertGreaterThan(coordinator.renderedPageIDBuildCount, buildsBeforeUpdate)
        // Critical: no stale text from the previous page may leak through.
        XCTAssertEqual(textAfterChange, "Hopper")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Lovelace")
    }

    func testDisplayGenerationChangeRebuildsAndServesOverrideText() throws {
        let memo = GridRenderedTextMemo()
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"], ["Grace"]]
        )
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            displayTextOverride: { _, cell in "v0:\(cell.displayText)" },
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "v0:Ada")
        let buildsBeforeUpdate = coordinator.renderedPageIDBuildCount

        coordinator.update(
            snapshot: snapshot,
            displayTextOverride: { _, cell in "v1:\(cell.displayText)" },
            displayGeneration: 1,
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )

        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "v1:Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "v1:Grace")
        XCTAssertGreaterThan(coordinator.renderedPageIDBuildCount, buildsBeforeUpdate)
        // The rebuilt matrix is stored under the new generation key, so the
        // shared memo agrees with what the cell shows.
        XCTAssertEqual(
            memo.cached(
                pageID: GridRenderedPageID(snapshot: snapshot),
                generation: 1,
                plansSignature: "sig"
            ),
            [["v1:Ada"], ["v1:Grace"]]
        )
    }

    func testRenderSignatureChangeRebuildsAndServesOverrideText() throws {
        let memo = GridRenderedTextMemo()
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"], ["Grace"]]
        )
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            displayTextOverride: { _, cell in "old:\(cell.displayText)" },
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig-a"
        )
        let tableView = installedTable(for: coordinator)
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "old:Grace")
        let buildsBeforeUpdate = coordinator.renderedPageIDBuildCount

        coordinator.update(
            snapshot: snapshot,
            displayTextOverride: { _, cell in "new:\(cell.displayText)" },
            renderedTextMemo: memo,
            renderSignature: "sig-b",
            tableView: tableView
        )

        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "new:Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "new:Grace")
        XCTAssertGreaterThan(coordinator.renderedPageIDBuildCount, buildsBeforeUpdate)
        XCTAssertEqual(
            memo.cached(
                pageID: GridRenderedPageID(snapshot: snapshot),
                generation: 0,
                plansSignature: "sig-b"
            ),
            [["new:Ada"], ["new:Grace"]]
        )
    }

    func testIdenticalRedeliveryDoesNotRebuildOrChangeText() throws {
        let memo = GridRenderedTextMemo()
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"], ["Grace"]]
        )
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        let buildsBeforeUpdate = coordinator.renderedPageIDBuildCount

        let identical = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"], ["Grace"]]
        )
        XCTAssertTrue(identical.isSameRenderedPage(as: snapshot))
        coordinator.update(
            snapshot: identical,
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )

        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 0), "Ada")
        XCTAssertEqual(try renderedCellText(coordinator, tableView, row: 1), "Grace")
        XCTAssertEqual(coordinator.renderedPageIDBuildCount, buildsBeforeUpdate)
    }

    func testBuildCountOnlyEverIncreasesAcrossTransitions() throws {
        let memo = GridRenderedTextMemo()
        let coordinator = TableGridView.Coordinator(
            snapshot: liveGrid(rows: [["Ada"], ["Grace"]], loadedAt: 1_000),
            widthStore: GridColumnWidthStore(),
            renderedTextMemo: memo,
            renderSignature: "sig"
        )
        let tableView = installedTable(for: coordinator)
        var observed: [Int] = [coordinator.renderedPageIDBuildCount]

        _ = try renderedCellText(coordinator, tableView, row: 0)
        observed.append(coordinator.renderedPageIDBuildCount)
        coordinator.update(
            snapshot: liveGrid(rows: [["Ada"], ["Grace"]], loadedAt: 1_000),
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        _ = try renderedCellText(coordinator, tableView, row: 1)
        observed.append(coordinator.renderedPageIDBuildCount)
        coordinator.update(
            snapshot: liveGrid(rows: [["Hopper"], ["Lovelace"]], loadedAt: 2_000),
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        _ = try renderedCellText(coordinator, tableView, row: 0)
        observed.append(coordinator.renderedPageIDBuildCount)
        coordinator.update(
            snapshot: liveGrid(rows: [["Hopper"], ["Lovelace"]], loadedAt: 2_000),
            displayGeneration: 7,
            renderedTextMemo: memo,
            renderSignature: "sig",
            tableView: tableView
        )
        _ = try renderedCellText(coordinator, tableView, row: 0)
        observed.append(coordinator.renderedPageIDBuildCount)

        for (previous, next) in zip(observed, observed.dropFirst()) {
            XCTAssertGreaterThanOrEqual(next, previous)
        }
        XCTAssertGreaterThan(observed.last ?? 0, observed.first ?? 0)
    }

    // MARK: - Column width sampling

    private func expectedColumnWidth(values: [String], font: NSFont) -> CGFloat {
        let headerTextWidth = max(
            GridColumnWidthEstimator.measure("value", font: TableGridView.Coordinator.headerNameFont),
            GridColumnWidthEstimator.measure("VARCHAR(255)", font: TableGridView.Coordinator.headerTypeFont)
        )
        let limit = GridColumnWidthEstimator.valueTextLimit
        let samples = GridColumnWidthEstimator.sampleIndexes(
            rowCount: values.count,
            sampleCount: GridColumnWidthEstimator.sampleRowCount
        ).map { row -> CGFloat in
            let text = String(values[row].prefix(limit))
            return GridColumnWidthEstimator.measure(text, font: font) + GridColumnWidthEstimator.cellPadding
        }
        return GridColumnWidthEstimator.width(
            headerTextWidth: headerTextWidth,
            sampleValueWidths: samples,
            maxAllowedWidth: GridColumnWidthEstimator.defaultMaximumWidth
        )
    }

    private func installedWidth(values: [String]) -> CGFloat {
        let coordinator = TableGridView.Coordinator(
            snapshot: textGrid(values: values),
            widthStore: GridColumnWidthStore()
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        return tableView.tableColumns[0].width
    }

    func testDuplicateWidestSampleMatchesEstimator() {
        // The duplicate widest value (including one over the text limit, so
        // the prefix truncation path is also exercised) must measure exactly
        // like independent `measure` calls on each distinct sample text.
        let widest = String(repeating: "w", count: 60)
        let values = [widest, "a", widest, "bb", widest]
        XCTAssertEqual(installedWidth(values: values), expectedColumnWidth(values: values, font: normalFont()))
    }

    func testAllIdenticalSamplesMatchEstimator() {
        let values = ["same-value", "same-value", "same-value"]
        XCTAssertEqual(installedWidth(values: values), expectedColumnWidth(values: values, font: normalFont()))
    }

    func testNoDuplicateSamplesMatchEstimator() {
        let values = ["alpha", "beta-value", "gamma-longer-value", "d"]
        XCTAssertEqual(installedWidth(values: values), expectedColumnWidth(values: values, font: normalFont()))
    }

    // MARK: - Clipboard csvField

    /// Byte-identical reference for the pre-commit clipboard quoting: escape
    /// first, then decide whether quoting is needed.
    private func originalClipboardField(_ value: String) -> String {
        let escaped = value.replacingOccurrences(of: "\"", with: "\"\"")
        guard value.contains(where: { $0 == "," || $0 == "\"" || $0 == "\n" || $0 == "\r" }) else {
            return value
        }
        return "\"\(escaped)\""
    }

    private func clipboardCSV(value: String) -> String {
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "v", type: "TEXT", isNullable: true)],
            cells: [[.text(value, truncated: false)]]
        )
        return TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet(integer: 0))
    }

    func testClipboardCsvFieldMatchesOriginalAlgorithm() {
        let inputs = [
            "plain text",
            "",
            "a,b",
            "say \"hi\"",
            "a,\"b",
            "line1\nline2",
            "a\rb",
            "a\r\nb",
            "\"lead",
            "trail\"",
            "\"",
            "héllo wörld ✓",
            "a\tb",
            ",",
            String(repeating: "x", count: 500),
            String(repeating: "y,", count: 200),
        ]
        for input in inputs {
            XCTAssertEqual(
                clipboardCSV(value: input),
                "v\r\n\(originalClipboardField(input))\r\n",
                "mismatch for input: \(input.debugDescription)"
            )
        }
    }

    func testClipboardCsvMultiRowMixedOutput() {
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "note", type: "TEXT", isNullable: true)],
            cells: [
                [.text("a,b", truncated: false)],
                [.null],
                [.text("line\nbreak", truncated: false)],
                [.text("quote \"here\"", truncated: false)],
            ]
        )
        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1, 2, 3])),
            "note\r\n\"a,b\"\r\n\r\n\"line\nbreak\"\r\n\"quote \"\"here\"\"\"\r\n"
        )
    }
}
