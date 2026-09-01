@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class AutoRefreshBrowseRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [Bool] = []

    func append(_ refresh: Bool) {
        lock.withLock { values.append(refresh) }
    }

    var all: [Bool] {
        lock.withLock { values }
    }
}

/// Minimal client serving one table so filter application through the normal
/// Apply path can be observed without a live database.
struct CellFilterFakeClient: ExplorerClient {
    let profile = ExplorerProfile(
        id: "profile-f", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-f", name: "tenant")
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }
    let autoRefreshBrowseRecorder = AutoRefreshBrowseRecorder()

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

    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        autoRefreshBrowseRecorder.append(refresh)
        return ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true),
                ExplorerColumn(name: "amount", type: "DECIMAL(10,2)", isNullable: true)
            ],
            rows: [["1", "paid", "12.50"], ["2", "open", "3.00"]],
            offset: request.offset,
            hasMore: false
        )
    }
}

@MainActor
final class CellFilterIntegrationTests: XCTestCase {
    private var recordedRequests: [ExplorerTableBrowseRequest] = []

    private func makeViewModel() async -> (ExplorerViewModel, CellFilterFakeClient) {
        let client = CellFilterFakeClient()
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

    func testCellFilterAppendsEnabledRowAndAppliesWithoutTouchingExistingRows() async {
        let (viewModel, _) = await makeViewModel()
        XCTAssertEqual(viewModel.filterRows.count, 1)

        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
        XCTAssertEqual(viewModel.filterRows.count, 2)

        let appended = viewModel.filterRows[1]
        XCTAssertTrue(appended.isEnabled)
        XCTAssertEqual(appended.column, "status")
        XCTAssertEqual(appended.operator, .equal)
        XCTAssertEqual(appended.value, "paid")
        XCTAssertEqual(viewModel.selectedFilterRowID, appended.id)
        XCTAssertNil(viewModel.filterValidationMessage)

        // Applied filters contain the enabled cell row. The auto-installed
        // default row starts disabled and contributes nothing.
        XCTAssertEqual(viewModel.activeBrowseRequest.filters.count, 1)
        XCTAssertEqual(viewModel.activeBrowseRequest.filters.last?.column, "status")
        XCTAssertEqual(viewModel.activeBrowseRequest.filters.last?.value, "paid")
    }

    func testNullCellFilterUsesOperatorWithoutValue() async {
        let (viewModel, _) = await makeViewModel()
        viewModel.addCellFilter(CellFilterRowAction(column: "amount", operator: .isNull, value: ""))
        XCTAssertEqual(viewModel.activeBrowseRequest.filters.last?.operator, .isNull)
        XCTAssertNil(viewModel.activeBrowseRequest.filters.last?.value)
    }

    func testClearFiltersResetsEverything() async {
        let (viewModel, _) = await makeViewModel()
        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .notEqual, value: "void"))
        viewModel.clearFilter()
        XCTAssertTrue(viewModel.activeBrowseRequest.filters.isEmpty)
    }
}
