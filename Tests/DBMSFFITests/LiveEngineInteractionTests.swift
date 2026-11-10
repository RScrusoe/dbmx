import XCTest

#if canImport(my_dbms_ffi)
import my_dbms_ffi

/// Small, opt-in tests for the generated Swift -> Rust -> MySQL boundary.
///
/// The deterministic unit tests cover the adapter with fakes. These tests
/// exercise the same generated bindings against the disposable integration
/// database, while keeping the live surface deliberately bounded.
final class LiveEngineInteractionTests: XCTestCase {
    private struct Fixture {
        let engine: ExplorerEngine
        let profileID: String
        let database: String
    }

    private func fixture() throws -> Fixture {
        let environment = ProcessInfo.processInfo.environment
        guard environment["MYDBMS_IT_ENGINE_URL"] != nil else {
            throw XCTSkip("requires the disposable MySQL integration harness")
        }
        guard
            let host = environment["MYSQL_TEST_HOST"],
            let portString = environment["MYSQL_TEST_PORT"],
            let port = UInt16(portString),
            let username = environment["MYSQL_TEST_USERNAME"],
            let password = environment["MYSQL_TEST_PASSWORD"],
            let database = environment["MYSQL_TEST_DATABASE"]
        else {
            throw XCTSkip("requires the integration harness connection variables")
        }

        let statePath = environment["MYDBMS_IT_STATE_PATH"]
            ?? FileManager.default.temporaryDirectory
                .appendingPathComponent("mydbms-swift-it-\(UUID().uuidString).sqlite")
                .path
        let engine = try ExplorerEngine.open(statePath: statePath)
        let profileID = "swift-live-integration"
        _ = try engine.saveProfile(input: ConnectionProfileInput(
            id: profileID,
            name: "Swift integration fixture",
            host: host,
            port: port,
            username: username,
            password: password,
            replaceSavedPassword: true,
            accessMode: .readOnly,
            tlsMode: .disabled,
            defaultDatabase: database,
            folder: nil,
            engine: .mySql,
            d1AccountId: nil
        ))
        return Fixture(engine: engine, profileID: profileID, database: database)
    }

    func testGeneratedQueryExecutesBoundedReadAndRejectsWrite() throws {
        let fixture = try fixture()
        let page = try fixture.engine.executeQuery(
            profileId: fixture.profileID,
            database: fixture.database,
            input: QueryInput(
                sql: "SELECT id, grp, name FROM wide_rows",
                rowLimit: 10
            )
        )

        XCTAssertEqual(page.rowCount, 10)
        XCTAssertTrue(page.hasMore, "the FFI query path must preserve the bounded-page signal")
        XCTAssertEqual(page.columns?.map(\.name), ["id", "grp", "name"])

        XCTAssertThrowsError(try fixture.engine.executeQuery(
            profileId: fixture.profileID,
            database: fixture.database,
            input: QueryInput(
                sql: "DELETE FROM wide_rows WHERE id = 1",
                rowLimit: 10
            )
        )) { error in
            XCTAssertEqual(error as? ExplorerError, .InvalidQuery)
        }
    }

    func testGeneratedSessionBrowseHonorsCacheAndExplicitRefresh() throws {
        let fixture = try fixture()
        let input = TableBrowseInput(
            offset: 0,
            pageSize: .twentyFive,
            sort: nil,
            filters: [],
            defaultSort: nil
        )
        fixture.engine.diagnosticsSetEnabled(enabled: true)
        fixture.engine.diagnosticsClear()

        XCTAssertNil(try fixture.engine.probeTableSession(
            sessionId: "swift-live-session",
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input
        ))

        let first = try fixture.engine.browsePageInSession(
            sessionId: "swift-live-session",
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input,
            refresh: false,
            knownSchemaGeneration: nil
        )
        XCTAssertEqual(first.rowCount, 25)
        XCTAssertNotNil(try fixture.engine.probeTableSession(
            sessionId: "swift-live-session",
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input
        ))

        let cached = try fixture.engine.browsePageInSession(
            sessionId: "swift-live-session",
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input,
            refresh: false,
            knownSchemaGeneration: nil
        )
        XCTAssertEqual(cached, first)
        let beforeRefresh = fixture.engine.diagnosticsSnapshot(limit: 100)
        XCTAssertTrue(beforeRefresh.events.contains {
            $0.operation == "table_page_cache" && $0.cacheState == .hit
        })

        _ = try fixture.engine.browsePageInSession(
            sessionId: "swift-live-session",
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input,
            refresh: true,
            knownSchemaGeneration: nil
        )
        let afterRefresh = fixture.engine.diagnosticsSnapshot(limit: 100)
        let hitCountBeforeRefresh = beforeRefresh.events.filter {
            $0.operation == "table_page_cache" && $0.cacheState == .hit
        }.count
        let hitCountAfterRefresh = afterRefresh.events.filter {
            $0.operation == "table_page_cache" && $0.cacheState == .hit
        }.count
        XCTAssertEqual(
            hitCountAfterRefresh,
            hitCountBeforeRefresh,
            "explicit refresh must bypass the retained page rather than report a cache hit"
        )
    }

    func testGeneratedBrowseSQLIncludesCurrentViewControls() throws {
        let fixture = try fixture()
        let input = TableBrowseInput(
            offset: 25,
            pageSize: .twentyFive,
            sort: TableSortInput(column: "id", direction: .descending),
            filters: [
                TableFilterInput(
                    column: "id",
                    operator: .greaterThan,
                    value: "10",
                    secondValue: nil
                )
            ],
            defaultSort: nil
        )
        let page = try fixture.engine.browsePage(
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows",
            input: input,
            knownSchemaGeneration: nil
        )

        let sql = try fixture.engine.renderBrowseSql(
            database: fixture.database,
            table: "wide_rows",
            columns: page.columns ?? [],
            input: input
        )

        XCTAssertFalse(sql.contains("?"))
        XCTAssertTrue(sql.contains("`id` > '10'"))
        XCTAssertTrue(sql.contains("ORDER BY `wide_rows`.`id` DESC"))
        XCTAssertTrue(sql.hasSuffix("LIMIT 25 OFFSET 25"))
    }

    func testGeneratedVisitedTablesRoundTripThroughEngine() throws {
        let fixture = try fixture()
        try fixture.engine.recordRecentVisitedTable(
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows"
        )
        try fixture.engine.recordRecentVisitedTable(
            profileId: fixture.profileID,
            database: fixture.database,
            table: "types_kitchen"
        )
        try fixture.engine.recordRecentVisitedTable(
            profileId: fixture.profileID,
            database: fixture.database,
            table: "wide_rows"
        )

        let destinations = try fixture.engine.recentVisitedTables()
        XCTAssertEqual(destinations.count, 2)
        XCTAssertEqual(destinations[0].tableName, "wide_rows")
        XCTAssertEqual(destinations[0].databaseName, fixture.database)
        XCTAssertEqual(destinations[1].tableName, "types_kitchen")

        XCTAssertThrowsError(try fixture.engine.recordRecentVisitedTable(
            profileId: "missing-profile",
            database: fixture.database,
            table: "wide_rows"
        )) { error in
            XCTAssertEqual(error as? ExplorerError, .ProfileNotFound)
        }
    }
}
#endif
