import Foundation
import OSLog
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

/// Production seam for the generated UniFFI explorer object.
///
/// UI and view models depend only on ``ExplorerClient``. The generated Rust
/// record/object spellings belong in this one adapter, which also makes the
/// complete explorer surface straightforward to fake in tests.
public struct GeneratedExplorerClient: ExplorerClient {
    public struct Operations: Sendable {
        public let profiles: @Sendable () async throws -> [ExplorerProfile]
        public let save: @Sendable (ExplorerProfileDraft) async throws -> ExplorerProfile
        public let delete: @Sendable (String) async throws -> Void
        public let test: @Sendable (ExplorerProfileDraft) async throws -> Void
        public let searchDatabases: @Sendable (String, String, Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase>
        public let cachedDatabases: @Sendable (String, String) -> ExplorerCatalogResult<ExplorerDatabase>?
        public let resolveDatabase: @Sendable (String, String) async throws -> ExplorerDatabase?
        public let recentDatabases: @Sendable (String) async throws -> [String]
        public let recordRecentDatabase: @Sendable (String, String) async throws -> Void
        public let tables: @Sendable (ExplorerDatabase, Bool) async throws -> ExplorerCatalogResult<ExplorerTable>
        public let browse: @Sendable (ExplorerTable, ExplorerTableBrowseRequest, Bool) async throws -> ExplorerTableSnapshot

        public init(
            profiles: @escaping @Sendable () async throws -> [ExplorerProfile],
            save: @escaping @Sendable (ExplorerProfileDraft) async throws -> ExplorerProfile,
            delete: @escaping @Sendable (String) async throws -> Void,
            test: @escaping @Sendable (ExplorerProfileDraft) async throws -> Void,
            searchDatabases: @escaping @Sendable (String, String, Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase>,
            cachedDatabases: @escaping @Sendable (String, String) -> ExplorerCatalogResult<ExplorerDatabase>? = { _, _ in nil },
            resolveDatabase: @escaping @Sendable (String, String) async throws -> ExplorerDatabase?,
            recentDatabases: @escaping @Sendable (String) async throws -> [String] = { _ in [] },
            recordRecentDatabase: @escaping @Sendable (String, String) async throws -> Void = { _, _ in },
            tables: @escaping @Sendable (ExplorerDatabase, Bool) async throws -> ExplorerCatalogResult<ExplorerTable>,
            browse: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest, Bool) async throws -> ExplorerTableSnapshot
        ) {
            self.profiles = profiles
            self.save = save
            self.delete = delete
            self.test = test
            self.searchDatabases = searchDatabases
            self.cachedDatabases = cachedDatabases
            self.resolveDatabase = resolveDatabase
            self.recentDatabases = recentDatabases
            self.recordRecentDatabase = recordRecentDatabase
            self.tables = tables
            self.browse = browse
        }
    }

    private let operations: Operations

    public init(operations: Operations) {
        self.operations = operations
    }

    public func profiles() async throws -> [ExplorerProfile] { try await operations.profiles() }
    public func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { try await operations.save(profile) }
    public func delete(profileID: String) async throws { try await operations.delete(profileID) }
    public func test(profile: ExplorerProfileDraft) async throws { try await operations.test(profile) }

    public func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        try await operations.searchDatabases(profileID, query, refresh)
    }

    public func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        operations.cachedDatabases(profileID, query)
    }

    public func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        try await operations.resolveDatabase(profileID, database)
    }

    public func recentDatabases(profileID: String) async throws -> [String] {
        try await operations.recentDatabases(profileID)
    }

    public func recordRecentDatabase(profileID: String, database: String) async throws {
        try await operations.recordRecentDatabase(profileID, database)
    }

    public func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        try await operations.tables(database, refresh)
    }

    public func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        try await operations.browse(table, request, refresh)
    }
}

