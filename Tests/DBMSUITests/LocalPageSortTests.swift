@testable import DBMSUI
import DBMSFFI
import XCTest

final class LocalPageSortTests: XCTestCase {
    private func rows(_ values: [ExplorerTableCell]) -> [[ExplorerTableCell]] {
        values.map { [$0] }
    }

    private func order(
        _ cells: [ExplorerTableCell],
        type: String? = "VARCHAR(255)",
        direction: ExplorerTableSortDirection = .ascending
    ) -> [Int] {
        LocalPageSort.sortedRowIndexes(
            cells: rows(cells),
            column: 0,
            columnType: type,
            direction: direction
        )
    }

    func testNullsSortLastInBothDirections() {
        let cells: [ExplorerTableCell] = [.text("b", truncated: false), .null, .text("a", truncated: false)]
        XCTAssertEqual(order(cells), [2, 0, 1])
        XCTAssertEqual(order(cells, direction: .descending), [0, 2, 1])
    }

    func testSortIsStableForTies() {
        let cells: [ExplorerTableCell] = [.text("b", truncated: false), .text("a", truncated: false), .text("a", truncated: false)]
        XCTAssertEqual(order(cells), [1, 2, 0])
    }

    func testNumericTextInNumericColumnsComparesNumerically() {
        let cells: [ExplorerTableCell] = [
            .text("10", truncated: false), .text("9", truncated: false), .text("2", truncated: false),
        ]
        XCTAssertEqual(order(cells, type: "BIGINT"), [2, 1, 0])
    }

    func testLargeUnsignedIntegersCompareExactly() {
        let cells: [ExplorerTableCell] = [
            .unsignedInteger(18_446_744_073_709_551_615), .unsignedInteger(9_223_372_036_854_775_807),
        ]
        XCTAssertEqual(order(cells, type: "BIGINT UNSIGNED"), [1, 0])
    }

    func testDecimalsAndScientificTextCompareNumerically() {
        let cells: [ExplorerTableCell] = [
            .text("1e3", truncated: false), .text("999.5", truncated: false), .decimal("1000.00"),
        ]
        // 1e3 ties 1000.00 numerically, so the tie keeps original order.
        XCTAssertEqual(order(cells, type: "DECIMAL(10,2)"), [1, 0, 2])
    }

    func testBooleansOrderFalseBeforeTrue() {
        XCTAssertEqual(order([.boolean(true), .boolean(false)]), [1, 0])
    }

    func testDateTimesCompareChronologically() {
        let cells: [ExplorerTableCell] = [
            .dateTime("2026-09-02 10:00:00.000000"), .dateTime("2026-09-01 10:00:00.000000"),
        ]
        XCTAssertEqual(order(cells, type: "DATETIME(6)"), [1, 0])
    }

    func testTextUsesNaturalOrdering() {
        let cells: [ExplorerTableCell] = [.text("file10", truncated: false), .text("file9", truncated: false)]
        XCTAssertEqual(order(cells), [1, 0])
    }

    func testTruncatedPreviewsRefuseLocalSort() {
        let cells = rows([.text("abc", truncated: true)])
        XCTAssertFalse(LocalPageSort.canSortLocally(cells: cells, column: 0))
        XCTAssertTrue(LocalPageSort.canSortLocally(
            cells: rows([.text("abc", truncated: false)]),
            column: 0
        ))
    }

    func testNumericTypeClassifier() {
        XCTAssertTrue(LocalPageSort.isNumericColumnType("BIGINT"))
        XCTAssertTrue(LocalPageSort.isNumericColumnType("decimal(10,2)"))
        XCTAssertFalse(LocalPageSort.isNumericColumnType("tinyint(1)"))
        XCTAssertFalse(LocalPageSort.isNumericColumnType("VARCHAR(255)"))
        XCTAssertFalse(LocalPageSort.isNumericColumnType(nil))
    }
}
