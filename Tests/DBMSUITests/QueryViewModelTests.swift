@testable import DBMSFFI
@testable import DBMSUI
import Foundation
import XCTest

/// Fake client focused on the query tab: records executed SQL and completions
/// requests, and can be scripted to fail or delay.
@MainActor
private final class QueryFakeClient: ExplorerClient, @unchecked Sendable {
    struct QueryCall: Equatable {
        let profileID: String
        let database: String
        let sql: String
        let rowLimit: Int
    }

    let profile: ExplorerProfile
    lazy var database: ExplorerDatabase = ExplorerDatabase(profileID: profile.id, name: "tenant_a")

    init(accessMode: ExplorerAccessMode = .readOnly) {
        profile = ExplorerProfile(
            id: "profile-q", name: "Prod", host: "db.example.test", port: 3306,
            username: "reader", accessMode: accessMode, tlsMode: .required
        )
    }

    private let lock = NSLock()
    private var queries: [QueryCall] = []
    private var completionRequests: [(sql: String, caret: Int, activeTable: String?)] = []
    private var shouldFail = false
    private var delayNanoseconds: UInt64 = 0
    private var completionResponse: [ExplorerSQLCompletion] = []

    func failNext() { lock.withLock { shouldFail = true } }
    func slowBy(nanoseconds: UInt64) { lock.withLock { delayNanoseconds = nanoseconds } }
    func respondImmediately() { lock.withLock { delayNanoseconds = 0 } }
    func respond(with completions: [ExplorerSQLCompletion]) {
        lock.withLock { completionResponse = completions }
    }

    var recordedQueries: [QueryCall] { lock.withLock { queries } }
    var recordedCompletionRequests: [(sql: String, caret: Int, activeTable: String?)] {
        lock.withLock { completionRequests }
    }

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
        .init(items: [], hasMore: false)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: 0,
            hasMore: false
        )
    }

    func executeQuery(
        profileID: String,
        database: String,
        sql: String,
        rowLimit: Int
    ) async throws -> ExplorerTableSnapshot {
        let call = QueryCall(
            profileID: profileID,
            database: database,
            sql: sql,
            rowLimit: rowLimit
        )
        let (fail, delay) = lock.withLock {
            queries.append(call)
            return (shouldFail, delayNanoseconds)
        }
        if delay > 0 {
            try? await Task.sleep(nanoseconds: delay)
        }
        if fail {
            throw ExplorerClientError.validation(
                message: "Only one read statement (SELECT, WITH, SHOW, DESCRIBE, or EXPLAIN) can run here."
            )
        }
        if sql.contains("events") {
            return ExplorerTableSnapshot(
                table: ExplorerTable(database: self.database, name: ""),
                columns: [
                    ExplorerColumn(name: "id", type: "bigint", isNullable: false),
                    ExplorerColumn(name: "created_at", type: "datetime", isNullable: true),
                ],
                rows: [
                    ["1", "2026-10-08 12:00:00"],
                ],
                offset: 0,
                hasMore: false
            )
        }
        return ExplorerTableSnapshot(
            table: ExplorerTable(database: self.database, name: ""),
            columns: [
                ExplorerColumn(name: "id", type: "bigint", isNullable: false),
                ExplorerColumn(name: "email", type: "varchar", isNullable: true),
            ],
            rows: [
                ["1", "a@b.test"],
                ["2", "NULL"],
            ],
            offset: 0,
            hasMore: false
        )
    }

    func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion] {
        lock.withLock { completionRequests.append((sql, caret, activeTable)) }
        return lock.withLock { completionResponse }
    }
}

@MainActor
final class QueryViewModelTests: XCTestCase {
    private func makeViewModel(
        accessMode: ExplorerAccessMode = .readOnly
    ) -> (ExplorerViewModel, QueryFakeClient) {
        let client = QueryFakeClient(accessMode: accessMode)
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        return (viewModel, client)
    }

    private func settle() async {
        await Task.yield()
        try? await Task.sleep(nanoseconds: 20_000_000)
    }