public extension GeneratedExplorerClient {
    /// The live adapter opens one application-support-backed Rust engine.
    static var live: Self {
#if canImport(my_dbms_ffi)
        let holder = GeneratedExplorerEngineHolder()
        return Self(operations: .init(
            profiles: {
                try await holder.run { engine in
                    try engine.listProfiles().map(explorerProfile)
                }
            },
            save: { draft in
                let saved = try await holder.run { engine in
                    let record = try engine.saveProfile(input: connectionProfileInput(draft))
                    return explorerProfile(record)
                }
                // A profile update affects only its own endpoint, privileges,
                // and metadata. Keep unrelated active connections warm.
                holder.invalidateCaches(forProfileID: saved.id)
                return saved
            },
            delete: { profileID in
                _ = try await holder.run { engine in try engine.deleteProfile(profileId: profileID) }
                holder.invalidateCaches(forProfileID: profileID)
            },
            test: { draft in
                let input = connectionProfileInput(draft)
                if draft.replaceSavedPassword {
                    _ = try await Task.detached { try testDraftConnection(input: input) }.value
                } else {
                    _ = try await holder.run { engine in try engine.testConnection(input: input) }
                }
            },
            searchDatabases: { profileID, query, refresh in
                try await holder.databases(profileID: profileID, query: query, refresh: refresh)
            },
            cachedDatabases: { profileID, query in
                holder.cachedDatabases(profileID: profileID, query: query)
            },
            resolveDatabase: { profileID, database in
                try await holder.resolveDatabase(profileID: profileID, database: database)
            },
            recentDatabases: { profileID in
                try await holder.run { engine in try engine.recentDatabases(profileId: profileID) }
            },
            recordRecentDatabase: { profileID, database in
                _ = try await holder.run { engine in
                    try engine.recordRecentDatabase(profileId: profileID, database: database)
                }
            },
            tables: { database, refresh in
                try await holder.tables(database: database, refresh: refresh)
            },
            browse: { table, request, refresh in
                try await holder.browse(
                    table: table,
                    request: request,
                    refresh: refresh
                )
            }
        ))
#else
        Self(operations: .unavailable)
#endif
    }
}

#if canImport(my_dbms_ffi)
/// Lazily initializes one generated engine without turning it into an
/// operation queue. The engine owns its Rust-side synchronization; Swift only
/// serializes the tiny initialization critical section.
final class GeneratedExplorerConcurrentExecutor<Engine: Sendable>: @unchecked Sendable {
    private let makeEngine: @Sendable () throws -> Engine
    private let lock = NSLock()
    private var engine: Engine?

    init(makeEngine: @escaping @Sendable () throws -> Engine) {
        self.makeEngine = makeEngine
    }

    func run<T: Sendable>(
        _ operation: @escaping @Sendable (Engine) throws -> T
    ) async throws -> T {
        try await Task.detached {
            let engine = try self.initializedEngine()
            return try operation(engine)
        }.value
    }

    private func initializedEngine() throws -> Engine {
        try lock.withLock {
            if engine == nil {
                engine = try makeEngine()
            }
            guard let engine else {
                preconditionFailure("Engine factory returned without an engine")
            }
            return engine
        }
    }
}

final class GeneratedExplorerEngineHolder: @unchecked Sendable {
    private struct InFlightDatabaseCatalog: @unchecked Sendable {
        let token: UUID
        let task: Task<ExplorerCatalogResult<ExplorerDatabase>, Error>
    }

    private let executor: GeneratedExplorerConcurrentExecutor<ExplorerEngine>
    private let lock = NSLock()
    private var catalogCache = ExplorerCatalogCache()
    private var tablePageCache = ExplorerTablePageCache()
    private var inFlightDatabaseCatalogs: [String: InFlightDatabaseCatalog] = [:]
    /// Incrementing this prevents an older in-flight request from restoring a
    /// catalog/page after a profile mutation has invalidated it.
    private var cacheGeneration: UInt64 = 0

