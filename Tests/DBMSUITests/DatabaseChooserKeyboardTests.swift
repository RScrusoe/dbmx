@testable import DBMSUI
import DBMSFFI
import XCTest

final class DatabaseChooserKeyboardTests: XCTestCase {
    private let databases = [
        ExplorerDatabase(profileID: "prod", name: "tenant_a"),
        ExplorerDatabase(profileID: "prod", name: "tenant_b"),
        ExplorerDatabase(profileID: "prod", name: "tenant_c")
    ]

    func testFilteredResultsAreTheOnlyKeyboardTargets() {
        let filtered = databases.filter { $0.name.contains("b") }

        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: filtered,
                direction: .down
            ),
            filtered[0].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: filtered[0].id,
                in: filtered,
                direction: .down
            ),
            filtered[0].id
        )
    }

    func testFilteringOutCurrentSelectionStartsAtTheRelevantFilteredEdge() {
        let filtered = databases.filter { $0.name != "tenant_b" }

        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[1].id,
                in: filtered,
                direction: .down
            ),
            filtered[0].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[1].id,
                in: filtered,
                direction: .up
            ),
            filtered[1].id
        )
    }

    func testArrowNavigationEntersListAndClampsAtBothEnds() {
        // This is the path used by the search field's first arrow press: no
        // prior Tab/focus transfer is needed to choose the relevant edge.
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: databases,
                direction: .down
            ),
            databases[0].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[0].id,
                in: databases,
                direction: .down
            ),
            databases[1].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[2].id,
                in: databases,
                direction: .down
            ),
            databases[2].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: databases,
                direction: .up
            ),
            databases[2].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[2].id,
                in: databases,
                direction: .up
            ),
            databases[1].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: databases[0].id,
                in: databases,
                direction: .up
            ),
            databases[0].id
        )
    }

    func testFirstArrowFromSearchTargetsFilteredDatabaseInDirection() {
        let filtered = databases.filter { $0.name != "tenant_b" }

        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: filtered,
                direction: .down
            ),
            filtered.first?.id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: filtered,
                direction: .up
            ),
            filtered.last?.id
        )
    }

    func testMissingCurrentIDUsesFirstOrLastDependingOnArrowDirection() {
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: "prod:missing",
                in: databases,
                direction: .down
            ),
            databases[0].id
        )
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: "prod:missing",
                in: databases,
                direction: .up
            ),
            databases[2].id
        )
    }

    func testEmptyListHasNoKeyboardSelection() {
        XCTAssertNil(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: nil,
                in: [],
                direction: .down
            )
        )
        XCTAssertNil(
            DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: "prod:missing",
                in: [],
                direction: .up
            )
        )
    }

    func testRepeatedMovementAtAnEdgeIsStable() {
        var currentID: String? = databases[0].id
        for _ in 0..<10 {
            currentID = DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: currentID,
                in: databases,
                direction: .up
            )
        }
        XCTAssertEqual(currentID, databases[0].id)

        currentID = databases[2].id
        for _ in 0..<10 {
            currentID = DatabaseChooserKeyboardNavigation.movedSelection(
                currentID: currentID,
                in: databases,
                direction: .down
            )
        }
        XCTAssertEqual(currentID, databases[2].id)
    }

    func testEnterResolvesFocusedDatabaseForConnection() {
        let focusedID = databases[1].id

        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.database(withID: focusedID, in: databases),
            databases[1]
        )
        XCTAssertNil(
            DatabaseChooserKeyboardNavigation.database(withID: nil, in: databases)
        )
        XCTAssertNil(
            DatabaseChooserKeyboardNavigation.database(withID: "missing", in: databases)
        )
    }

    func testSearchResultReplacementRetainsOnlyVisibleSelection() {
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.retainedSelection(
                currentID: databases[1].id,
                in: databases
            ),
            databases[1].id
        )
        XCTAssertNil(
            DatabaseChooserKeyboardNavigation.retainedSelection(
                currentID: databases[1].id,
                in: databases.filter { $0.name != "tenant_b" }
            )
        )
    }

    func testRecentDatabaseAppearsOnceBeforeCatalogRows() {
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.orderedDatabases(
                recent: [databases[1]],
                catalog: [databases[0], databases[1], databases[2]]
            ),
            [databases[1], databases[0], databases[2]]
        )
    }

    func testDuplicateRecentRowsAreAlsoCollapsedWithoutReordering() {
        XCTAssertEqual(
            DatabaseChooserKeyboardNavigation.orderedDatabases(
                recent: [databases[1], databases[1]],
                catalog: [databases[1], databases[0], databases[0], databases[2]]
            ),
            [databases[1], databases[0], databases[2]]
        )
    }
}
