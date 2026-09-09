@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class PreferenceSaveRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [(profileID: String, database: String, table: String, preference: ExplorerTableBrowsePreference)] = []

    func append(profileID: String, database: String, table: String, preference: ExplorerTableBrowsePreference) {
        lock.withLock { values.append((profileID, database, table, preference)) }
    }

    var all: [(profileID: String, database: String, table: String, preference: ExplorerTableBrowsePreference)] {
        lock.withLock { values }
    }

    var last: (profileID: String, database: String, table: String, preference: ExplorerTableBrowsePreference)? {
        lock.withLock { values.last }
    }
}

private final class BrowseRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [ExplorerTableBrowseRequest] = []

    func append(_ value: ExplorerTableBrowseRequest) { lock.withLock { values.append(value) } }
    var first: ExplorerTableBrowseRequest? { lock.withLock { values.first } }
    var all: [ExplorerTableBrowseRequest] { lock.withLock { values } }
}

private struct PreferenceFakeClient: ExplorerClient {
    let savedProfile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    let storedPreference: ExplorerTableBrowsePreference?
    let preferenceReadCount: PreferenceSaveRecorder
    let preferenceSaves: PreferenceSaveRecorder
    let browseRequests: BrowseRecorder

    init(
        storedPreference: ExplorerTableBrowsePreference? = nil,
        profileID: String = "profile-a"
    ) {
        let profile = ExplorerProfile(
            id: profileID, name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: profileID, name: "tenant_a")
        self.savedProfile = profile
        self.database = database
        self.table = ExplorerTable(database: database, name: "users")
        self.storedPreference = storedPreference
        self.preferenceReadCount = PreferenceSaveRecorder()
        self.preferenceSaves = PreferenceSaveRecorder()
        self.browseRequests = BrowseRecorder()
    }

    func profiles() async throws -> [ExplorerProfile] { [savedProfile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { savedProfile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [table], hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        browseRequests.append(request)
        return ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            rows: [["1", "a@example.test"]],
            offset: request.offset,
            hasMore: false
        )
    }

    func readTableBrowsePreference(
        profileID: String,
        database: String,
        table: String
    ) async throws -> ExplorerTableBrowsePreference? {
        preferenceReadCount.append(profileID: profileID, database: database, table: table, preference: .init(filters: [], sort: nil))
        return storedPreference
    }

    func saveTableBrowsePreference(
        profileID: String,
        database: String,
        table: String,
        preference: ExplorerTableBrowsePreference
    ) async throws {
        preferenceSaves.append(profileID: profileID, database: database, table: table, preference: preference)
    }
}

@MainActor
final class TableBrowsePreferenceTests: XCTestCase {
    private static let savedFilter = ExplorerTableFilter(column: "email", operator: .contains, value: "x")

    private func makeViewModel(client: PreferenceFakeClient) -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        return viewModel
    }

    private func waitForSaves(_ count: Int, on recorder: PreferenceSaveRecorder) async {
        for _ in 0..<500 where recorder.all.count < count {
            await Task.yield()
        }
        await Task.yield()
    }