    init() {
        let resolvedStatePath: Result<String, ExplorerClientError>
        do {
            let directory = try FileManager.default.url(
                for: .applicationSupportDirectory,
                in: .userDomainMask,
                appropriateFor: nil,
                create: true
            ).appendingPathComponent("MyDBMS", isDirectory: true)
            try FileManager.default.createDirectory(
                at: directory,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            try FileManager.default.setAttributes(
                [.posixPermissions: 0o700],
                ofItemAtPath: directory.path
            )
            resolvedStatePath = .success(directory.appendingPathComponent("state.sqlite").path)
        } catch {
            resolvedStatePath = .failure(.operation(message: "The local application state directory could not be prepared."))
        }
        executor = GeneratedExplorerConcurrentExecutor {
            do {
                return try ExplorerEngine.open(statePath: resolvedStatePath.get())
            } catch {
                throw ExplorerClientError.operation(
                    message: "The local application state could not be opened."
                )
            }
        }
    }

    func run<T: Sendable>(
        _ operation: @escaping @Sendable (ExplorerEngine) throws -> T
    ) async throws -> T {
        // The executor locks only one-time engine construction. Holding this
        // lock around the synchronous UniFFI call used to serialize every
        // network operation, including a user's newer table selection behind
        // an older request.
        try await executor.run(operation)
    }

    func databases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        let normalizedQuery = normalizedCatalogQuery(query)
        let cached = lock.withLock {
            refresh ? nil : catalogCache.databases(for: profileID)
        }
        if let cached {
            let result = filteredDatabases(cached, query: normalizedQuery)
            recordCacheMetrics(kind: .catalog, action: .hit, hit: true, evictions: 0)
            return result
        }
        let generation = lock.withLock { cacheGeneration }
        // Fetch the complete bounded catalog once. Search is intentionally
        // local thereafter, including when another context tab uses the same
        // profile. The in-flight task also coalesces simultaneous first-use
        // requests from the connection row, chooser sheet, and another tab.
        // The FFI's 5,000-item cap remains visible via `hasMore`.
        let catalog = try await loadDatabaseCatalog(profileID: profileID)
        let mutation: ExplorerCatalogCache.Mutation? = lock.withLock {
            guard cacheGeneration == generation else { return nil }
            return catalogCache.insertDatabases(catalog, profileID: profileID)
        }
        recordCacheMetrics(
            kind: .catalog,
            action: refresh ? .refresh : .miss,
            hit: false,
            evictions: mutation?.evictedEntryCount ?? 0
        )
        return filteredDatabases(catalog, query: normalizedQuery)
    }

    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        let normalizedQuery = normalizedCatalogQuery(query)
        guard let cached = lock.withLock({ catalogCache.databases(for: profileID) }) else {
            return nil
        }
        let result = filteredDatabases(cached, query: normalizedQuery)
        recordCacheMetrics(kind: .catalog, action: .hit, hit: true, evictions: 0)
        return result
    }

    private func loadDatabaseCatalog(
        profileID: String
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        let entry: InFlightDatabaseCatalog = lock.withLock {
            if let existing = inFlightDatabaseCatalogs[profileID] {
                return existing
            }
            let token = UUID()
            let task = Task.detached { [weak self] () throws -> ExplorerCatalogResult<ExplorerDatabase> in
                guard let self else {
                    throw ExplorerClientError.operation(message: "The explorer engine is unavailable.")
                }
                return try await self.run { engine in
                    let result = try engine.searchDatabaseCatalog(profileId: profileID, search: nil)
                    return ExplorerCatalogResult(
                        items: result.databases.map { ExplorerDatabase(profileID: profileID, name: $0) },
                        hasMore: result.hasMore
                    )
                }
            }
            let created = InFlightDatabaseCatalog(token: token, task: task)
            inFlightDatabaseCatalogs[profileID] = created
            return created
        }

        defer {
            lock.withLock {
                guard inFlightDatabaseCatalogs[profileID]?.token == entry.token else { return }
                inFlightDatabaseCatalogs.removeValue(forKey: profileID)
            }
        }
        return try await entry.task.value
    }

    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        let normalizedDatabase = database.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !normalizedDatabase.isEmpty else { return nil }
        if let catalog = lock.withLock({ catalogCache.databases(for: profileID) }) {
            recordCacheMetrics(kind: .catalog, action: .hit, hit: true, evictions: 0)
            if let match = catalog.items.first(where: { $0.name == normalizedDatabase }) {
                return match
            }
            // The untruncated local catalog is authoritative. Avoid a second
            // exact FFI lookup for an absent default database.
            if !catalog.hasMore { return nil }
        }
        return try await run { engine in
            try engine.resolveDatabase(profileId: profileID, database: normalizedDatabase)
                .map { ExplorerDatabase(profileID: profileID, name: $0) }
        }
    }

    func tables(
        database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        let cached = lock.withLock {
            refresh ? nil : catalogCache.tables(for: database)
        }
        if let cached {
            recordCacheMetrics(kind: .catalog, action: .hit, hit: true, evictions: 0)
            return cached
        }
        let generation = lock.withLock { cacheGeneration }
        let catalog = try await run { engine in
            let result = try engine.tableCatalog(profileId: database.profileID, database: database.name)
            return ExplorerCatalogResult(
                items: result.tables.map { ExplorerTable(database: database, name: $0) },
                hasMore: result.hasMore
            )
        }
        let mutation: ExplorerCatalogCache.Mutation? = lock.withLock {
            guard cacheGeneration == generation else { return nil }
            return catalogCache.insertTables(catalog, database: database)
        }
        recordCacheMetrics(
            kind: .catalog,
            action: refresh ? .refresh : .miss,
            hit: false,
            evictions: mutation?.evictedEntryCount ?? 0
        )
        return catalog
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        let trace = UUID().uuidString
        let startedAt = DispatchTime.now().uptimeNanoseconds
        let key = ExplorerTablePageCache.Key(table: table, request: request)
        if !refresh, let cached = lock.withLock({ tablePageCache.value(for: key) }) {
            recordCacheMetrics(kind: .page, action: .hit, hit: true, evictions: 0)
            TableLoadLogger.recordSuccess(
                trace: trace,
                cacheHit: true,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                connectionMilliseconds: 0,
                metadataMilliseconds: 0,
                queryMilliseconds: 0,
                poolReused: true,
                rowCount: cached.rows.count,
                columnCount: cached.columns.count
            )
            return cached
        }
        let generation = lock.withLock { cacheGeneration }

        do {
            // `browsePage` is deliberately the sole FFI/database call for a
            // table page. Column metadata arrives with its bounded page.
            let result = try await run { engine in
                try engine.browsePage(
                    profileId: table.database.profileID,
                    database: table.database.name,
                    table: table.name,
                    input: tableBrowseInput(request)
                )
            }
            let snapshot = ExplorerTableSnapshot(
                table: table,
                columns: result.columns.map(explorerColumn),
                rows: result.rows.map { $0.map { $0 ?? "NULL" } },
                offset: Int(result.offset),
                hasMore: result.hasMore
            )
            let mutation: ExplorerTablePageCache.Mutation? = lock.withLock {
                guard cacheGeneration == generation else { return nil }
                return tablePageCache.insert(snapshot, for: key)
            }
            recordCacheMetrics(
                kind: .page,
                action: refresh ? .refresh : .miss,
                hit: false,
                evictions: mutation?.evictedEntryCount ?? 0
            )
            TableLoadLogger.recordSuccess(
                trace: trace,
                cacheHit: false,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                connectionMilliseconds: Int(result.connectionAcquireMs),
                metadataMilliseconds: Int(result.metadataMs),
                queryMilliseconds: Int(result.queryDecodeMs),
                poolReused: result.poolReused,
                rowCount: Int(result.rowCount),
                columnCount: Int(result.columnCount)
            )
            return snapshot
        } catch {
            TableLoadLogger.recordFailure(
                trace: trace,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                error: error
            )
            throw error
        }
    }

    func invalidateCaches(forProfileID profileID: String) {
        lock.withLock {
            // Saving or deleting this profile can change its credentials,
            // endpoint, and privileges. Other profiles stay warm.
            cacheGeneration &+= 1
            catalogCache.removeAll(forProfileID: profileID)
            tablePageCache.removeAll(forProfileID: profileID)
        }
        recordCacheMetrics(kind: .catalog, action: .invalidate, hit: false, evictions: 0)
    }

    private func recordCacheMetrics(
        kind: ExplorerCacheLogKind,
        action: ExplorerCacheLogAction,
        hit: Bool,
        evictions: Int
    ) {
        let metrics = lock.withLock {
            ExplorerCacheMetrics(
                catalogBytes: catalogCache.byteCount,
                catalogEntries: catalogCache.count,
                catalogLimit: ExplorerCatalogCache.defaultMaximumBytes,
                pageBytes: tablePageCache.byteCount,
                pageEntries: tablePageCache.count,
                pageLimit: ExplorerTablePageCache.defaultMaximumBytes
            )
        }
        ExplorerCacheLogger.record(kind: kind, action: action, hit: hit, evictions: evictions, metrics: metrics)
    }

}

