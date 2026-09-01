@testable import DBMSUI
import DBMSFFI
import XCTest

@MainActor
final class NativeShellPresentationTests: XCTestCase {
    func testTableCatalogRowsExcludeRecentTablesToKeepOneSelectionRow() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let recent = ExplorerTable(database: database, name: "archived_activity")
        let other = ExplorerTable(database: database, name: "actions")

        let catalogRows = NativeShellView.catalogRowsExcludingRecent(
            allTables: [recent, other],
            recentTables: [recent]
        )

        XCTAssertEqual(catalogRows, [other])
        XCTAssertEqual(
            Set([recent] + catalogRows).count,
            2,
            "the same table must have one canonical selectable row"
        )
    }

    func testTableCatalogRowsPreserveCatalogWhenThereAreNoRecentTables() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let tables = [
            ExplorerTable(database: database, name: "actions"),
            ExplorerTable(database: database, name: "users")
        ]

        XCTAssertEqual(
            NativeShellView.catalogRowsExcludingRecent(allTables: tables, recentTables: []),
            tables
        )
    }

    func testTableCatalogRowsDeduplicateByStableTableIdentity() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let firstInstance = ExplorerTable(database: database, name: "actions")
        let secondInstance = ExplorerTable(database: database, name: "actions")
        let other = ExplorerTable(database: database, name: "users")

        XCTAssertEqual(
            NativeShellView.catalogRowsExcludingRecent(
                allTables: [firstInstance, other],
                recentTables: [secondInstance]
            ),
            [other]
        )
    }
}