    func testFreshOpenUsesSavedPreferenceForFirstRequestAndControls() async {
        let client = PreferenceFakeClient(
            storedPreference: ExplorerTableBrowsePreference(
                filters: [Self.savedFilter],
                sort: ExplorerTableSort(column: "id", direction: .descending)
            )
        )
        let viewModel = makeViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()

        let firstRequest = client.browseRequests.first
        XCTAssertEqual(firstRequest?.filters, [Self.savedFilter])
        XCTAssertEqual(firstRequest?.sort, ExplorerTableSort(column: "id", direction: .descending))
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortDirection, .descending)
        XCTAssertEqual(viewModel.filterRows.count, 1)
        XCTAssertEqual(viewModel.filterRows.first?.column, "email")
        XCTAssertTrue(viewModel.filterRows.first?.isEnabled ?? false)
        XCTAssertNil(viewModel.filterValidationMessage)
    }

    func testFreshOpenWithoutPreferenceSeedsPrimaryKeyRowAfterLoading() async {
        let client = PreferenceFakeClient()
        let viewModel = makeViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()

        let firstRequest = client.browseRequests.first
        XCTAssertEqual(firstRequest?.filters, [])
        XCTAssertNil(firstRequest?.sort)
        XCTAssertEqual(viewModel.filterRows.count, 1)
        XCTAssertEqual(viewModel.filterRows.first?.column, "id")
        XCTAssertTrue(viewModel.activeBrowseRequest.filters.isEmpty)
    }

    func testStoredEmptyPreferenceSuppressesDefaultSeedRow() async {
        let client = PreferenceFakeClient(
            storedPreference: ExplorerTableBrowsePreference(filters: [], sort: nil)
        )
        let viewModel = makeViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()

        XCTAssertTrue(viewModel.filterRows.isEmpty, "an explicitly saved empty preference means no deduced default rows")
    }

    func testApplyFiltersPersistsAppliedFiltersAndSortToTheTablesKey() async {
        let client = PreferenceFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        viewModel.setFilterColumn("email")
        viewModel.setFilterOperator(.contains)
        viewModel.setFilterValue("example")
        viewModel.applyFilters()
        await waitForSaves(3, on: client.preferenceSaves)

        let save = client.preferenceSaves.last
        XCTAssertEqual(save?.profileID, "profile-a")
        XCTAssertEqual(save?.database, "tenant_a")
        XCTAssertEqual(save?.table, "users")
        XCTAssertEqual(save?.preference.filters, [
            ExplorerTableFilter(column: "email", operator: .contains, value: "example")
        ])
        XCTAssertEqual(save?.preference.sort, ExplorerTableSort(column: "id", direction: .descending))
    }

    func testLocalSortNeverPersistsAndRestoredPreferenceIsDatabaseScope() async {
        let client = PreferenceFakeClient(
            storedPreference: ExplorerTableBrowsePreference(
                filters: [],
                sort: ExplorerTableSort(column: "id", direction: .descending)
            )
        )
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        XCTAssertEqual(viewModel.sortScope, .database)
        let savesAfterOpen = client.preferenceSaves.all.count

        XCTAssertTrue(viewModel.applyLocalSort(column: "email", direction: .ascending))
        XCTAssertEqual(viewModel.sortScope, .currentPage)
        viewModel.clearSort()
        await settle()

        XCTAssertEqual(client.preferenceSaves.all.count, savesAfterOpen)
        XCTAssertEqual(viewModel.sortScope, .database)
    }

    func testHeaderSortMenuPersistsEachStage() async {
        let client = PreferenceFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        viewModel.applyDatabaseSort(column: "email", direction: .ascending)
        await waitForSaves(1, on: client.preferenceSaves)
        XCTAssertEqual(client.preferenceSaves.last?.preference.sort, ExplorerTableSort(column: "email", direction: .ascending))

        viewModel.applyDatabaseSort(column: "email", direction: .descending)
        await waitForSaves(2, on: client.preferenceSaves)
        XCTAssertEqual(client.preferenceSaves.last?.preference.sort, ExplorerTableSort(column: "email", direction: .descending))

        viewModel.clearSort()
        await waitForSaves(3, on: client.preferenceSaves)
        XCTAssertNil(client.preferenceSaves.last?.preference.sort)
    }

    func testClearFilterPersistsEmptyFiltersWhileKeepingExplicitSort() async {
        let client = PreferenceFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        viewModel.setSortColumn("id")

        viewModel.clearFilter()
        await waitForSaves(1, on: client.preferenceSaves)

        let save = client.preferenceSaves.last
        XCTAssertEqual(save?.table, "users")
        XCTAssertTrue(save?.preference.filters.isEmpty ?? false)
        XCTAssertEqual(save?.preference.sort, ExplorerTableSort(column: "id", direction: .ascending))
    }

    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }
}