private func normalizedCatalogQuery(_ query: String) -> String {
    query
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .precomposedStringWithCanonicalMapping
}

func filteredDatabases(
    _ catalog: ExplorerCatalogResult<ExplorerDatabase>,
    query: String
) -> ExplorerCatalogResult<ExplorerDatabase> {
    guard !query.isEmpty else { return catalog }
    return ExplorerCatalogResult(
        items: catalog.items.filter { $0.name.localizedCaseInsensitiveContains(query) },
        // The original FFI cap describes the full catalog, not this local
        // filtered slice. It remains true so the UI never claims exhaustive
        // metadata when the server reported more than 5,000 databases.
        hasMore: catalog.hasMore
    )
}

private enum ExplorerCacheLogKind: String {
    case catalog
    case page
}

private enum ExplorerCacheLogAction: String {
    case hit
    case miss
    case refresh
    case invalidate
}

private struct ExplorerCacheMetrics {
    let catalogBytes: Int
    let catalogEntries: Int
    let catalogLimit: Int
    let pageBytes: Int
    let pageEntries: Int
    let pageLimit: Int

    var totalBytes: Int { catalogBytes + pageBytes }
    var totalEntries: Int { catalogEntries + pageEntries }
    var totalLimit: Int { catalogLimit + pageLimit }
}

