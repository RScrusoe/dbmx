@testable import DBMSUI
import DBMSFFI
import XCTest

final class CellFilterActionsTests: XCTestCase {
    private func column(_ name: String, _ type: String) -> ExplorerColumn {
        ExplorerColumn(name: name, type: type, isNullable: true)
    }

    func testTextColumnOffersCompleteTextOperatorSet() {
        let operators = CellFilterActions.availableOperators(for: column("note", "varchar(255)"))
        XCTAssertEqual(operators, [
            .contains, .doesNotContain,
            .startsWith, .doesNotStartWith,
            .endsWith, .doesNotEndWith,
            .equal, .notEqual, .inList, .notInList,
            .matchesRegex, .doesNotMatchRegex,
            .isEmpty, .isNotEmpty,
            .isNull, .isNotNull,
        ])
    }

    func testOrderedColumnsOfferNativeComparisonsAndRanges() {
        let expected: [ExplorerTableFilterOperator] = [
            .equal, .notEqual, .inList, .notInList, .greaterThan, .greaterOrEqual,
            .lessThan, .lessOrEqual, .between, .notBetween, .isNull, .isNotNull,
        ]
        for type in ["decimal(10,2)", "datetime(6)", "bigint unsigned", "year"] {
            XCTAssertEqual(CellFilterActions.availableOperators(for: column("value", type)), expected)
        }
    }

    func testBooleanJsonBinaryAndMissingColumnsUseTypeSpecificOperators() {
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("enabled", "tinyint(1)")),
            [.isTrue, .isFalse, .equal, .notEqual, .isNull, .isNotNull]
        )
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("payload", "json")),
            [.jsonContains, .jsonDoesNotContain, .hasJsonPath, .doesNotHaveJsonPath, .equal, .notEqual, .isNull, .isNotNull]
        )
        XCTAssertEqual(
            CellFilterActions.availableOperators(for: column("payload", "longblob")),
            [.equal, .notEqual, .inList, .notInList, .isNull, .isNotNull]
        )
        XCTAssertEqual(CellFilterActions.availableOperators(for: nil), [.equal, .notEqual, .inList, .notInList, .isNull, .isNotNull])
    }

    func testNonNullableColumnOmitsNullOperators() {
        let required = ExplorerColumn(name: "name", type: "text", isNullable: false)
        XCTAssertFalse(CellFilterActions.availableOperators(for: required).contains(.isNull))
        XCTAssertFalse(CellFilterActions.availableOperators(for: required).contains(.isNotNull))
    }

    func testCellValueOperatorsExcludeNoValueAndRangeOperators() {
        let text = CellFilterActions.cellValueOperators(for: column("note", "varchar(255)"))
        XCTAssertTrue(text.contains(.contains))
        XCTAssertTrue(text.contains(.matchesRegex))
        XCTAssertTrue(text.contains(.inList))
        XCTAssertTrue(text.contains(.notInList))
        XCTAssertFalse(text.contains(.isEmpty))
        XCTAssertFalse(text.contains(.isNotEmpty))
        XCTAssertFalse(text.contains(.isNull))
        XCTAssertFalse(text.contains(.between))
        XCTAssertFalse(text.contains(.notBetween))

        let ordered = CellFilterActions.cellValueOperators(for: column("amount", "decimal(10,2)"))
        XCTAssertTrue(ordered.contains(.equal))
        XCTAssertTrue(ordered.contains(.inList))
        XCTAssertFalse(ordered.contains(.between))
    }

    /// Equals is the default wherever the column type offers it, matching the
    /// filter bar's Sequel-Ace-style behaviour; only types without an equality
    /// operator fall back to the first type-appropriate operator.
    func testDefaultOperatorAndSecondValueRequirements() {
        XCTAssertEqual(CellFilterActions.defaultOperator(for: column("note", "text")), .equal)
        XCTAssertEqual(CellFilterActions.defaultOperator(for: column("amount", "int")), .equal)
        XCTAssertEqual(CellFilterActions.defaultOperator(for: column("flag", "tinyint(1)")), .equal)
        XCTAssertEqual(CellFilterActions.defaultOperator(for: column("doc", "json")), .equal)
        XCTAssertEqual(CellFilterActions.defaultOperator(for: nil), .equal)
        XCTAssertTrue(ExplorerTableFilterOperator.between.requiresSecondValue)
        XCTAssertTrue(ExplorerTableFilterOperator.notBetween.requiresSecondValue)
        XCTAssertTrue(ExplorerTableFilterOperator.inList.requiresValue)
        XCTAssertTrue(ExplorerTableFilterOperator.notInList.requiresValue)
        XCTAssertFalse(ExplorerTableFilterOperator.inList.requiresSecondValue)
        XCTAssertFalse(ExplorerTableFilterOperator.notInList.requiresSecondValue)
        XCTAssertFalse(ExplorerTableFilterOperator.equal.requiresSecondValue)
        XCTAssertFalse(ExplorerTableFilterOperator.isNull.requiresValue)
        XCTAssertFalse(ExplorerTableFilterOperator.isEmpty.requiresValue)
        XCTAssertTrue(ExplorerTableFilterOperator.matchesRegex.requiresValue)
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
