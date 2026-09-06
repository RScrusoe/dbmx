@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Records every count request so supersession and reuse can be asserted.
final class RowCountRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var requests: [ExplorerTableBrowseRequest] = []

    func append(_ request: ExplorerTableBrowseRequest) {
        lock.withLock { requests.append(request) }
    }

    var all: [ExplorerTableBrowseRequest] { lock.withLock { requests } }
}

struct RowCountFakeClient: ExplorerClient {
    let profile = ExplorerProfile(
        id: "profile-c", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-c", name: "tenant")
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }
    let recorder = RowCountRecorder()
    var result: ExplorerRowCount? = ExplorerRowCount(value: 4_212, isExact: true)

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
        ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
            ],
            rows: [["1", "paid"], ["2", "open"]],
            offset: request.offset,
            hasMore: true
        )
    }

    func rowCount(table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> ExplorerRowCount {
        recorder.append(request)
        guard let result else { throw ExplorerClientError.bindingsUnavailable }
        return result
    }
}

@MainActor
final class RowCountViewModelTests: XCTestCase {
    private func makeViewModel(
        client: RowCountFakeClient = RowCountFakeClient()
    ) async -> (ExplorerViewModel, RowCountFakeClient) {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(100))
        return (viewModel, client)
    }

    func testCountResolvesForTheDisplayedPage() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: true)))
        XCTAssertEqual(client.recorder.all.count, 1)
    }

    func testPagingReusesTheCountForTheSameFilters() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(client.recorder.all.count, 1)

        viewModel.nextPage()
        try? await Task.sleep(for: .milliseconds(100))

        // The page changed but the matching set did not, so the displayed
        // total must be reused rather than re-queried.
        XCTAssertEqual(client.recorder.all.count, 1)
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: true)))
    }

    func testChangingFiltersRecountsTheNewMatchingSet() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(client.recorder.all.count, 1)

        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
        try? await Task.sleep(for: .milliseconds(150))

        XCTAssertEqual(client.recorder.all.count, 2)
        XCTAssertEqual(client.recorder.all.last?.filters.last?.value, "paid")
    }

    func testAFailedCountDegradesToNothingAndKeepsThePage() async {
        var client = RowCountFakeClient()
        client.result = nil
        let (viewModel, _) = await makeViewModel(client: client)

        XCTAssertEqual(viewModel.rowCountState, .unavailable)
        XCTAssertNil(viewModel.rowCountState.footerText)
        guard case .loaded = viewModel.tableState else {
            return XCTFail("a failed count must not discard the displayed page")
        }
    }
}

final class RowCountStateFormattingTests: XCTestCase {
    func testExactCountsAreGroupedInFull() {
        let state = ExplorerRowCountState.available(ExplorerRowCount(value: 1_234_567, isExact: true))
        XCTAssertEqual(state.footerText, "of \(ExplorerRowCountState.exact(1_234_567))")
        XCTAssertFalse(try XCTUnwrap(state.footerText).contains("~"))
    }

    func testEstimatesAreAlwaysMarkedApproximateAndAbbreviated() {
        let cases: [(UInt64, String)] = [
            (999, "of ~999"),
            (1_200, "of ~1.2K"),
            (45_000, "of ~45K"),
            (1_234_567, "of ~1.2M"),
            (12_345_678, "of ~12M"),
            (3_400_000_000, "of ~3.4B")
        ]
        for (value, expected) in cases {
            let state = ExplorerRowCountState.available(ExplorerRowCount(value: value, isExact: false))
            XCTAssertEqual(state.footerText, expected, "estimate text for \(value)")
        }
    }

    func testPendingAndUnavailableStatesNeverShowANumber() {
        XCTAssertEqual(ExplorerRowCountState.pending.footerText, "of …")
        XCTAssertNil(ExplorerRowCountState.unavailable.footerText)
        XCTAssertNil(ExplorerRowCountState.unavailable.helpText)
    }

    func testEstimateHelpTextExplainsWhyItIsNotExact() throws {
        let state = ExplorerRowCountState.available(ExplorerRowCount(value: 5_000_000, isExact: false))
        let help = try XCTUnwrap(state.helpText)
        XCTAssertTrue(help.contains("Approximately"))
        XCTAssertTrue(help.contains("estimate"))
    }
}