/// Structured cache telemetry deliberately omits profile IDs, database/table
/// names, queries, and row values. It is useful for diagnosing memory and
/// reload behaviour without exposing connection or customer data.
private enum ExplorerCacheLogger {
    private static let logger = Logger(subsystem: "dev.mydbms.prototype", category: "explorer-cache")

    static func record(
        kind: ExplorerCacheLogKind,
        action: ExplorerCacheLogAction,
        hit: Bool,
        evictions: Int,
        metrics: ExplorerCacheMetrics
    ) {
        logger.debug("event=explorer_cache cache=\(kind.rawValue, privacy: .public) action=\(action.rawValue, privacy: .public) hit=\(hit, privacy: .public) evictions=\(evictions, privacy: .public) catalog_bytes=\(metrics.catalogBytes, privacy: .public) catalog_entries=\(metrics.catalogEntries, privacy: .public) catalog_limit=\(metrics.catalogLimit, privacy: .public) page_bytes=\(metrics.pageBytes, privacy: .public) page_entries=\(metrics.pageEntries, privacy: .public) page_limit=\(metrics.pageLimit, privacy: .public) total_bytes=\(metrics.totalBytes, privacy: .public) total_entries=\(metrics.totalEntries, privacy: .public) total_limit=\(metrics.totalLimit, privacy: .public)")
    }
}

private func elapsedMilliseconds(since startedAt: UInt64) -> Int {
    Int((DispatchTime.now().uptimeNanoseconds &- startedAt) / 1_000_000)
}

private enum TableLoadLogger {
    private static let logger = Logger(subsystem: "dev.mydbms.prototype", category: "table-load")
    private static let forcePerformanceLogs = ProcessInfo.processInfo.environment["MYDBMS_PERFORMANCE_LOG"] == "1"

    static func recordSuccess(
        trace: String,
        cacheHit: Bool,
        totalMilliseconds: Int,
        connectionMilliseconds: Int,
        metadataMilliseconds: Int,
        queryMilliseconds: Int,
        poolReused: Bool,
        rowCount: Int,
        columnCount: Int
    ) {
        if forcePerformanceLogs {
            logger.info("event=table_load trace=\(trace, privacy: .public) cache_hit=\(cacheHit, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) connection_ms=\(connectionMilliseconds, privacy: .public) metadata_ms=\(metadataMilliseconds, privacy: .public) query_ms=\(queryMilliseconds, privacy: .public) pool_reused=\(poolReused, privacy: .public) rows=\(rowCount, privacy: .public) columns=\(columnCount, privacy: .public)")
        } else {
            logger.debug("event=table_load trace=\(trace, privacy: .public) cache_hit=\(cacheHit, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) connection_ms=\(connectionMilliseconds, privacy: .public) metadata_ms=\(metadataMilliseconds, privacy: .public) query_ms=\(queryMilliseconds, privacy: .public) pool_reused=\(poolReused, privacy: .public) rows=\(rowCount, privacy: .public) columns=\(columnCount, privacy: .public)")
        }
    }

    static func recordFailure(trace: String, totalMilliseconds: Int, error: Error) {
        let errorClass: String
        switch error as? ExplorerClientError {
        case .validation?: errorClass = "validation"
        case .connection?: errorClass = "connection"
        case .operation?: errorClass = "operation"
        case .bindingsUnavailable?: errorClass = "bindings_unavailable"
        case nil: errorClass = "unexpected"
        }
        if forcePerformanceLogs {
            logger.info("event=table_load_failed trace=\(trace, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) error_class=\(errorClass, privacy: .public)")
        } else {
            logger.debug("event=table_load_failed trace=\(trace, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) error_class=\(errorClass, privacy: .public)")
        }
    }
}

