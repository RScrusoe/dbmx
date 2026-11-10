@testable import DBMSFFI
import XCTest
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

final class EngineClientTests: XCTestCase {
#if canImport(my_dbms_ffi)
    func testMapsGeneratedProfileConnectionFailuresToActionableErrors() {
        XCTAssertEqual(
            profileTestError(.Connection, engine: .mySQL),
            .connection(
                message: "MySQL could not establish a connection. Check the host, port, credentials, and TLS setting."
            )
        )
        XCTAssertEqual(
            profileTestError(.OperationTimedOut, engine: .mySQL),
            .connection(message: "The MySQL connection timed out.")
        )
        XCTAssertEqual(
            profileTestError(.Explorer, engine: .mySQL),
            .connection(
                message: "The connection succeeded, but the default database could not be verified."
            )
        )
    }

    func testMapsGeneratedProfileConnectionFailuresToEngineAwareErrors() {
        XCTAssertEqual(
            profileTestError(.Connection, engine: .d1),
            .connection(
                message: "Cloudflare D1 could not connect. Check the D1 database name and that wrangler is installed and logged in."
            )
        )
        XCTAssertEqual(
            profileTestError(.OperationTimedOut, engine: .d1),
            .connection(message: "The Cloudflare D1 connection timed out.")
        )
        XCTAssertEqual(
            profileTestError(.Explorer, engine: .d1),
            .connection(
                message: "The connection succeeded, but the default database could not be verified."
            )
        )
    }

    func testMapsGeneratedTableDecodeFailuresToTableErrors() {
        XCTAssertEqual(
            tableLoadError(.Explorer),
            .operation(message: "This table could not be loaded. Refresh its schema and try again.")
        )
        XCTAssertEqual(
            tableLoadError(.OperationTimedOut),
            .operation(message: "Loading this table timed out.")
        )
        XCTAssertEqual(
            tableLoadError(.Connection),
            .connection(message: "The database connection failed while loading this table.")
        )
    }
#endif

    func testLiveApplicationStateSavesAndBrowsesVerifiedTunnel() async throws {
        guard ProcessInfo.processInfo.environment["MYDBMS_LIVE_STATE_TEST"] == "1" else {
            throw XCTSkip("requires explicit live state and tunnel opt-in")
        }
        let client = GeneratedExplorerClient.live
        let draft = ExplorerProfileDraft(
            id: "verified-sdm-stage-4",
            name: "automation stage 4",
            host: "127.0.0.1",
            port: "10009",
            username: "",
            password: "",
            replaceSavedPassword: true,
            accessMode: .readWrite,
            tlsMode: .disabled,
            defaultDatabase: "north_multitenant"
        )

        try await client.test(profile: draft)
        let saved = try await client.save(profile: draft)
        let profiles = try await client.profiles()
        XCTAssertTrue(profiles.contains(saved))
        let databases = try await client.searchDatabases(
            profileID: saved.id,
            query: "north_multitenant",
            refresh: true
        )
        let database = try XCTUnwrap(databases.items.first { $0.name == "north_multitenant" })
        let tables = try await client.tables(in: database, refresh: true)
        let table = try XCTUnwrap(tables.items.first)
        let request = ExplorerTableBrowseRequest(offset: 0, pageSize: .oneHundred)
        let snapshot = try await client.browse(table: table, request: request, refresh: true)
        XCTAssertLessThanOrEqual(snapshot.rows.count, 100)

        let firstColumn = try XCTUnwrap(snapshot.columns.first)
        let sortedAndFiltered = try await client.browse(
            table: table,
            request: ExplorerTableBrowseRequest(
                offset: 0,
                pageSize: .twentyFive,
                sort: ExplorerTableSort(column: firstColumn.name, direction: .descending),
                filter: ExplorerTableFilter(column: firstColumn.name, operator: .isNotNull, value: nil)
            ),
            refresh: true
        )
        XCTAssertLessThanOrEqual(sortedAndFiltered.rows.count, 25)
        XCTAssertEqual(sortedAndFiltered.offset, 0)

        if snapshot.hasMore {
            let followingPage = try await client.browse(
                table: table,
                request: ExplorerTableBrowseRequest(offset: 100, pageSize: .oneHundred),
                refresh: true
            )
            XCTAssertEqual(followingPage.offset, 100)
        }

        let cached = try await client.browse(table: table, request: request, refresh: false)
        XCTAssertEqual(cached, snapshot)
    }

    func testLiveClientCallsGeneratedRustBoundary() async throws {
        let status = try await GeneratedEngineClient.live.health()

        XCTAssertEqual(status, EngineStatus(name: "my-dbms", version: "0.1.0"))
    }