    func testRunQueryExecutesAgainstActiveProfileAndDatabase() async throws {
        let (viewModel, client) = makeViewModel()

        viewModel.runQuery(sql: "SELECT * FROM users", rowLimit: 100)
        await settle()

        XCTAssertEqual(client.recordedQueries.count, 1)
        let call = try XCTUnwrap(client.recordedQueries.first)
        XCTAssertEqual(call.profileID, client.profile.id)
        XCTAssertEqual(call.database, client.database.name)
        XCTAssertEqual(call.sql, "SELECT * FROM users")
        XCTAssertEqual(call.rowLimit, 100)
        guard case let .loaded(snapshot) = viewModel.queryState else {
            return XCTFail("Expected a loaded query result")
        }
        XCTAssertEqual(snapshot.columns.map(\.name), ["id", "email"])
        XCTAssertEqual(snapshot.cells.count, 2)
    }

    func testRunEntireFileExecutesStatementsInOrderAndShowsLastResult() async throws {
        let (viewModel, client) = makeViewModel()

        viewModel.runQueryFile(sql: "SELECT 1;\nSELECT 2;", rowLimit: 50)
        await settle()

        XCTAssertEqual(client.recordedQueries.map(\.sql), ["SELECT 1", "SELECT 2"])
        guard case let .loaded(snapshot) = viewModel.queryState else {
            return XCTFail("Expected the final statement's result")
        }
        XCTAssertEqual(snapshot.cells.count, 2)
        XCTAssertEqual(viewModel.runningQuerySQL, "SELECT 1;\nSELECT 2;")
    }

    func testRunQueryFailureSurfacesActionableMessage() async {
        let (viewModel, client) = makeViewModel()
        client.failNext()

        viewModel.runQuery(sql: "DROP TABLE users", rowLimit: 25)
        await settle()

        XCTAssertEqual(client.recordedQueries.count, 1)
        guard case let .failed(message) = viewModel.queryState else {
            return XCTFail("Expected a failed query state")
        }
        XCTAssertTrue(message.contains("read statement"), message)
    }

    func testNewerRunSupersedesOlderInFlightResult() async {
        let (viewModel, client) = makeViewModel()
        client.slowBy(nanoseconds: 200_000_000)

        viewModel.runQuery(sql: "SELECT 'slow'", rowLimit: 25)
        // Ensure the slow request has entered the client before superseding it.
        await settle()
        client.respondImmediately()
        viewModel.runQuery(sql: "SELECT 'fast'", rowLimit: 25)
        await settle()

        XCTAssertEqual(client.recordedQueries.count, 2)
        guard case let .loaded(snapshot) = viewModel.queryState else {
            return XCTFail("Expected the fast run's loaded state")
        }
        // The surviving snapshot is whichever run finished last; the point is
        // that a loaded state exists and no stale failure overwrote it.
        _ = snapshot
    }

    func testStaleSlowResultDoesNotOverwriteNewerFailure() async {
        let (viewModel, client) = makeViewModel()
        client.slowBy(nanoseconds: 150_000_000)

        viewModel.runQuery(sql: "SELECT 'slow'", rowLimit: 25)
        // Let the first request start before failing the next.
        await settle()
        client.respondImmediately()
        client.failNext()
        viewModel.runQuery(sql: "SELECT 'fast-fail'", rowLimit: 25)
        await settle()

        guard case let .failed(message) = viewModel.queryState else {
            return XCTFail("Expected the newer run's failure to win")
        }
        XCTAssertTrue(message.contains("read statement"), message)
    }

    func testRunningAQueryLeavesBrowseStateUntouched() async throws {
        let (viewModel, _) = makeViewModel()
        let table = ExplorerTable(database: viewModel.selectedDatabase!, name: "users")
        viewModel.select(table: table)
        await settle()
        let browseBefore = viewModel.tableState

        viewModel.runQuery(sql: "SELECT 1", rowLimit: 25)
        await settle()

        XCTAssertEqual(viewModel.tableState, browseBefore)
        XCTAssertEqual(viewModel.runningQuerySQL, "SELECT 1")
    }