private func connectionProfileInput(_ draft: ExplorerProfileDraft) -> ConnectionProfileInput {
    ConnectionProfileInput(
        id: draft.id ?? UUID().uuidString,
        name: draft.name,
        host: draft.host,
        port: UInt16(draft.port) ?? 0,
        username: draft.username,
        password: draft.password,
        replaceSavedPassword: draft.replaceSavedPassword,
        accessMode: profileAccessMode(draft.accessMode),
        tlsMode: profileTLSMode(draft.tlsMode),
        defaultDatabase: draft.defaultDatabase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : draft.defaultDatabase,
        folder: draft.folder.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : draft.folder
    )
}

private func explorerProfile(_ record: ConnectionProfileRecord) -> ExplorerProfile {
    ExplorerProfile(
        id: record.id,
        name: record.name,
        host: record.host,
        port: Int(record.port),
        username: record.username,
        accessMode: explorerAccessMode(record.accessMode),
        tlsMode: explorerTLSMode(record.tlsMode),
        defaultDatabase: record.defaultDatabase,
        folder: record.folder
    )
}

private func explorerColumn(_ record: TableColumnRecord) -> ExplorerColumn {
    ExplorerColumn(
        name: record.name,
        type: record.dataType,
        isNullable: record.nullable,
        isPrimaryKey: record.columnKey == "PRI"
    )
}

private func tableBrowseInput(_ request: ExplorerTableBrowseRequest) -> TableBrowseInput {
    TableBrowseInput(
        offset: UInt64(request.offset),
        pageSize: browsePageSize(request.pageSize),
        sort: request.sort.map {
            TableSortInput(column: $0.column, direction: tableSortDirection($0.direction))
        },
        filters: request.filters.map {
            TableFilterInput(
                column: $0.column,
                operator: tableFilterOperator($0.operator),
                value: $0.operator.requiresValue ? $0.value : nil
            )
        },
        defaultSort: nil
    )
}

private func browsePageSize(_ value: ExplorerBrowsePageSize) -> BrowsePageSize {
    switch value {
    case .twentyFive: .twentyFive
    case .fifty: .fifty
    case .oneHundred: .oneHundred
    case .twoHundred: .twoHundred
    }
}

private func tableSortDirection(_ value: ExplorerTableSortDirection) -> TableSortDirection {
    switch value {
    case .ascending: .ascending
    case .descending: .descending
    }
}

private func tableFilterOperator(_ value: ExplorerTableFilterOperator) -> TableFilterOperator {
    switch value {
    case .contains: .contains
    case .equal: .equal
    case .notEqual: .notEqual
    case .greaterThan: .greaterThan
    case .greaterOrEqual: .greaterOrEqual
    case .lessThan: .lessThan
    case .lessOrEqual: .lessOrEqual
    case .isNull: .isNull
    case .isNotNull: .isNotNull
    }
}

private func profileAccessMode(_ value: ExplorerAccessMode) -> ProfileAccessMode {
    switch value {
    case .readOnly: .readOnly
    case .readWrite: .readWrite
    }
}

private func explorerAccessMode(_ value: ProfileAccessMode) -> ExplorerAccessMode {
    switch value {
    case .readOnly: .readOnly
    case .readWrite: .readWrite
    }
}

private func profileTLSMode(_ value: ExplorerTLSMode) -> ProfileTlsMode {
    switch value {
    case .preferred: .preferred
    case .required: .required
    case .disabled: .disabled
    }
}

private func explorerTLSMode(_ value: ProfileTlsMode) -> ExplorerTLSMode {
    switch value {
    case .preferred: .preferred
    case .required: .required
    case .disabled: .disabled
    }
}
#endif

private extension GeneratedExplorerClient.Operations {
    static let unavailable = Self(
        profiles: { throw ExplorerClientError.bindingsUnavailable },
        save: { _ in throw ExplorerClientError.bindingsUnavailable },
        delete: { _ in throw ExplorerClientError.bindingsUnavailable },
        test: { _ in throw ExplorerClientError.bindingsUnavailable },
        searchDatabases: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        resolveDatabase: { _, _ in throw ExplorerClientError.bindingsUnavailable },
        tables: { _, _ in throw ExplorerClientError.bindingsUnavailable },
        browse: { _, _, _ in throw ExplorerClientError.bindingsUnavailable }
    )
}
