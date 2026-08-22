import XCTest
@testable import DBMSUI
import DBMSFFI

/// A client whose catalogs are cold until the test warms them, so palette
/// cache-miss degradation is observable.
struct PaletteFakeClient: ExplorerClient {
    let profile = ExplorerProfile(
        id: "profile-p", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-p", name: "tenant")
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [table], hasMore: false)
    }
    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        // Simulate the production adapter: the cache warms after one load.
        warmTableCatalog ? .init(items: [table], hasMore: false) : nil
    }
    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
            ],
            rows: [["1", "paid"]],
            offset: request.offset,
            hasMore: false
        )
    }

    var warmTableCatalog = false
}

@MainActor
final class CommandPaletteViewModelTests: XCTestCase {
    private func makeViewModel(warmTables: Bool) async -> (ExplorerViewModel, PaletteFakeClient) {
        let client = PaletteFakeClient(warmTableCatalog: warmTables)
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(50))
        return (viewModel, client)
    }

    func testShowAndDismissResetsPaletteState() async {
        let (viewModel, _) = await makeViewModel(warmTables: true)

        viewModel.showCommandPalette()
        XCTAssertTrue(viewModel.isCommandPalettePresented)
        XCTAssertEqual(viewModel.commandPaletteLayer, .default)

        viewModel.setCommandPaletteText(">ref")
        XCTAssertEqual(viewModel.commandPaletteLayer, .actions)

        viewModel.dismissCommandPalette()
        XCTAssertFalse(viewModel.isCommandPalettePresented)
        XCTAssertEqual(viewModel.commandPaletteLayer, .default)
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
    }

    func testActionsLayerListsAllActions() async {
        let (viewModel, _) = await makeViewModel(warmTables: true)

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">")
        XCTAssertEqual(viewModel.commandPaletteLayer, .actions)
        XCTAssertEqual(viewModel.commandPaletteResults.items.count, CommandPaletteAction.allCases.count)
    }

    func testActionDispatchNewTabAndClearFilters() async {
        let (viewModel, _) = await makeViewModel(warmTables: true)

        viewModel.addFilterRow()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">new")
        guard let newTab = viewModel.commandPaletteResults.items.first else {
            return XCTFail("expected action results")
        }
        viewModel.selectCommandPaletteItem(newTab)
        XCTAssertEqual(viewModel.contexts.count, 2)

        viewModel.addFilterRow()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">clear")
        guard let clearFilters = viewModel.commandPaletteResults.items.first else {
            return XCTFail("expected action results")
        }
        viewModel.selectCommandPaletteItem(clearFilters)
        XCTAssertTrue(viewModel.filterRows.isEmpty)
    }

    func testDatabaseSelectionWithoutWarmCatalogDoesNotPretendToSearch() async {
        let (viewModel, client) = await makeViewModel(warmTables: false)

        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText("db:ten")
        XCTAssertEqual(viewModel.commandPaletteLayer, .databases)
        // Cold cache degrades to no results rather than fake matches.
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)

        viewModel.dismissCommandPalette()
        XCTAssertFalse(viewModel.isCommandPalettePresented)
    }

    func testBackspaceOnEmptyExitsLayer() async {
        let (viewModel, _) = await makeViewModel(warmTables: true)

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">clear filters")
        XCTAssertEqual(viewModel.commandPaletteLayer, .actions)

        XCTAssertTrue(viewModel.commandPaletteBackspaceOnEmpty())
        XCTAssertEqual(viewModel.commandPaletteLayer, .default)
        XCTAssertFalse(viewModel.commandPaletteBackspaceOnEmpty())
    }
}
