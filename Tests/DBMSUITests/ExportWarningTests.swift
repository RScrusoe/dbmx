@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Fake client for the large-table export guard: scripts the overview
/// estimate and records whether export pages were actually read.
private final class ExportWarningFakeClient: ExplorerClient, @unchecked Sendable {
    enum OverviewBehavior {
        case estimate(UInt64?)
        case failure
    }

    let profile = ExplorerProfile(
        id: "profile-export-warning", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    lazy var database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
    lazy var table = ExplorerTable(database: database, name: "events")

    private let lock = NSLock()
    private var overviewBehavior: OverviewBehavior
    private var exportCursors: [[ExplorerPrimaryKeyValue]?] = []
    private var browsePageCounts: [Int] = []

    init(overviewBehavior: OverviewBehavior) {
        self.overviewBehavior = overviewBehavior
    }

    /// One entry per export page read. The export pages by primary-key cursor,
    /// so the first and only request carries no cursor.
    var recordedExportCursors: [[ExplorerPrimaryKeyValue]?] { lock.withLock { exportCursors } }
    /// How many times ordinary browsing reached this fake. An export must
    /// leave this untouched, which is what proves the export never falls back
    /// to the truncating browse page.
    var recordedBrowseCalls: Int { lock.withLock { browsePageCounts.count } }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        self.database
    }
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
        lock.withLock { browsePageCounts.append(request.pageSize.rowCount) }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]],
            offset: request.offset,
            hasMore: false
        )
    }
    func exportPage(
        table: ExplorerTable,
        request: ExplorerTableExportRequest
    ) async throws -> ExplorerTableExportPage {
        lock.withLock { exportCursors.append(request.afterPrimaryKey) }
        return ExplorerTableExportPage(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            cells: [[.signedInteger(1)], [.signedInteger(2)]],
            hasMore: false,
            nextPrimaryKey: nil
        )
    }
    func overview(table: ExplorerTable) async throws -> ExplorerTableOverview {
        switch overviewBehavior {
        case .failure:
            throw ExplorerClientError.connection(message: "Information schema unavailable")
        case let .estimate(rows):
            return ExplorerTableOverview(
                table: table,
                columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
                indexes: [],
                stats: ExplorerTableStats(estimatedRows: rows)
            )
        }
    }
    func createTableSQL(table: ExplorerTable) async throws -> String {
        "CREATE TABLE `\(table.name)` (`id` BIGINT NOT NULL);\n"
    }
}

@MainActor
final class ExportWarningTests: XCTestCase {
    private func makeDestination() -> URL {
        FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-export-warning-\(UUID().uuidString).csv")
    }

    func testEstimateBelowThresholdStartsExportImmediately() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(42))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )
        XCTAssertEqual(client.recordedExportCursors, [nil])
    }

    func testEstimateAboveThresholdWaitsForConfirmationWithoutReadingPages() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(25_000))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(.needsConfirmation(estimatedRowCount: 25_000), in: viewModel)
        XCTAssertTrue(client.recordedExportCursors.isEmpty)
    }

    func testConfirmProceedsWithCapturedRequestAndCompletes() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(25_000))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)
        await waitForState(.needsConfirmation(estimatedRowCount: 25_000), in: viewModel)

        viewModel.confirmLargeTableExport()
        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )
        XCTAssertEqual(client.recordedExportCursors, [nil])

        viewModel.confirmLargeTableExport()
        viewModel.cancelLargeTableExport()
        await waitForIdleTasks(in: viewModel)
        XCTAssertEqual(client.recordedExportCursors, [nil])
    }

    func testCancelResetsToIdleAndLaterConfirmsAreInert() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(25_000))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)
        await waitForState(.needsConfirmation(estimatedRowCount: 25_000), in: viewModel)

        viewModel.cancelLargeTableExport()
        XCTAssertEqual(viewModel.completeTableExportState, .idle)

        viewModel.confirmLargeTableExport()
        await waitForIdleTasks(in: viewModel)
        XCTAssertTrue(client.recordedExportCursors.isEmpty)
        XCTAssertEqual(viewModel.completeTableExportState, .idle)
    }

    func testMissingEstimatedRowsNeverBlocksExport() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(nil))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )
        XCTAssertEqual(client.recordedExportCursors, [nil])
    }

    func testOverviewFailureNeverBlocksOrFailsExport() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .failure)
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )
        XCTAssertEqual(client.recordedExportCursors, [nil])
    }

    func testExactlyTenThousandEstimatedRowsExportsImmediately() async throws {
        let client = ExportWarningFakeClient(
            overviewBehavior: .estimate(CompleteTableExporter.largeTableWarningThreshold)
        )
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )
        XCTAssertEqual(client.recordedExportCursors, [nil])
    }

    func testTenThousandAndOneEstimatedRowsRequiresConfirmation() async throws {
        let client = ExportWarningFakeClient(
            overviewBehavior: .estimate(CompleteTableExporter.largeTableWarningThreshold + 1)
        )
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)

        await waitForState(
            .needsConfirmation(estimatedRowCount: CompleteTableExporter.largeTableWarningThreshold + 1),
            in: viewModel
        )
        XCTAssertTrue(client.recordedExportCursors.isEmpty)
    }

    private func waitForState(_ target: ExplorerActionState, in viewModel: ExplorerViewModel) async {
        let deadline = Date().addingTimeInterval(5)
        while viewModel.completeTableExportState != target && Date() < deadline {
            await Task.yield()
            try? await Task.sleep(nanoseconds: 10_000_000)
        }
        if viewModel.completeTableExportState != target {
            XCTFail("Expected \(target), got \(viewModel.completeTableExportState)")
        }
    }

    /// The export must read pages through `exportPage`, never `browse`: the
    /// browse page caps large values at 1 KB and pages by row offset.
    func testExportReadsPagesThroughTheExportQueryNotTheBrowsePage() async throws {
        let client = ExportWarningFakeClient(overviewBehavior: .estimate(42))
        let viewModel = ExplorerViewModel(client: client)
        let destination = makeDestination()
        defer { try? FileManager.default.removeItem(at: destination) }

        viewModel.exportCompleteTable(table: client.table, format: .csv, destination: destination)
        await waitForState(
            .succeeded("Exported 2 rows to \(destination.lastPathComponent)."),
            in: viewModel
        )

        XCTAssertEqual(client.recordedExportCursors, [nil])
        XCTAssertEqual(client.recordedBrowseCalls, 0, "export must not use the browse page")
    }

    private func waitForIdleTasks(in _: ExplorerViewModel) async {
        try? await Task.sleep(nanoseconds: 100_000_000)
    }
}