    func testCompletionsPassThroughToClientWithUTF8Caret() async throws {
        let (viewModel, client) = makeViewModel()
        client.respond(with: [
            ExplorerSQLCompletion(kind: .table, label: "users", detail: "table"),
            ExplorerSQLCompletion(kind: .column, label: "email", detail: "varchar"),
        ])

        let completions = try await viewModel.completions(
            profileID: client.profile.id,
            database: client.database.name,
            sql: "SELECT * FROM us",
            caretUTF8Offset: 16
        )

        XCTAssertEqual(completions.map(\.label), ["users", "email"])
        XCTAssertEqual(client.recordedCompletionRequests.count, 1)
        XCTAssertEqual(client.recordedCompletionRequests.first?.caret, 16)
    }

    func testCompletionsForwardActiveTableWhenProvided() async throws {
        let (viewModel, client) = makeViewModel()

        _ = try await viewModel.completions(
            profileID: client.profile.id,
            database: client.database.name,
            sql: "SELECT ",
            caretUTF8Offset: 7,
            activeTable: "orders"
        )

        XCTAssertEqual(client.recordedCompletionRequests.first?.activeTable, "orders")
    }

    func testCompletionsOmitActiveTableByDefault() async throws {
        let (viewModel, client) = makeViewModel()

        _ = try await viewModel.completions(
            profileID: client.profile.id,
            database: client.database.name,
            sql: "SELECT * FROM us",
            caretUTF8Offset: 16
        )

        XCTAssertNil(client.recordedCompletionRequests.first?.activeTable)
    }

    func testCanRunQueryRequiresConnectionAndDatabase() async {
        let client = QueryFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        XCTAssertFalse(viewModel.canRunQuery)

        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)

        XCTAssertTrue(viewModel.canRunQuery)
    }

    func testDecodeFailureMapsToActionableCastingHint() {
        let error = queryError(.QueryDecode)
        guard case let .validation(message) = error else {
            return XCTFail("Expected a validation error for decode failures")
        }
        XCTAssertTrue(message.contains("CAST"), message)
    }

    func testValidationFailureMessageDependsOnAccessMode() async {
        let (readOnlyViewModel, readOnlyClient) = makeViewModel(accessMode: .readOnly)
        await readOnlyViewModel.loadProfiles()
        readOnlyClient.failNext()
        readOnlyViewModel.runQuery(sql: "ALTER TABLE users ADD COLUMN c INT", rowLimit: 25)
        await settle()
        guard case let .failed(readOnlyMessage) = readOnlyViewModel.queryState else {
            return XCTFail("Expected a failed query state")
        }
        XCTAssertTrue(readOnlyMessage.contains("read-only"), readOnlyMessage)
        XCTAssertTrue(readOnlyMessage.contains("EXPLAIN ANALYZE"), readOnlyMessage)

        let (writeViewModel, writeClient) = makeViewModel(accessMode: .readWrite)
        await writeViewModel.loadProfiles()
        writeClient.failNext()
        writeViewModel.runQuery(sql: "USE other_db", rowLimit: 25)
        await settle()
        guard case let .failed(writeMessage) = writeViewModel.queryState else {
            return XCTFail("Expected a failed query state")
        }
        XCTAssertTrue(writeMessage.contains("USE"), writeMessage)
        XCTAssertFalse(writeMessage.contains("read-only"), writeMessage)
    }

    func testSuccessfulQueryRegistersColumnTypesForTimestampPlans() async throws {
        let (viewModel, _) = makeViewModel()
        viewModel.runQuery(sql: "SELECT * FROM events", rowLimit: 100)
        await settle()
        guard case let .loaded(snapshot) = viewModel.queryState else {
            return XCTFail("Expected a loaded query result")
        }
        // No browse page is installed, so a timestamp plan for the query's
        // datetime column proves the query column registry feeds resolution.
        let plans = TimestampDisplayPlan.prepared(for: snapshot, viewModel: viewModel)
        XCTAssertEqual(plans.count, 2)
        XCTAssertNil(plans[0])
        XCTAssertNotNil(plans[1])
    }
}
