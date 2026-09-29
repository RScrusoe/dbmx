@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Serves a 70-database catalog (40 cold, then 30 warm, in that order) so the
/// `db:` layer's top-50 cap lands mid-warm-set: the first 10 warm databases
/// are visible, the last 20 are truncated away.
private final class DatabaseLayerFakeClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "dblayer", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )

    let coldNames = (0..<40).map { String(format: "cold_%02d", $0) }
    let warmNames = (0..<30).map { String(format: "warm_%02d", $0) }
    var allNames: [String] { coldNames + warmNames }

    private let lock = NSLock()
    private var searchCountValue = 0
    var searchCount: Int { lock.withLock { searchCountValue } }

    var databases: [ExplorerDatabase] {
        allNames.map { ExplorerDatabase(profileID: profile.id, name: $0) }
    }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        databases.first { $0.name == database }
    }

    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        lock.withLock { searchCountValue += 1 }
        return .init(items: databases, hasMore: false)
    }

    func cachedDatabases(profileID: String, query: String) -> ExplorerCatalogResult<ExplorerDatabase>? {
        guard profileID == profile.id else { return nil }
        return .init(items: databases, hasMore: false)
    }

    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        guard warmNames.contains(database.name) else { return nil }
        return .init(items: [ExplorerTable(database: database, name: "events")], hasMore: false)
    }

    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [], hasMore: false)
    }

    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }
}

@MainActor
final class DatabaseLayerWarmTablesTests: XCTestCase {
    private func makeViewModel() async -> (ExplorerViewModel, DatabaseLayerFakeClient) {
        let client = DatabaseLayerFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        for _ in 0..<20 { await Task.yield() }
        return (viewModel, client)
    }

    private func paletteItem(
        _ viewModel: ExplorerViewModel,
        matching predicate: (CommandPaletteItem.Destination) -> Bool
    ) throws -> CommandPaletteItem {
        try XCTUnwrap(viewModel.commandPaletteResults.items.first(where: { predicate($0.destination) }))
    }

    /// Reaches the `db:` layer the way a user does: `showCommandPalette()`,
    /// then `setCommandPaletteText("db:…")`. The first call enters
    /// `.databases`; rewriting the text to bare `"db:"` keeps that layer with
    /// an empty query, which ranks by recency (stable catalog order here) and
    /// caps at `CommandPaletteModel.maximumResults` (50).
    func testWarmMarkingAppliesOnlyToVisibleRowsAndKeepsOrdering() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText("db:cold")
        XCTAssertEqual(viewModel.commandPaletteLayer, .databases)
        viewModel.setCommandPaletteText("db:")
        XCTAssertEqual(viewModel.commandPaletteLayer, .databases)

        let results = viewModel.commandPaletteResults
        XCTAssertEqual(results.items.count, CommandPaletteModel.maximumResults)
        XCTAssertTrue(results.isTruncated)

        // Ordering is unchanged by the subtitle rewrite: catalog order,
        // capped at the first 50.
        let expectedIDs = (client.coldNames + client.warmNames.prefix(10)).map { "db:\($0)" }
        XCTAssertEqual(results.items.map(\.id), expectedIDs)

        // The 40 visible cold databases keep the plain subtitle…
        for item in results.items.prefix(40) {
            XCTAssertEqual(item.subtitle, "Database", "\(item.title) must stay unmarked")
        }
        // …the 10 visible warm ones are marked…
        for item in results.items.suffix(10) {
            XCTAssertEqual(item.subtitle, "Database · tables ready", "\(item.title) must be marked")
        }
        // …and the 20 warm databases truncated beyond the cap are never
        // marked: they do not appear at all.
        for name in client.warmNames.suffix(20) {
            XCTAssertFalse(results.items.contains { $0.title == name }, "\(name) is beyond the cap")
        }
        XCTAssertEqual(client.searchCount, 0, "sidebar and palette both reuse the cached catalog without refetching")
    }

    func testWarmDatabaseBeyondTheCapIsMarkedWhenItRanksVisible() async throws {
        let (viewModel, _) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText("db:warm_29")
        XCTAssertEqual(viewModel.commandPaletteLayer, .databases)

        let results = viewModel.commandPaletteResults
        XCTAssertEqual(results.items.map(\.title), ["warm_29"])
        XCTAssertFalse(results.isTruncated)
        XCTAssertEqual(results.items.first?.subtitle, "Database · tables ready")
    }

    /// The sibling browse-databases layer lists the same databases but never
    /// rewrites subtitles, pinning that only the `db:` layer marks warmth.
    /// Reached via the explicit Quick Jump flow: default → browseTable action
    /// → connection → `.browseDatabases`.
    func testBrowseDatabaseLayerLeavesWarmSubtitlesPlain() async throws {
        let (viewModel, _) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try paletteItem(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try paletteItem(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == "dblayer" }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseDatabases(profileID: "dblayer"))

        let results = viewModel.commandPaletteResults
        XCTAssertEqual(results.items.count, CommandPaletteModel.maximumResults)
        for item in results.items {
            XCTAssertEqual(item.subtitle, "Database", "\(item.title) must not be warm-marked outside the db: layer")
        }
        XCTAssertTrue(results.items.contains { $0.title == "warm_00" }, "a warm database is present but unmarked")
    }
}
