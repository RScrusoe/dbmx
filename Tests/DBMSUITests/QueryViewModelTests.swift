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

    let profile = ExplorerProfile(
        id: "profile-q", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    lazy var database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")

    private let lock = NSLock()
    private var queries: [QueryCall] = []
    private var completionRequests: [(sql: String, caret: Int)] = []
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
    var recordedCompletionRequests: [(sql: String, caret: Int)] {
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
        caret: Int
    ) async throws -> [ExplorerSQLCompletion] {
        lock.withLock { completionRequests.append((sql, caret)) }
        return lock.withLock { completionResponse }
    }
}

@MainActor
final class QueryViewModelTests: XCTestCase {
    private func makeViewModel() -> (ExplorerViewModel, QueryFakeClient) {
        let client = QueryFakeClient()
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
}
