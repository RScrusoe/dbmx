@testable import DBMSUI
import DBMSFFI
import XCTest

final class TableSidebarKeyboardTests: XCTestCase {
    private let tables = [
        ExplorerTable(database: ExplorerDatabase(profileID: "prod", name: "tenant_a"), name: "actions"),
        ExplorerTable(database: ExplorerDatabase(profileID: "prod", name: "tenant_a"), name: "events"),
        ExplorerTable(database: ExplorerDatabase(profileID: "prod", name: "tenant_a"), name: "users")
    ]

    func testArrowFromSearchEntersAtFirstOrLastVisibleRow() {
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: tables,
                direction: .down
            ),
            tables[0].id
        )
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: tables,
                direction: .up
            ),
            tables[2].id
        )
    }

    func testFirstArrowFromSearchUsesFilteredTableSequence() {
        let filtered = tables.filter { $0.name != "events" }

        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: filtered,
                direction: .down
            ),
            filtered.first?.id
        )
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: filtered,
                direction: .up
            ),
            filtered.last?.id
        )
    }

    func testArrowMovementAdvancesAndClampsAtBothEnds() {
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[0].id,
                in: tables,
                direction: .down
            ),
            tables[1].id
        )
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[2].id,
                in: tables,
                direction: .down
            ),
            tables[2].id
        )
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[0].id,
                in: tables,
                direction: .up
            ),
            tables[0].id
        )

        var currentID: String? = tables[1].id
        for _ in 0..<10 {
            currentID = TableSidebarKeyboardNavigation.movedSelection(
                currentID: currentID,
                in: tables,
                direction: .down
            )
        }
        XCTAssertEqual(currentID, tables[2].id)
    }

    func testFilteringChangesKeyboardTargetsAndInvalidatesMissingSelection() {
        let filtered = tables.filter { $0.name.contains("event") }

        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[0].id,
                in: filtered,
                direction: .down
            ),
            filtered[0].id
        )
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[0].id,
                in: filtered,
                direction: .up
            ),
            filtered[0].id
        )
        XCTAssertNil(
            TableSidebarKeyboardNavigation.table(withID: tables[0].id, in: filtered)
        )
    }

    func testEmptyFilteredListHasNoArrowTargetOrEnterResult() {
        XCTAssertNil(
            TableSidebarKeyboardNavigation.movedSelection(
                currentID: tables[0].id,
                in: [],
                direction: .down
            )
        )
        XCTAssertNil(TableSidebarKeyboardNavigation.table(withID: tables[0].id, in: []))
    }

    func testEnterResolvesOnlyTheHighlightedVisibleTable() {
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.table(withID: tables[1].id, in: tables),
            tables[1]
        )
        XCTAssertNil(TableSidebarKeyboardNavigation.table(withID: nil, in: tables))
        XCTAssertNil(TableSidebarKeyboardNavigation.table(withID: "missing", in: tables))
    }

    func testRecentRowsAreKeyboardTargetsOnceAndBeforeRemainingCatalogRows() {
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.visibleTables(
                filteredTables: [tables[0], tables[1], tables[2]],
                recentTables: [tables[1], tables[1]],
                searchText: ""
            ),
            [tables[1], tables[0], tables[2]]
        )
    }

    func testSearchModeUsesFilteredCatalogOrderWithoutRecentRows() {
        XCTAssertEqual(
            TableSidebarKeyboardNavigation.visibleTables(
                filteredTables: [tables[1]],
                recentTables: [tables[2]],
                searchText: "event"
            ),
            [tables[1]]
        )
    }
}
