@testable import DBMSUI
import DBMSFFI
import XCTest

final class CellFilterActionsTests: XCTestCase {
    private func column(_ name: String, _ type: String) -> ExplorerColumn {
        ExplorerColumn(name: name, type: type, isNullable: true)
    }

    func testTextColumnOffersEqualNotEqualContains() {
        let operators = CellFilterActions.availableOperators(for: column("note", "varchar(255)"))
        XCTAssertEqual(operators, [.equal, .notEqual, .contains])
    }

    func testOrderedColumnExcludesContains() {
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("amount", "decimal(10,2)")),
            [.equal, .notEqual]
        )
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("created", "datetime(6)")),
            [.equal, .notEqual]
        )
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("id", "bigint unsigned")),
            [.equal, .notEqual]
        )
    }

    func testMissingColumnStillOffersTextOperators() {
        XCTAssertEqual(CellFilterActions.availableOperators(for: nil), [.equal, .notEqual, .contains])
    }

    func testNullCellProducesNullOperatorRowsWithoutValue() {
        let nullColumn = column("note", "TEXT")
        for filterOperator in [ExplorerTableFilterOperator.isNull, .isNotNull] {
            let action = CellFilterActions.filterRow(column: nullColumn, operator: filterOperator, rawValue: nil)
            XCTAssertNotNil(action)
            XCTAssertEqual(action?.column, "note")
            XCTAssertEqual(action?.operator, filterOperator)
            XCTAssertEqual(action?.value, "")
        }
        // Null operators ignore any supplied raw value.
        let ignoredValue = CellFilterActions.filterRow(column: nullColumn, operator: .isNull, rawValue: "unused")
        XCTAssertEqual(ignoredValue?.value, "")
    }

    func testValuedCellProducesTypedRow() {
        let action = CellFilterActions.filterRow(column: column("status", "VARCHAR"), operator: .equal, rawValue: "paid")
        XCTAssertEqual(action, CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
    }

    func testUnknownOperatorWithoutValueProducesNothing() {
        XCTAssertNil(CellFilterActions.filterRow(column: nil, operator: .equal, rawValue: "x"))
        XCTAssertNil(CellFilterActions.filterRow(column: column("s", "VARCHAR"), operator: .equal, rawValue: nil))
    }

    func testSQLClauseQuotesValuesAndIdentifiers() {
        XCTAssertEqual(
            CellFilterActions.sqlClause(columnName: "status", rawValue: "paid"),
            "`status` = 'paid'"
        )
        XCTAssertEqual(
            CellFilterActions.sqlClause(columnName: "note", rawValue: "it's a \"test\"\\path"),
            "`note` = 'it''s a \"test\"\\\\path'"
        )
        XCTAssertEqual(CellFilterActions.sqlClause(columnName: "order", rawValue: nil), "`order` IS NULL")
    }
}
