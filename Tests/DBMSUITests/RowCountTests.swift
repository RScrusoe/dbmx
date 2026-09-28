@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Records every count request so supersession and reuse can be asserted.
/// Estimate and exact requests are recorded separately to prove the footer
/// stays estimate-first and measures only on demand.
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
    let estimateRecorder = RowCountRecorder()
    let exactRecorder = RowCountRecorder()
    var estimateResult: ExplorerRowCount? = ExplorerRowCount(value: 4_212, isExact: false)
    var exactResult: ExplorerRowCount? = ExplorerRowCount(value: 4_209, isExact: true)
    var exactDelayMilliseconds: UInt64 = 0
    var browseDelayMilliseconds: UInt64 = 0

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
        if browseDelayMilliseconds > 0 {
            try? await Task.sleep(for: .milliseconds(Int(browseDelayMilliseconds)))
        }
        return ExplorerTableSnapshot(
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

    func estimateRowCount(table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> ExplorerRowCount {
        estimateRecorder.append(request)
        guard let estimateResult else { throw ExplorerClientError.bindingsUnavailable }
        return estimateResult
    }

    func rowCount(table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> ExplorerRowCount {
        if exactDelayMilliseconds > 0 {
            try? await Task.sleep(for: .milliseconds(Int(exactDelayMilliseconds)))
        }
        exactRecorder.append(request)
        guard let exactResult else { throw ExplorerClientError.bindingsUnavailable }
        return exactResult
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

    func testCountResolvesAnEstimateForTheDisplayedPage() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))
        XCTAssertEqual(client.estimateRecorder.all.count, 1)
        // The footer must not measure on its own: no exact count runs.
        XCTAssertEqual(client.exactRecorder.all.count, 0)
    }

    func testFreshOpenEstimatesAfterThePageInstalls() async {
        var client = RowCountFakeClient()
        client.browseDelayMilliseconds = 400
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else { return XCTFail("table expected") }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(150))

        // The page is still in flight, and the estimate waits behind it now:
        // F-075 serializes the count after install so the page holds the pool.
        guard case .loading = viewModel.tableState else {
            return XCTFail("page should still be loading")
        }
        XCTAssertEqual(client.estimateRecorder.all.count, 0)

        try? await Task.sleep(for: .milliseconds(450))
        guard case .loaded = viewModel.tableState else { return XCTFail("page should load") }
        XCTAssertEqual(client.estimateRecorder.all.count, 1, "page install runs exactly one estimate")
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))
    }

    func testPagingReusesTheEstimateForTheSameFilters() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(client.estimateRecorder.all.count, 1)

        viewModel.nextPage()
        try? await Task.sleep(for: .milliseconds(100))

        // The page changed but the matching set did not, so the displayed
        // estimate must be reused rather than re-queried.
        XCTAssertEqual(client.estimateRecorder.all.count, 1)
        XCTAssertEqual(client.exactRecorder.all.count, 0)
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))
    }

    func testChangingFiltersReestimatesTheNewMatchingSet() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertEqual(client.estimateRecorder.all.count, 1)

        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
        try? await Task.sleep(for: .milliseconds(150))

        XCTAssertEqual(client.estimateRecorder.all.count, 2)
        XCTAssertEqual(client.estimateRecorder.all.last?.filters.last?.value, "paid")
        XCTAssertEqual(client.exactRecorder.all.count, 0)
    }

    func testAFailedEstimateDegradesToNothingAndKeepsThePage() async {
        var client = RowCountFakeClient()
        client.estimateResult = nil
        let (viewModel, _) = await makeViewModel(client: client)

        XCTAssertEqual(viewModel.rowCountState, .unavailable)
        XCTAssertNil(viewModel.rowCountState.footerText)
        guard case .loaded = viewModel.tableState else {
            return XCTFail("a failed estimate must not discard the displayed page")
        }
    }

    func testExactCountReplacesTheEstimateOnlyOnDemand() async {
        let (viewModel, client) = await makeViewModel()
        XCTAssertTrue(viewModel.rowCountState.offersExactCount)

        viewModel.requestExactRowCount()
        try? await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_209, isExact: true)))
        XCTAssertFalse(viewModel.rowCountState.offersExactCount)
        XCTAssertEqual(client.exactRecorder.all.count, 1)
        // The estimate ran once for the page; the exact count ran once more.
        XCTAssertEqual(client.estimateRecorder.all.count, 1)
    }

    func testExactCountReusesTheSameFiltersAsTheDisplayedEstimate() async {
        let (viewModel, client) = await makeViewModel()
        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
        try? await Task.sleep(for: .milliseconds(150))
        viewModel.requestExactRowCount()
        try? await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(client.exactRecorder.all.last?.filters.last?.value, "paid")
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_209, isExact: true)))
    }

    func testAFailedExactCountKeepsTheDisplayedEstimate() async {
        var client = RowCountFakeClient()
        client.exactResult = nil
        let (viewModel, _) = await makeViewModel(client: client)

        viewModel.requestExactRowCount()
        try? await Task.sleep(for: .milliseconds(100))

        // The measurement failed but the estimate it would have replaced is
        // still truthful, so it stays on screen.
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))
        XCTAssertTrue(viewModel.rowCountState.offersExactCount)
    }

    func testAnInFlightExactCountIsSupersededByNewFilters() async {
        var client = RowCountFakeClient()
        client.exactDelayMilliseconds = 200
        let (viewModel, _) = await makeViewModel(client: client)
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))

        viewModel.requestExactRowCount()
        viewModel.addCellFilter(CellFilterRowAction(column: "status", operator: .equal, value: "paid"))
        try? await Task.sleep(for: .milliseconds(400))

        // The stale measurement must never land next to the newer filtered
        // page: the new estimate wins and the button stays offered.
        XCTAssertEqual(viewModel.rowCountState, .available(ExplorerRowCount(value: 4_212, isExact: false)))
        XCTAssertTrue(viewModel.rowCountState.offersExactCount)
        XCTAssertFalse(viewModel.isResolvingExactCount)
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

    func testExactCountIsOfferedOnlyForEstimates() {
        XCTAssertTrue(
            ExplorerRowCountState.available(ExplorerRowCount(value: 5_000_000, isExact: false)).offersExactCount
        )
        XCTAssertFalse(
            ExplorerRowCountState.available(ExplorerRowCount(value: 5_000_000, isExact: true)).offersExactCount
        )
        XCTAssertFalse(ExplorerRowCountState.pending.offersExactCount)
        XCTAssertFalse(ExplorerRowCountState.unavailable.offersExactCount)
    }
}