    func testMapsSuccessfulGeneratedCall() async throws {
        let client = GeneratedEngineClient {
            EngineStatus(name: "my-dbms", version: "0.1.0")
        }

        let status = try await client.health()

        XCTAssertEqual(status, EngineStatus(name: "my-dbms", version: "0.1.0"))
    }

    func testMapsGeneratedFailureToStableApplicationError() async {
        struct GeneratedFailure: Error, CustomStringConvertible {
            let description = "health probe failed"
        }
        let client = GeneratedEngineClient {
            throw GeneratedFailure()
        }

        do {
            _ = try await client.health()
            XCTFail("Expected health to fail")
        } catch {
            XCTAssertEqual(
                error as? EngineClientError,
                .engineFailure(message: "health probe failed")
            )
        }
    }

    func testRejectsInvalidGeneratedResponse() async {
        let client = GeneratedEngineClient {
            EngineStatus(name: "", version: "0.1.0")
        }

        do {
            _ = try await client.health()
            XCTFail("Expected validation to fail")
        } catch {
            XCTAssertEqual(
                error as? EngineClientError,
                .invalidResponse(reason: "engine name is empty")
            )
        }
    }

    func testExplorerAdapterRoutesCompleteBoundedPage() async throws {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let expected = ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: 0,
            hasMore: false
        )
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { draft in
                ExplorerProfile(
                    id: "profile-a", name: draft.name, host: draft.host, port: 3306,
                    username: draft.username,
                    accessMode: draft.accessMode, tlsMode: draft.tlsMode
                )
            },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [database], hasMore: false) },
            resolveDatabase: { _, _ in database },
            tables: { _, _ in .init(items: [table], hasMore: false) },
            browse: { receivedTable, request, _ in
                XCTAssertEqual(receivedTable, table)
                XCTAssertEqual(request, ExplorerTableBrowseRequest(
                    offset: 0,
                    pageSize: .fifty,
                    sort: ExplorerTableSort(column: "id", direction: .descending),
                    filter: ExplorerTableFilter(column: "id", operator: .equal, value: "1")
                ))
                return expected
            }
        ))

        let snapshot = try await client.browse(
            table: table,
            request: ExplorerTableBrowseRequest(
                offset: 0,
                pageSize: .fifty,
                sort: ExplorerTableSort(column: "id", direction: .descending),
                filter: ExplorerTableFilter(column: "id", operator: .equal, value: "1")
            ),
            refresh: false
        )

        XCTAssertEqual(snapshot, expected)
    }

    func testExplorerAdapterRoutesBoundedAdHocQuery() async throws {
        let expected = ExplorerTableSnapshot(
            table: ExplorerTable(
                database: ExplorerDatabase(profileID: "profile-a", name: "tenant_a"),
                name: ""
            ),
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: 0,
            hasMore: false
        )
        let received = LockedValue<(String, String, String, Int)>()
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
            executeQuery: { profileID, database, sql, rowLimit in
                received.set((profileID, database, sql, rowLimit))
                return expected
            }
        ))

        let snapshot = try await client.executeQuery(
            profileID: "profile-a",
            database: "tenant_a",
            sql: "SELECT 'a;b'",
            rowLimit: 25
        )

        XCTAssertEqual(snapshot, expected)
        XCTAssertEqual(received.value?.0, "profile-a")
        XCTAssertEqual(received.value?.1, "tenant_a")
        XCTAssertEqual(received.value?.2, "SELECT 'a;b'")
        XCTAssertEqual(received.value?.3, 25)
    }

    func testExplorerAdapterRoutesCurrentViewSQL() async throws {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let request = ExplorerTableBrowseRequest(
            offset: 25,
            pageSize: .fifty,
            sort: .init(column: "id", direction: .descending),
            filter: .init(column: "id", operator: .greaterThan, value: "10")
        )
        let columns = [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)]
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
            browseSQL: { receivedTable, receivedRequest, receivedColumns in
                XCTAssertEqual(receivedTable, table)
                XCTAssertEqual(receivedRequest, request)
                XCTAssertEqual(receivedColumns, columns)
                return "SELECT ..."
            }
        ))

        let sql = try await client.browseSQL(table: table, request: request, columns: columns)

        XCTAssertEqual(sql, "SELECT ...")
    }

    func testExplorerAdapterRoutesTypedCellUpdate() async throws {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let expected = ExplorerCellUpdate(
            targetColumn: "email",
            primaryKeyValues: [ExplorerPrimaryKeyValue(column: "id", value: "7")],
            newValue: "new@example.test"
        )
        let received = LockedValue<ExplorerCellUpdate>()
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
            updateCell: { receivedTable, sessionID, command in
                XCTAssertEqual(receivedTable, table)
                XCTAssertEqual(sessionID, "context-a")
                received.set(command)
            }
        ))

        try await client.updateCell(table: table, sessionID: "context-a", command: expected)

        XCTAssertEqual(received.value, expected)
    }

    func testProfileDraftNeverDescribesPassword() {
        let draft = ExplorerProfileDraft(password: "not-a-real-password")

        XCTAssertEqual(draft.description, "ExplorerProfileDraft(<redacted>)")
        XCTAssertFalse(draft.description.contains("not-a-real-password"))
    }

    func testEditingProfileKeepsSavedPasswordUnlessReplacementIsRequested() {
        let profile = ExplorerProfile(
            id: "profile-a",
            name: "Tunnel",
            host: "127.0.0.1",
            port: 3306,
            username: "",
            accessMode: .readOnly,
            tlsMode: .preferred
        )

        let draft = ExplorerProfileDraft(profile: profile)

        XCTAssertTrue(draft.password.isEmpty)
        XCTAssertFalse(draft.replaceSavedPassword)
    }

    func testEditingProfileCarriesForwardItsAccessModeForTheFormToDisplayAndChange() {
        let readOnlyProfile = ExplorerProfile(
            id: "profile-b",
            name: "Stage",
            host: "127.0.0.1",
            port: 3306,
            username: "reader",
            accessMode: .readOnly,
            tlsMode: .preferred
        )

        var draft = ExplorerProfileDraft(profile: readOnlyProfile)
        XCTAssertEqual(draft.accessMode, .readOnly)

        draft.accessMode = .readWrite
        XCTAssertEqual(draft.accessMode, .readWrite)
    }

    func testCatalogCacheStoresOneFullDatabaseCatalogPerProfile() {
        var cache = ExplorerCatalogCache()
        let expected = ExplorerCatalogResult(
            items: [ExplorerDatabase(profileID: "profile", name: "tenant_a")],
            hasMore: true
        )

        cache.insertDatabases(expected, profileID: "profile")

        XCTAssertEqual(cache.databases(for: "profile"), expected)
        XCTAssertNil(cache.databases(for: "other-profile"))
    }

    func testDatabaseSearchUsesOneFullCatalogThenFiltersLocallyUntilRefresh() {
        let profileID = "profile-a"
        let complete = ExplorerCatalogResult(
            items: [
                ExplorerDatabase(profileID: profileID, name: "tenant_alpha"),
                ExplorerDatabase(profileID: profileID, name: "TENANT_beta"),
                ExplorerDatabase(profileID: profileID, name: "system")
            ],
            hasMore: true
        )
        var cache = ExplorerCatalogCache()
        var ffiRequestCount = 0

        func search(_ query: String, refresh: Bool = false) -> ExplorerCatalogResult<ExplorerDatabase> {
            if !refresh, let cached = cache.databases(for: profileID) {
                return filteredDatabases(cached, query: normalizedCatalogQueryForTest(query))
            }
            ffiRequestCount += 1
            cache.insertDatabases(complete, profileID: profileID)
            return filteredDatabases(complete, query: normalizedCatalogQueryForTest(query))
        }

        XCTAssertEqual(search("tenant").items.map(\.name), ["tenant_alpha", "TENANT_beta"])
        XCTAssertEqual(ffiRequestCount, 1)
        XCTAssertEqual(search(" BETA ").items.map(\.name), ["TENANT_beta"])
        XCTAssertEqual(search("system").items.map(\.name), ["system"])
        XCTAssertEqual(search("").items.count, 3)
        XCTAssertEqual(ffiRequestCount, 1, "new tabs and phrases reuse the same profile catalog")
        XCTAssertTrue(search("no-match").hasMore, "the server cap remains truthful after local filtering")

        XCTAssertEqual(search("alpha", refresh: true).items.map(\.name), ["tenant_alpha"])
        XCTAssertEqual(ffiRequestCount, 2, "refresh replaces the full profile catalog with exactly one request")
    }

    func testFilteredDatabasesSupportsTokenQueriesAndPrefixRanking() {
        let profileID = "profile-search"
        let catalog = ExplorerCatalogResult(
            items: [
                ExplorerDatabase(profileID: profileID, name: "tenant_north_multitenant"),
                ExplorerDatabase(profileID: profileID, name: "north_multitenant"),
                ExplorerDatabase(profileID: profileID, name: "multitenant_prod"),
                ExplorerDatabase(profileID: profileID, name: "system")
            ],
            hasMore: false
        )

        XCTAssertEqual(
            filteredDatabases(catalog, query: normalizedCatalogQueryForTest("nor mul")).items.map(\.name),
            ["north_multitenant", "tenant_north_multitenant"]
        )
        XCTAssertEqual(
            filteredDatabases(catalog, query: normalizedCatalogQueryForTest("multi")).items.map(\.name),
            ["multitenant_prod", "north_multitenant", "tenant_north_multitenant"]
        )
        XCTAssertEqual(filteredDatabases(catalog, query: normalizedCatalogQueryForTest("mul nor")).items.count, 0)
    }

    func testDatabaseCatalogsAreProfileScopedAndProfileInvalidationKeepsOthers() {
        let first = ExplorerCatalogResult(
            items: [ExplorerDatabase(profileID: "first", name: "tenant_a")],
            hasMore: false
        )
        let second = ExplorerCatalogResult(
            items: [ExplorerDatabase(profileID: "second", name: "tenant_b")],
            hasMore: false
        )
        var cache = ExplorerCatalogCache()
        cache.insertDatabases(first, profileID: "first")
        cache.insertDatabases(second, profileID: "second")
        cache.insertTables(
            .init(items: [ExplorerTable(database: first.items[0], name: "users")], hasMore: false),
            database: first.items[0]
        )
        cache.insertTables(
            .init(items: [ExplorerTable(database: second.items[0], name: "users")], hasMore: false),
            database: second.items[0]
        )

        cache.removeAll(forProfileID: "first")

        XCTAssertNil(cache.databases(for: "first"))
        XCTAssertNil(cache.tables(for: first.items[0]))
        XCTAssertEqual(cache.databases(for: "second"), second)
        XCTAssertNotNil(cache.tables(for: second.items[0]))
    }

    func testCatalogCacheEvictsLeastRecentlyUsedEntryAtSharedByteLimit() {
        let first = ExplorerCatalogResult(
            items: [ExplorerDatabase(profileID: "profile", name: String(repeating: "a", count: 512))],
            hasMore: false
        )
        let second = ExplorerCatalogResult(
            items: [ExplorerTable(
                database: ExplorerDatabase(profileID: "profile", name: "database"),
                name: String(repeating: "b", count: 512)
            )],
            hasMore: true
        )
        let third = ExplorerCatalogResult(
            items: [ExplorerDatabase(profileID: "profile", name: String(repeating: "c", count: 512))],
            hasMore: false
        )

        var measuringCache = ExplorerCatalogCache(maximumBytes: .max)
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        measuringCache.insertDatabases(first, profileID: "profile")
        measuringCache.insertTables(second, database: database)
        let twoEntryBytes = measuringCache.byteCount

        var cache = ExplorerCatalogCache(maximumBytes: twoEntryBytes)
        cache.insertDatabases(first, profileID: "profile")
        cache.insertTables(second, database: database)
        _ = cache.databases(for: "profile")

        cache.insertDatabases(third, profileID: "other-profile")

        XCTAssertNotNil(cache.databases(for: "profile"))
        XCTAssertNil(cache.tables(for: database))
        XCTAssertNotNil(cache.databases(for: "other-profile"))
        XCTAssertLessThanOrEqual(cache.byteCount, twoEntryBytes)
    }

    func testConcurrentExecutorDoesNotSerializeIndependentOperations() async throws {
        let executor = GeneratedExplorerConcurrentExecutor<Int> { 1 }
        let startedAt = DispatchTime.now().uptimeNanoseconds

        try await withThrowingTaskGroup(of: Void.self) { group in
            for _ in 0 ..< 2 {
                group.addTask {
                    _ = try await executor.run { _ in
                        Thread.sleep(forTimeInterval: 0.15)
                        return ()
                    }
                }
            }
            try await group.waitForAll()
        }

        let elapsedMilliseconds = Int(
            (DispatchTime.now().uptimeNanoseconds &- startedAt) / 1_000_000
        )
        // Serial execution would be approximately 300 ms. The deliberately
        // roomy bound avoids scheduler flakes while proving it is not queued.
        XCTAssertLessThan(elapsedMilliseconds, 260)
    }

    private func normalizedCatalogQueryForTest(_ query: String) -> String {
        query.trimmingCharacters(in: .whitespacesAndNewlines).precomposedStringWithCanonicalMapping
    }
}

private final class LockedValue<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: Value?

    func set(_ value: Value) { lock.withLock { storage = value } }
    var value: Value? { lock.withLock { storage } }
}
