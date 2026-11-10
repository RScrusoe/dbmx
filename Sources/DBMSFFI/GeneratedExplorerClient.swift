import DBMSDomain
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
        public let cachedTables: @Sendable (ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>?
        public let resolveDatabase: @Sendable (String, String) async throws -> ExplorerDatabase?
        public let recentDatabases: @Sendable (String) async throws -> [String]
        public let recordRecentDatabase: @Sendable (String, String) async throws -> Void
        public let recentQuickConnects: @Sendable () async throws -> [ExplorerRecentQuickConnect]
        public let recordRecentQuickConnect: @Sendable (String, String, String) async throws -> Void
        public let recentVisitedTables: @Sendable () async throws -> [ExplorerRecentVisitedTable]
        public let recordRecentVisitedTable: @Sendable (String, String, String) async throws -> Void
        public let tables: @Sendable (ExplorerDatabase, Bool) async throws -> ExplorerCatalogResult<ExplorerTable>
        public let browse: @Sendable (ExplorerTable, ExplorerTableBrowseRequest, Bool) async throws -> ExplorerTableSnapshot
        public let browseSQL: @Sendable (ExplorerTable, ExplorerTableBrowseRequest, [ExplorerColumn]) async throws -> String
        public let rowCount: @Sendable (ExplorerTable, ExplorerTableBrowseRequest) async throws -> ExplorerRowCount
        public let estimateRowCount: @Sendable (ExplorerTable, ExplorerTableBrowseRequest) async throws -> ExplorerRowCount
        public let browseInSession: @Sendable (ExplorerTable, ExplorerTableBrowseRequest, String, Bool) async throws -> ExplorerTableSnapshot
        public let restoreTableSession: @Sendable (String, ExplorerTable) async throws -> ExplorerTableSessionState?
        public let probeTableSession: @Sendable (String, ExplorerTable, ExplorerTableBrowseRequest) async throws -> UInt64?
        public let clearTableSession: @Sendable (String) async throws -> Void
        public let updateCell: @Sendable (ExplorerTable, String, ExplorerCellUpdate) async throws -> Void
        public let readCell: @Sendable (ExplorerTable, String, String, [ExplorerPrimaryKeyValue]) async throws -> String?
        public let deleteRows: @Sendable (ExplorerTable, String, ExplorerRowDelete) async throws -> UInt64
        /// Exact-SQL previews rendered by Rust from the same plan the write
        /// executes. Assigned after init so existing fakes need no changes.
        public var previewCellUpdate: @Sendable (ExplorerTable, String, ExplorerCellUpdate) async throws -> String = { _, _, _ in
            throw ExplorerClientError.bindingsUnavailable
        }
        public var previewRowDelete: @Sendable (ExplorerTable, String, ExplorerRowDelete) async throws -> [String] = { _, _, _ in
            throw ExplorerClientError.bindingsUnavailable
        }
        /// Complete-table export paging, whole values only. Assigned after init
        /// so existing fakes need no changes; the default refuses rather than
        /// silently falling back to the truncating browse page.
        public var exportPage: @Sendable (ExplorerTable, ExplorerTableExportRequest) async throws -> ExplorerTableExportPage = { _, _ in
            throw ExplorerClientError.bindingsUnavailable
        }
        public let overview: @Sendable (ExplorerTable) async throws -> ExplorerTableOverview
        public let createTableSQL: @Sendable (ExplorerTable) async throws -> String
        public let executeQuery: @Sendable (String, String, String, Int) async throws -> ExplorerTableSnapshot
        public let completeSQL: @Sendable (String, String, String, Int, String?) async throws -> [ExplorerSQLCompletion]
        public let readAppSetting: @Sendable (String) async throws -> String?
        public let writeAppSetting: @Sendable (String, String) async throws -> Void
        public let readConnectTimeoutSeconds: @Sendable () async throws -> Int?
        public let writeConnectTimeoutSeconds: @Sendable (Int) async throws -> Void
        public let readQueryTimeoutSeconds: @Sendable () async throws -> Int?
        public let writeQueryTimeoutSeconds: @Sendable (Int) async throws -> Void
        public let readTableBrowsePreference: @Sendable (String, String, String) async throws -> ExplorerTableBrowsePreference?
        public let saveTableBrowsePreference: @Sendable (String, String, String, ExplorerTableBrowsePreference) async throws -> Void
        public let recordSessionRestoreSummary: @Sendable (Int, Int) async throws -> Void
        public let cleanupUsageEvents: @Sendable () async throws -> UsageCleanupResult

        public init(
            profiles: @escaping @Sendable () async throws -> [ExplorerProfile],
            save: @escaping @Sendable (ExplorerProfileDraft) async throws -> ExplorerProfile,
            delete: @escaping @Sendable (String) async throws -> Void,
            test: @escaping @Sendable (ExplorerProfileDraft) async throws -> Void,
            searchDatabases: @escaping @Sendable (String, String, Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase>,
            cachedDatabases: @escaping @Sendable (String, String) -> ExplorerCatalogResult<ExplorerDatabase>? = { _, _ in nil },
            cachedTables: @escaping @Sendable (ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? = { _ in nil },
            resolveDatabase: @escaping @Sendable (String, String) async throws -> ExplorerDatabase?,
            recentDatabases: @escaping @Sendable (String) async throws -> [String] = { _ in [] },
            recordRecentDatabase: @escaping @Sendable (String, String) async throws -> Void = { _, _ in },
            recentQuickConnects: @escaping @Sendable () async throws -> [ExplorerRecentQuickConnect] = { [] },
            recordRecentQuickConnect: @escaping @Sendable (String, String, String) async throws -> Void = { _, _, _ in },
            recentVisitedTables: @escaping @Sendable () async throws -> [ExplorerRecentVisitedTable] = { [] },
            recordRecentVisitedTable: @escaping @Sendable (String, String, String) async throws -> Void = { _, _, _ in },
            tables: @escaping @Sendable (ExplorerDatabase, Bool) async throws -> ExplorerCatalogResult<ExplorerTable>,
            browse: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest, Bool) async throws -> ExplorerTableSnapshot,
            browseSQL: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest, [ExplorerColumn]) async throws -> String = { _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            rowCount: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest) async throws -> ExplorerRowCount = { _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            estimateRowCount: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest) async throws -> ExplorerRowCount = { _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            browseInSession: @escaping @Sendable (ExplorerTable, ExplorerTableBrowseRequest, String, Bool) async throws -> ExplorerTableSnapshot = { _, _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            restoreTableSession: @escaping @Sendable (String, ExplorerTable) async throws -> ExplorerTableSessionState? = { _, _ in nil },
            probeTableSession: @escaping @Sendable (String, ExplorerTable, ExplorerTableBrowseRequest) async throws -> UInt64? = { _, _, _ in nil },
            clearTableSession: @escaping @Sendable (String) async throws -> Void = { _ in },
            updateCell: @escaping @Sendable (ExplorerTable, String, ExplorerCellUpdate) async throws -> Void = { _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            readCell: @escaping @Sendable (ExplorerTable, String, String, [ExplorerPrimaryKeyValue]) async throws -> String? = { _, _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            deleteRows: @escaping @Sendable (ExplorerTable, String, ExplorerRowDelete) async throws -> UInt64 = { _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            overview: @escaping @Sendable (ExplorerTable) async throws -> ExplorerTableOverview = { _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            createTableSQL: @escaping @Sendable (ExplorerTable) async throws -> String = { _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            executeQuery: @escaping @Sendable (String, String, String, Int) async throws -> ExplorerTableSnapshot = { _, _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            completeSQL: @escaping @Sendable (String, String, String, Int, String?) async throws -> [ExplorerSQLCompletion] = { _, _, _, _, _ in
                throw ExplorerClientError.bindingsUnavailable
            },
            readAppSetting: @escaping @Sendable (String) async throws -> String? = { _ in nil },
            writeAppSetting: @escaping @Sendable (String, String) async throws -> Void = { _, _ in },
            readConnectTimeoutSeconds: @escaping @Sendable () async throws -> Int? = { nil },
            writeConnectTimeoutSeconds: @escaping @Sendable (Int) async throws -> Void = { _ in },
            readQueryTimeoutSeconds: @escaping @Sendable () async throws -> Int? = { nil },
            writeQueryTimeoutSeconds: @escaping @Sendable (Int) async throws -> Void = { _ in },
            readTableBrowsePreference: @escaping @Sendable (String, String, String) async throws -> ExplorerTableBrowsePreference? = { _, _, _ in nil },
            saveTableBrowsePreference: @escaping @Sendable (String, String, String, ExplorerTableBrowsePreference) async throws -> Void = { _, _, _, _ in },
            recordSessionRestoreSummary: @escaping @Sendable (Int, Int) async throws -> Void = { _, _ in },
            cleanupUsageEvents: @escaping @Sendable () async throws -> UsageCleanupResult = {
                UsageCleanupResult(rowsDeleted: 0, bytesReclaimedEstimate: 0)
            }
        ) {
            self.profiles = profiles
            self.save = save
            self.delete = delete
            self.test = test
            self.searchDatabases = searchDatabases
            self.cachedDatabases = cachedDatabases
            self.cachedTables = cachedTables
            self.resolveDatabase = resolveDatabase
            self.recentDatabases = recentDatabases
            self.recordRecentDatabase = recordRecentDatabase
            self.recentQuickConnects = recentQuickConnects
            self.recordRecentQuickConnect = recordRecentQuickConnect
            self.recentVisitedTables = recentVisitedTables
            self.recordRecentVisitedTable = recordRecentVisitedTable
            self.tables = tables
            self.browse = browse
            self.browseSQL = browseSQL
            self.rowCount = rowCount
            self.estimateRowCount = estimateRowCount
            self.browseInSession = browseInSession
            self.restoreTableSession = restoreTableSession
            self.probeTableSession = probeTableSession
            self.clearTableSession = clearTableSession
            self.updateCell = updateCell
            self.readCell = readCell
            self.deleteRows = deleteRows
            self.overview = overview
            self.createTableSQL = createTableSQL
            self.executeQuery = executeQuery
            self.completeSQL = completeSQL
            self.readAppSetting = readAppSetting
            self.writeAppSetting = writeAppSetting
            self.readConnectTimeoutSeconds = readConnectTimeoutSeconds
            self.writeConnectTimeoutSeconds = writeConnectTimeoutSeconds
            self.readQueryTimeoutSeconds = readQueryTimeoutSeconds
            self.writeQueryTimeoutSeconds = writeQueryTimeoutSeconds
            self.readTableBrowsePreference = readTableBrowsePreference
            self.saveTableBrowsePreference = saveTableBrowsePreference
            self.recordSessionRestoreSummary = recordSessionRestoreSummary
            self.cleanupUsageEvents = cleanupUsageEvents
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

    public func cachedTables(
        in database: ExplorerDatabase
    ) -> ExplorerCatalogResult<ExplorerTable>? {
        operations.cachedTables(database)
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

    public func recentQuickConnects() async throws -> [ExplorerRecentQuickConnect] {
        try await operations.recentQuickConnects()
    }

    public func recordRecentQuickConnect(profileID: String, database: String, table: String) async throws {
        try await operations.recordRecentQuickConnect(profileID, database, table)
    }

    public func recentVisitedTables() async throws -> [ExplorerRecentVisitedTable] {
        try await operations.recentVisitedTables()
    }

    public func recordRecentVisitedTable(profileID: String, database: String, table: String) async throws {
        try await operations.recordRecentVisitedTable(profileID, database, table)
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

    public func browseSQL(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        columns: [ExplorerColumn]
    ) async throws -> String {
        try await operations.browseSQL(table, request, columns)
    }

    public func rowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        try await operations.rowCount(table, request)
    }

    public func estimateRowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        try await operations.estimateRowCount(table, request)
    }

    public func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        try await operations.browseInSession(table, request, sessionID, refresh)
    }

    public func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState? {
        try await operations.restoreTableSession(sessionID, table)
    }

    public func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? {
        try await operations.probeTableSession(sessionID, table, request)
    }

    public func clearTableSession(sessionID: String) async throws {
        try await operations.clearTableSession(sessionID)
    }

    public func updateCell(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws {
        try await operations.updateCell(table, sessionID, command)
    }

    public func readCell(
        table: ExplorerTable,
        sessionID: String,
        targetColumn: String,
        primaryKeyValues: [ExplorerPrimaryKeyValue]
    ) async throws -> String? {
        try await operations.readCell(table, sessionID, targetColumn, primaryKeyValues)
    }

    public func deleteRows(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> UInt64 {
        try await operations.deleteRows(table, sessionID, command)
    }

    public func previewCellUpdate(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws -> String {
        try await operations.previewCellUpdate(table, sessionID, command)
    }

    public func previewRowDelete(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> [String] {
        try await operations.previewRowDelete(table, sessionID, command)
    }

    public func overview(table: ExplorerTable) async throws -> ExplorerTableOverview {
        try await operations.overview(table)
    }

    public func createTableSQL(table: ExplorerTable) async throws -> String {
        try await operations.createTableSQL(table)
    }

    public func exportPage(
        table: ExplorerTable,
        request: ExplorerTableExportRequest
    ) async throws -> ExplorerTableExportPage {
        try await operations.exportPage(table, request)
    }

    public func executeQuery(
        profileID: String,
        database: String,
        sql: String,
        rowLimit: Int
    ) async throws -> ExplorerTableSnapshot {
        try await operations.executeQuery(profileID, database, sql, rowLimit)
    }

    public func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion] {
        try await operations.completeSQL(profileID, database, sql, caret, activeTable)
    }

    public func readAppSetting(key: String) async throws -> String? {
        try await operations.readAppSetting(key)
    }

    public func writeAppSetting(key: String, value: String) async throws {
        try await operations.writeAppSetting(key, value)
    }

    public func readConnectTimeoutSeconds() async throws -> Int? {
        try await operations.readConnectTimeoutSeconds()
    }

    public func writeConnectTimeoutSeconds(_ seconds: Int) async throws {
        try await operations.writeConnectTimeoutSeconds(seconds)
    }

    public func readQueryTimeoutSeconds() async throws -> Int? {
        try await operations.readQueryTimeoutSeconds()
    }

    public func writeQueryTimeoutSeconds(_ seconds: Int) async throws {
        try await operations.writeQueryTimeoutSeconds(seconds)
    }

    public func readTableBrowsePreference(
        profileID: String,
        database: String,
        table: String
    ) async throws -> ExplorerTableBrowsePreference? {
        try await operations.readTableBrowsePreference(profileID, database, table)
    }

    public func saveTableBrowsePreference(
        profileID: String,
        database: String,
        table: String,
        preference: ExplorerTableBrowsePreference
    ) async throws {
        try await operations.saveTableBrowsePreference(profileID, database, table, preference)
    }

    public func recordSessionRestoreSummary(tabCount: Int, durationMs: Int) async throws {
        try await operations.recordSessionRestoreSummary(tabCount, durationMs)
    }

    public func cleanupUsageEvents() async throws -> UsageCleanupResult {
        try await operations.cleanupUsageEvents()
    }
}

extension GeneratedExplorerClient {
    /// One process-local holder backs both the explorer and diagnostics
    /// adapters. The Rust recorder belongs to this engine, so constructing a
    /// second holder would make the Diagnostics window observe a different
    /// session than the live workspace.
    static let sharedLiveHolder = GeneratedExplorerEngineHolder()
}

public extension GeneratedExplorerClient {
    /// The live adapter opens one application-support-backed Rust engine.
    static var live: Self {
#if canImport(my_dbms_ffi)
        let holder = sharedLiveHolder
        var operations = Operations(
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
                do {
                    if draft.replaceSavedPassword {
                        _ = try await Task.detached { try testDraftConnection(input: input) }.value
                    } else {
                        _ = try await holder.run { engine in try engine.testConnection(input: input) }
                    }
                } catch let error as ExplorerError {
                    throw profileTestError(error, engine: draft.engine)
                } catch {
                    throw ExplorerClientError.connection(
                        message: "The \(draft.engine.displayName) connection could not be tested."
                    )
                }
            },
            searchDatabases: { profileID, query, refresh in
                try await holder.databases(profileID: profileID, query: query, refresh: refresh)
            },
            cachedDatabases: { profileID, query in
                holder.cachedDatabases(profileID: profileID, query: query)
            },
            cachedTables: { database in
                holder.cachedTables(in: database)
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
            recentQuickConnects: {
                try await holder.run { engine in
                    try engine.recentQuickConnects().map {
                        ExplorerRecentQuickConnect(
                            profileID: $0.profileId,
                            databaseName: $0.databaseName,
                            tableName: $0.tableName
                        )
                    }
                }
            },
            recordRecentQuickConnect: { profileID, database, table in
                _ = try await holder.run { engine in
                    try engine.recordRecentQuickConnect(
                        profileId: profileID,
                        database: database,
                        table: table
                    )
                }
            },
            recentVisitedTables: {
                try await holder.run { engine in
                    try engine.recentVisitedTables().map {
                        ExplorerRecentVisitedTable(
                            profileID: $0.profileId,
                            databaseName: $0.databaseName,
                            tableName: $0.tableName
                        )
                    }
                }
            },
            recordRecentVisitedTable: { profileID, database, table in
                _ = try await holder.run { engine in
                    try engine.recordRecentVisitedTable(
                        profileId: profileID,
                        database: database,
                        table: table
                    )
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
            },
            browseSQL: { table, request, columns in
                do {
                    return try await holder.run { engine in
                        try engine.renderBrowseSql(
                            database: table.database.name,
                            table: table.name,
                            columns: columns.map(tableColumnRecord),
                            input: tableBrowseInput(request)
                        )
                    }
                } catch let error as ExplorerError {
                    throw tableLoadError(error)
                }
            },
            rowCount: { table, request in
                do {
                    return try await holder.run { engine in
                        let record = try engine.countTableRows(
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name,
                            input: tableBrowseInput(request)
                        )
                        return ExplorerRowCount(value: record.value, isExact: record.isExact)
                    }
                } catch let error as ExplorerError {
                    throw tableLoadError(error)
                }
            },
            estimateRowCount: { table, request in
                do {
                    return try await holder.run { engine in
                        let record = try engine.estimateTableRows(
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name,
                            input: tableBrowseInput(request)
                        )
                        return ExplorerRowCount(value: record.value, isExact: record.isExact)
                    }
                } catch let error as ExplorerError {
                    throw tableLoadError(error)
                }
            },
            browseInSession: { table, request, sessionID, refresh in
                try await holder.browseInSession(
                    table: table,
                    request: request,
                    sessionID: sessionID,
                    refresh: refresh
                )
            },
            restoreTableSession: { sessionID, table in
                try await holder.restoreTableSession(sessionID: sessionID, table: table)
            },
            probeTableSession: { sessionID, table, request in
                try await holder.probeTableSession(sessionID: sessionID, table: table, request: request)
            },
            clearTableSession: { sessionID in
                try await holder.clearTableSession(sessionID: sessionID)
            },
            updateCell: { table, sessionID, command in
                do {
                    try await holder.run { engine in
                        try engine.updateCell(
                            sessionId: sessionID,
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name,
                            input: cellUpdateInput(command)
                        )
                    }
                } catch let error as ExplorerError {
                    switch error {
                    case .ReadOnly:
                        throw ExplorerClientError.readOnly
                    case .InvalidCellUpdate:
                        throw ExplorerClientError.validation(
                            message: "The cell could not be targeted safely. Refresh the table and try again."
                        )
                    case .OperationTimedOut:
                        throw ExplorerClientError.operation(message: "The cell update timed out.")
                    default:
                        throw ExplorerClientError.operation(message: "The cell update could not be completed.")
                    }
                } catch {
                    throw ExplorerClientError.operation(message: "The cell update could not be completed.")
                }
            },
            readCell: { table, sessionID, targetColumn, primaryKeyValues in
                do {
                    return try await holder.run { engine in
                        try engine.readCell(
                            sessionId: sessionID,
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name,
                            input: cellReadInput(
                                targetColumn: targetColumn,
                                primaryKeyValues: primaryKeyValues
                            )
                        )
                    }
                } catch let error as ExplorerError {
                    switch error {
                    case .InvalidCellUpdate:
                        throw ExplorerClientError.validation(
                            message: "The full cell value could not be loaded safely. Refresh the table and try again."
                        )
                    case .OperationTimedOut:
                        throw ExplorerClientError.operation(message: "Loading the full cell value timed out.")
                    default:
                        throw ExplorerClientError.operation(message: "The full cell value could not be loaded.")
                    }
                } catch {
                    throw ExplorerClientError.operation(message: "The full cell value could not be loaded.")
                }
            },
            deleteRows: { table, sessionID, command in
                do {
                    return try await holder.run { engine in
                        try engine.deleteRows(
                            sessionId: sessionID,
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name,
                            input: rowDeleteInput(command)
                        )
                    }
                } catch let error as ExplorerError {
                    switch error {
                    case .ReadOnly:
                        throw ExplorerClientError.readOnly
                    case .InvalidRowDelete:
                        throw ExplorerClientError.validation(
                            message: "The rows could not be targeted safely. Refresh the table and try again."
                        )
                    case .RowCountMismatch:
                        throw ExplorerClientError.operation(
                            message: "A row no longer matched exactly once, so the delete was rolled back. Refresh the table and try again."
                        )
                    case .OperationTimedOut:
                        throw ExplorerClientError.operation(message: "The row delete timed out.")
                    default:
                        throw ExplorerClientError.operation(message: "The rows could not be deleted.")
                    }
                } catch {
                    throw ExplorerClientError.operation(message: "The rows could not be deleted.")
                }
            },
            overview: { table in
                do {
                    let record = try await holder.run { engine in
                        try engine.tableOverview(
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name
                        )
                    }
                    return explorerTableOverview(record, table: table)
                } catch let error as ExplorerError {
                    throw tableLoadError(error)
                }
            },
            createTableSQL: { table in
                do {
                    return try await holder.run { engine in
                        try engine.createTableSql(
                            profileId: table.database.profileID,
                            database: table.database.name,
                            table: table.name
                        )
                    }
                } catch let error as ExplorerError {
                    throw tableLoadError(error)
                }
            },
            executeQuery: { profileID, database, sql, rowLimit in
                try await holder.executeQuery(
                    profileID: profileID,
                    database: database,
                    sql: sql,
                    rowLimit: rowLimit
                )
            },
            completeSQL: { profileID, database, sql, caret, activeTable in
                try await holder.completeSQL(
                    profileID: profileID,
                    database: database,
                    sql: sql,
                    caret: caret,
                    activeTable: activeTable
                )
            },
            readAppSetting: { key in
                try await holder.run { engine in try engine.readAppSetting(key: key) }
            },
            writeAppSetting: { key, value in
                try await holder.run { engine in try engine.writeAppSetting(key: key, value: value) }
            },
            readConnectTimeoutSeconds: {
                try await holder.run { engine in try engine.readConnectTimeoutSecs().map(Int.init) }
            },
            writeConnectTimeoutSeconds: { seconds in
                try await holder.run { engine in
                    try engine.writeConnectTimeoutSecs(seconds: UInt32(seconds))
                }
            },
            readQueryTimeoutSeconds: {
                try await holder.run { engine in try engine.readQueryTimeoutSecs().map(Int.init) }
            },
            writeQueryTimeoutSeconds: { seconds in
                try await holder.run { engine in
                    try engine.writeQueryTimeoutSecs(seconds: UInt32(seconds))
                }
            },
            readTableBrowsePreference: { profileID, database, table in
                try await holder.run { engine in
                    try engine.readTableBrowsePreference(profileId: profileID, database: database, table: table)
                        .map(explorerTableBrowsePreference)
                }
            },
            saveTableBrowsePreference: { profileID, database, table, preference in
                try await holder.run { engine in
                    try engine.saveTableBrowsePreference(
                        profileId: profileID,
                        database: database,
                        table: table,
                        preference: tableBrowsePreferenceInput(preference)
                    )
                }
            },
            recordSessionRestoreSummary: { tabCount, durationMs in
                try await holder.run { engine in
                    try engine.recordSessionSummary(
                        tabCount: UInt32(max(0, tabCount)),
                        durationMs: UInt64(max(0, durationMs))
                    )
                }
            },
            cleanupUsageEvents: {
                let record = try await holder.run { engine in try engine.cleanupUsageEvents() }
                return UsageCleanupResult(
                    rowsDeleted: record.rowsDeleted,
                    bytesReclaimedEstimate: record.bytesReclaimedEstimate
                )
            }
        )
        operations.previewCellUpdate = { table, sessionID, command in
            do {
                return try await holder.run { engine in
                    try engine.previewCellUpdate(
                        sessionId: sessionID,
                        profileId: table.database.profileID,
                        database: table.database.name,
                        table: table.name,
                        input: cellUpdateInput(command)
                    )
                }
            } catch let error as ExplorerError {
                throw writePreviewError(error)
            } catch {
                throw ExplorerClientError.operation(message: "The SQL preview could not be prepared.")
            }
        }
        operations.exportPage = { table, request in
            do {
                let record = try await holder.run { engine in
                    try engine.exportTablePage(
                        profileId: table.database.profileID,
                        database: table.database.name,
                        table: table.name,
                        // The export reports its own columns on every page so a
                        // mid-export schema change is detected rather than
                        // silently mixing layouts.
                        input: tableExportInput(request),
                        knownSchemaGeneration: nil
                    )
                }
                guard let columnRecords = record.columns else {
                    throw ExplorerClientError.operation(
                        message: "The export page carried no column metadata."
                    )
                }
                return ExplorerTableExportPage(
                    table: table,
                    columns: columnRecords.map(explorerColumn),
                    cells: explorerTableCells(
                        columnChunks: record.columnChunks,
                        rowCount: Int(record.rowCount)
                    ),
                    hasMore: record.hasMore,
                    nextPrimaryKey: record.nextPrimaryKey?.map(explorerPrimaryKeyValue)
                )
            } catch let error as ExplorerError {
                throw tableLoadError(error)
            }
        }
        operations.previewRowDelete = { table, sessionID, command in
            do {
                return try await holder.run { engine in
                    try engine.previewRowDelete(
                        sessionId: sessionID,
                        profileId: table.database.profileID,
                        database: table.database.name,
                        table: table.name,
                        input: rowDeleteInput(command)
                    )
                }
            } catch let error as ExplorerError {
                throw writePreviewError(error)
            } catch {
                throw ExplorerClientError.operation(message: "The SQL preview could not be prepared.")
            }
        }
        return Self(operations: operations)
#else
        Self(operations: .unavailable)
#endif
    }
}

#if canImport(my_dbms_ffi)
func profileTestError(_ error: ExplorerError, engine: ExplorerDatabaseEngine) -> ExplorerClientError {
    switch error {
    case .InvalidProfile:
        .validation(message: "The connection profile is invalid.")
    case .ProfileNotFound:
        .connection(message: "The saved password for this profile is unavailable.")
    case .Connection:
        .connection(message: engine.connectionFailedMessage)
    case .OperationTimedOut:
        .connection(message: engine.connectionTimedOutMessage)
    case .Explorer:
        .connection(
            message: "The connection succeeded, but the default database could not be verified."
        )
    case .Persistence:
        .operation(message: "The saved connection state could not be read.")
    case .Initialization:
        .operation(message: "The embedded database explorer could not initialize.")
    case .ReadOnly, .InvalidCellUpdate, .InvalidRowDelete:
        .operation(message: "The connection test could not be completed.")
    case .InvalidQuery:
        .operation(message: "The connection test could not be completed.")
    case .QueryDecode, .RowCountMismatch:
        .operation(message: "The connection test could not be completed.")
    case .InvalidConnectionTimeout:
        .validation(message: "The connection timeout must be between 1 and 600 seconds.")
    }
}

private extension ExplorerDatabaseEngine {
    /// The test failure must name the engine that actually failed, or a D1
    /// test that never touched MySQL reads as "testing with MySQL".
    var connectionFailedMessage: String {
        self == .mySQL
            ? "MySQL could not establish a connection. Check the host, port, credentials, and TLS setting."
            : "Cloudflare D1 could not connect. Check the D1 database name and that wrangler is installed and logged in."
    }

    var connectionTimedOutMessage: String {
        self == .mySQL ? "The MySQL connection timed out." : "The Cloudflare D1 connection timed out."
    }
}

func writePreviewError(_ error: ExplorerError) -> ExplorerClientError {
    switch error {
    case .ReadOnly:
        .readOnly
    case .InvalidCellUpdate, .InvalidRowDelete:
        .validation(message: "The change could not be targeted by primary key. Refresh the table and try again.")
    case .OperationTimedOut:
        .operation(message: "Preparing the SQL preview timed out.")
    default:
        .operation(message: "The SQL preview could not be prepared.")
    }
}

func tableLoadError(_ error: ExplorerError) -> ExplorerClientError {
    switch error {
    case .Connection:
        .connection(message: "The database connection failed while loading this table.")
    case .OperationTimedOut:
        .operation(message: "Loading this table timed out.")
    case .Explorer:
        .operation(message: "This table could not be loaded. Refresh its schema and try again.")
    case .Persistence:
        .operation(message: "The cached table schema could not be read.")
    case .InvalidProfile, .ProfileNotFound, .Initialization, .ReadOnly, .InvalidCellUpdate, .InvalidRowDelete:
        .operation(message: "This table could not be loaded.")
    case .InvalidQuery:
        .validation(message: "The query is not a supported single read statement.")
    case .QueryDecode, .RowCountMismatch:
        .operation(message: "This table could not be loaded.")
    case .InvalidConnectionTimeout:
        .validation(message: "The connection timeout must be between 1 and 600 seconds.")
    }
}

func queryError(_ error: ExplorerError) -> ExplorerClientError {
    switch error {
    case .InvalidQuery:
        .validation(
            message: "That statement can't run on this connection: use one read statement (SELECT, WITH, SHOW, DESCRIBE, or EXPLAIN) on read-only connections, or one statement other than USE on read-write connections."
        )
    case .Connection:
        .connection(message: "The database connection failed while running this query.")
    case .OperationTimedOut:
        .operation(message: "The query timed out.")
    case .Explorer:
        .operation(message: "The query could not be completed.")
    case .Persistence:
        .operation(message: "The cached schema needed by this query could not be read.")
    case .InvalidProfile, .ProfileNotFound, .Initialization, .ReadOnly, .InvalidCellUpdate, .InvalidRowDelete,
         .RowCountMismatch:
        .operation(message: "The query could not be completed.")
    case .QueryDecode:
        .validation(
            message: "The query ran, but a result value could not be decoded. Try casting unusual columns (for example CAST(col AS CHAR)) and run it again."
        )
    case .InvalidConnectionTimeout:
        .validation(message: "The connection timeout must be between 1 and 600 seconds.")
    }
}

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
    private struct TableSchemaKey: Hashable {
        let profileID: String
        let database: String
        let table: String
    }

    private struct TableSchemaEntry {
        let generation: UInt64
        let columns: [ExplorerColumn]
        var lastUsed: UInt64
    }

    private static let maximumTableSchemaEntries = 128

    private struct InFlightDatabaseCatalog: @unchecked Sendable {
        let token: UUID
        let task: Task<ExplorerCatalogResult<ExplorerDatabase>, Error>
    }

    private let executor: GeneratedExplorerConcurrentExecutor<ExplorerEngine>
    private let lock = NSLock()
    private var catalogCache = ExplorerCatalogCache()
    private var tableSchemaCache: [TableSchemaKey: TableSchemaEntry] = [:]
    private var tableSchemaUsage: UInt64 = 0
    private var inFlightDatabaseCatalogs: [String: InFlightDatabaseCatalog] = [:]
    /// Incrementing this prevents an older in-flight request from restoring a
    /// catalog/page after a profile mutation has invalidated it.
    private var cacheGeneration: UInt64 = 0

    init() {
        // Directory preparation runs inside the lazy engine factory so no
        // disk I/O precedes the app's first paint.
        executor = GeneratedExplorerConcurrentExecutor {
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
                return try ExplorerEngine.open(
                    statePath: directory.appendingPathComponent("state.sqlite").path
                )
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
        let catalog = try await loadDatabaseCatalog(profileID: profileID, refresh: refresh)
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

    func cachedTables(
        in database: ExplorerDatabase
    ) -> ExplorerCatalogResult<ExplorerTable>? {
        let cached = lock.withLock { catalogCache.tables(for: database) }
        guard let cached else { return nil }
        recordCacheMetrics(kind: .catalog, action: .hit, hit: true, evictions: 0)
        return cached
    }

    private func loadDatabaseCatalog(
        profileID: String,
        refresh: Bool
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
                    let result = try engine.searchDatabaseCatalog(profileId: profileID, search: nil, refresh: refresh)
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
            let result = try engine.tableCatalog(profileId: database.profileID, database: database.name, refresh: refresh)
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
        let knownSchemaGeneration = knownSchemaGeneration(for: table)
        do {
            let ffiStartedAt = DispatchTime.now().uptimeNanoseconds
            let result = try await run { engine in
                try engine.browsePage(
                    profileId: table.database.profileID,
                    database: table.database.name,
                    table: table.name,
                    input: tableBrowseInput(request),
                    knownSchemaGeneration: knownSchemaGeneration
                )
            }
            let ffiMilliseconds = elapsedMilliseconds(since: ffiStartedAt)
            let liftStartedAt = DispatchTime.now().uptimeNanoseconds
            let snapshot = try snapshot(from: result, table: table)
            TableLoadLogger.recordSuccess(
                trace: trace,
                cacheHit: false,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                connectionMilliseconds: Int(result.connectionAcquireMs),
                metadataMilliseconds: Int(result.metadataMs),
                queryMilliseconds: Int(result.queryDecodeMs),
                poolReused: result.poolReused,
                rowCount: Int(result.rowCount),
                columnCount: Int(result.columnCount),
                ffiMilliseconds: ffiMilliseconds,
                liftMilliseconds: elapsedMilliseconds(since: liftStartedAt)
            )
            return snapshot
        } catch let error as ExplorerError {
            let mapped = tableLoadError(error)
            TableLoadLogger.recordFailure(
                trace: trace,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                error: mapped
            )
            throw mapped
        } catch {
            TableLoadLogger.recordFailure(
                trace: trace,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                error: error
            )
            throw error
        }
    }

    func browseInSession(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        let trace = UUID().uuidString
        let startedAt = DispatchTime.now().uptimeNanoseconds
        let knownSchemaGeneration = knownSchemaGeneration(for: table)
        do {
            let ffiStartedAt = DispatchTime.now().uptimeNanoseconds
            let result = try await run { engine in
                try engine.browsePageInSession(
                    sessionId: sessionID,
                    profileId: table.database.profileID,
                    database: table.database.name,
                    table: table.name,
                    input: tableBrowseInput(request),
                    refresh: refresh,
                    knownSchemaGeneration: knownSchemaGeneration
                )
            }
            let ffiMilliseconds = elapsedMilliseconds(since: ffiStartedAt)
            let liftStartedAt = DispatchTime.now().uptimeNanoseconds
            let snapshot = try snapshot(from: result, table: table)
            let liftMilliseconds = elapsedMilliseconds(since: liftStartedAt)
            TableLoadLogger.recordSuccess(
                trace: trace,
                cacheHit: false,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                connectionMilliseconds: Int(result.connectionAcquireMs),
                metadataMilliseconds: Int(result.metadataMs),
                queryMilliseconds: Int(result.queryDecodeMs),
                poolReused: result.poolReused,
                rowCount: Int(result.rowCount),
                columnCount: Int(result.columnCount),
                ffiMilliseconds: ffiMilliseconds,
                liftMilliseconds: liftMilliseconds
            )
            if !refresh {
                TableLoadLogger.recordSessionCompletion(
                    trace: trace,
                    ffiMilliseconds: ffiMilliseconds,
                    liftMilliseconds: liftMilliseconds,
                    rowCount: Int(result.rowCount)
                )
            }
            return snapshot
        } catch let error as ExplorerError {
            let mapped = tableLoadError(error)
            TableLoadLogger.recordFailure(
                trace: trace,
                totalMilliseconds: elapsedMilliseconds(since: startedAt),
                error: mapped
            )
            throw mapped
        }
    }

    func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState? {
        let record = try await run { engine in
            try engine.restoreTableSession(
                sessionId: sessionID,
                profileId: table.database.profileID,
                database: table.database.name,
                table: table.name
            )
        }
        guard let record else { return nil }
        return ExplorerTableSessionState(
            request: explorerTableBrowseRequest(record.input),
            snapshot: try snapshot(from: record.page, table: table)
        )
    }

    func clearTableSession(sessionID: String) async throws {
        _ = try await run { engine in
            try engine.clearTableSession(sessionId: sessionID)
        }
    }

    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? {
        try await run { engine in
            try engine.probeTableSession(
                sessionId: sessionID,
                profileId: table.database.profileID,
                database: table.database.name,
                table: table.name,
                input: tableBrowseInput(request)
            )
        }
    }

    func executeQuery(
        profileID: String,
        database: String,
        sql: String,
        rowLimit: Int
    ) async throws -> ExplorerTableSnapshot {
        let syntheticTable = ExplorerTable(
            database: ExplorerDatabase(profileID: profileID, name: database),
            name: ""
        )
        do {
            let record = try await run { engine in
                try engine.executeQuery(
                    profileId: profileID,
                    database: database,
                    input: QueryInput(sql: sql, rowLimit: UInt32(clamping: rowLimit))
                )
            }
            return try snapshot(from: record, table: syntheticTable)
        } catch let error as ExplorerError {
            throw queryError(error)
        }
    }

    func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion] {
        let records = try await run { engine in
            try engine.completeSql(
                profileId: profileID,
                database: database,
                sqlText: sql,
                caret: UInt64(clamping: caret),
                activeTable: activeTable
            )
        }
        return records.map { record in
            let kind: ExplorerSQLCompletion.Kind = switch record.kind {
            case .keyword: .keyword
            case .table: .table
            case .column: .column
            }
            return ExplorerSQLCompletion(kind: kind, label: record.label, detail: record.detail)
        }
    }

    private func schemaKey(for table: ExplorerTable) -> TableSchemaKey {
        TableSchemaKey(
            profileID: table.database.profileID,
            database: table.database.name,
            table: table.name
        )
    }

    private func knownSchemaGeneration(for table: ExplorerTable) -> UInt64? {
        let key = schemaKey(for: table)
        return lock.withLock {
            guard var entry = tableSchemaCache[key] else { return nil }
            tableSchemaUsage &+= 1
            entry.lastUsed = tableSchemaUsage
            tableSchemaCache[key] = entry
            return entry.generation
        }
    }

    private func rememberSchema(
        _ columns: [ExplorerColumn],
        generation: UInt64,
        for table: ExplorerTable
    ) {
        let key = schemaKey(for: table)
        lock.withLock {
            tableSchemaUsage &+= 1
            tableSchemaCache[key] = TableSchemaEntry(
                generation: generation,
                columns: columns,
                lastUsed: tableSchemaUsage
            )
            while tableSchemaCache.count > Self.maximumTableSchemaEntries {
                guard let victim = tableSchemaCache.min(by: { $0.value.lastUsed < $1.value.lastUsed })?.key else {
                    break
                }
                tableSchemaCache.removeValue(forKey: victim)
            }
        }
    }

    private func cachedSchema(
        generation: UInt64,
        for table: ExplorerTable
    ) -> [ExplorerColumn]? {
        let key = schemaKey(for: table)
        return lock.withLock {
            guard var entry = tableSchemaCache[key], entry.generation == generation else {
                return nil
            }
            tableSchemaUsage &+= 1
            entry.lastUsed = tableSchemaUsage
            tableSchemaCache[key] = entry
            return entry.columns
        }
    }

    private func snapshot(
        from record: TablePageRecord,
        table: ExplorerTable
    ) throws -> ExplorerTableSnapshot {
        let columns: [ExplorerColumn]
        if let columnRecords = record.columns {
            columns = columnRecords.map(explorerColumn)
            rememberSchema(columns, generation: record.schemaGeneration, for: table)
        } else if let cached = cachedSchema(generation: record.schemaGeneration, for: table) {
            columns = cached
        } else {
            throw ExplorerClientError.operation(
                message: "The table schema cache is unavailable. Refresh the table and try again."
            )
        }
        return ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: explorerTableCells(record),
            offset: Int(record.offset),
            hasMore: record.hasMore,
            schemaGeneration: record.schemaGeneration
        )
    }

    func invalidateCaches(forProfileID profileID: String) {
        lock.withLock {
            // Saving or deleting this profile can change its credentials,
            // endpoint, and privileges. Other profiles stay warm.
            cacheGeneration &+= 1
            catalogCache.removeAll(forProfileID: profileID)
            tableSchemaCache = tableSchemaCache.filter { $0.key.profileID != profileID }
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
                catalogLimit: ExplorerCatalogCache.defaultMaximumBytes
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
        items: CatalogSearch.filter(catalog.items, name: \.name, query: query),
        // The original FFI cap describes the full catalog, not this local
        // filtered slice. It remains true so the UI never claims exhaustive
        // metadata when the server reported more than 5,000 databases.
        hasMore: catalog.hasMore
    )
}

private enum ExplorerCacheLogKind: String {
    case catalog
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

    var totalBytes: Int { catalogBytes }
    var totalEntries: Int { catalogEntries }
    var totalLimit: Int { catalogLimit }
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
        logger.debug("event=explorer_cache cache=\(kind.rawValue, privacy: .public) action=\(action.rawValue, privacy: .public) hit=\(hit, privacy: .public) evictions=\(evictions, privacy: .public) catalog_bytes=\(metrics.catalogBytes, privacy: .public) catalog_entries=\(metrics.catalogEntries, privacy: .public) catalog_limit=\(metrics.catalogLimit, privacy: .public) total_bytes=\(metrics.totalBytes, privacy: .public) total_entries=\(metrics.totalEntries, privacy: .public) total_limit=\(metrics.totalLimit, privacy: .public)")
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
        columnCount: Int,
        ffiMilliseconds: Int,
        liftMilliseconds: Int
    ) {
        if forcePerformanceLogs {
            logger.info("event=table_load trace=\(trace, privacy: .public) cache_hit=\(cacheHit, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) connection_ms=\(connectionMilliseconds, privacy: .public) metadata_ms=\(metadataMilliseconds, privacy: .public) query_ms=\(queryMilliseconds, privacy: .public) pool_reused=\(poolReused, privacy: .public) rows=\(rowCount, privacy: .public) columns=\(columnCount, privacy: .public) ffi_ms=\(ffiMilliseconds, privacy: .public) lift_ms=\(liftMilliseconds, privacy: .public)")
        } else {
            logger.debug("event=table_load trace=\(trace, privacy: .public) cache_hit=\(cacheHit, privacy: .public) total_ms=\(totalMilliseconds, privacy: .public) connection_ms=\(connectionMilliseconds, privacy: .public) metadata_ms=\(metadataMilliseconds, privacy: .public) query_ms=\(queryMilliseconds, privacy: .public) pool_reused=\(poolReused, privacy: .public) rows=\(rowCount, privacy: .public) columns=\(columnCount, privacy: .public) ffi_ms=\(ffiMilliseconds, privacy: .public) lift_ms=\(liftMilliseconds, privacy: .public)")
        }
    }

    static func recordSessionCompletion(
        trace: String,
        ffiMilliseconds: Int,
        liftMilliseconds: Int,
        rowCount: Int
    ) {
        logger.debug("event=table_load_session trace=\(trace, privacy: .public) ffi_ms=\(ffiMilliseconds, privacy: .public) lift_ms=\(liftMilliseconds, privacy: .public) rows=\(rowCount, privacy: .public)")
    }

    static func recordFailure(trace: String, totalMilliseconds: Int, error: Error) {
        let errorClass: String
        switch error as? ExplorerClientError {
        case .validation?: errorClass = "validation"
        case .connection?: errorClass = "connection"
        case .operation?: errorClass = "operation"
        case .bindingsUnavailable?: errorClass = "bindings_unavailable"
        case .readOnly?: errorClass = "read_only"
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
        folder: draft.folder.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : draft.folder,
        engine: profileEngine(draft.engine),
        d1AccountId: draft.d1AccountID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : draft.d1AccountID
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
        folder: record.folder,
        engine: explorerDatabaseEngine(record.engine),
        d1AccountID: record.d1AccountId
    )
}

private func explorerColumn(_ record: TableColumnRecord) -> ExplorerColumn {
    ExplorerColumn(
        name: record.name,
        type: record.dataType,
        isNullable: record.nullable,
        isPrimaryKey: record.columnKey == "PRI",
        columnKey: record.columnKey,
        isAutoIncrement: record.isAutoIncrement
    )
}

private func tableColumnRecord(_ column: ExplorerColumn) -> TableColumnRecord {
    TableColumnRecord(
        name: column.name,
        dataType: column.type,
        nullable: column.isNullable,
        columnKey: column.columnKey,
        isAutoIncrement: column.isAutoIncrement
    )
}

/// Reconstitutes the UI-friendly row view once, after the ABI has transferred
/// column-wise chunks. The per-column typing removes the per-cell discriminant
/// from the ABI transfer without changing the AppKit-facing snapshot contract.
func explorerTableCells(_ record: TablePageRecord) -> [[ExplorerTableCell]] {
    explorerTableCells(columnChunks: record.columnChunks, rowCount: Int(record.rowCount))
}

/// Reconstitutes rows from column-wise chunks for any page record, browse or
/// export, so both paths decode a chunk exactly once and identically.
func explorerTableCells(
    columnChunks: [ColumnChunk],
    rowCount: Int
) -> [[ExplorerTableCell]] {
    guard rowCount > 0 else { return [] }

    let chunkCount = columnChunks.count
    var rows = Array(repeating: [ExplorerTableCell](), count: rowCount)
    for index in 0..<rowCount {
        rows[index].reserveCapacity(chunkCount)
    }
    for chunk in columnChunks {
        let cells = explorerColumnCells(chunk, rowCount: rowCount)
        for (row, cell) in cells.enumerated() {
            rows[row].append(cell)
        }
    }
    return rows
}

/// Decodes one columnar chunk into `rowCount` cells. The null bitmap marks
/// NULL rows whose slots are omitted from the populated value vector; the
/// truncated bitmap is indexed by populated-value slot.
private func explorerColumnCells(_ chunk: ColumnChunk, rowCount: Int) -> [ExplorerTableCell] {
    var cells: [ExplorerTableCell] = []
    cells.reserveCapacity(rowCount)

    var nextValueIndex = 0
    for row in 0..<rowCount {
        if isBitSet(chunk.nullBitmap, row) {
            cells.append(.null)
            continue
        }
        let valueIndex = nextValueIndex
        nextValueIndex += 1

        switch chunk.kind {
        case .null:
            cells.append(.null)
        case .boolean:
            if valueIndex < chunk.int64Values.count {
                cells.append(.boolean(chunk.int64Values[valueIndex] != 0))
            } else {
                cells.append(.null)
            }
        case .signedInteger:
            if valueIndex < chunk.int64Values.count {
                cells.append(.signedInteger(chunk.int64Values[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .unsignedInteger:
            // The engine sends the raw 64 bits in an `Int64` slot, so a
            // `BIGINT UNSIGNED` above `Int64.max` survives the trip instead of
            // collapsing to one clamped value.
            if valueIndex < chunk.int64Values.count {
                cells.append(.unsignedInteger(UInt64(bitPattern: chunk.int64Values[valueIndex])))
            } else {
                cells.append(.null)
            }
        case .floatingPoint:
            if valueIndex < chunk.float64Values.count {
                cells.append(.floatingPoint(chunk.float64Values[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .decimal:
            if valueIndex < chunk.stringValues.count {
                cells.append(.decimal(chunk.stringValues[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .text:
            if valueIndex < chunk.stringValues.count {
                cells.append(.text(
                    chunk.stringValues[valueIndex],
                    truncated: isBitSet(chunk.truncatedBitmap, valueIndex)
                ))
            } else {
                cells.append(.null)
            }
        case .bytes:
            if valueIndex < chunk.binaryValues.count {
                cells.append(.bytes(
                    chunk.binaryValues[valueIndex],
                    truncated: isBitSet(chunk.truncatedBitmap, valueIndex)
                ))
            } else {
                cells.append(.null)
            }
        case .date:
            if valueIndex < chunk.stringValues.count {
                cells.append(.date(chunk.stringValues[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .dateTime:
            if valueIndex < chunk.stringValues.count {
                cells.append(.dateTime(chunk.stringValues[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .time:
            if valueIndex < chunk.stringValues.count {
                cells.append(.time(chunk.stringValues[valueIndex]))
            } else {
                cells.append(.null)
            }
        case .json:
            if valueIndex < chunk.stringValues.count {
                cells.append(.json(
                    chunk.stringValues[valueIndex],
                    truncated: isBitSet(chunk.truncatedBitmap, valueIndex)
                ))
            } else {
                cells.append(.null)
            }
        }
    }
    return cells
}

private func isBitSet(_ bitmap: Data, _ bit: Int) -> Bool {
    let byte = bit / 8
    guard byte < bitmap.count else { return false }
    return bitmap[bitmap.startIndex + byte] & (1 << (bit % 8)) != 0
}

func explorerTableOverview(_ record: TableOverviewRecord, table: ExplorerTable) -> ExplorerTableOverview {
    ExplorerTableOverview(
        table: table,
        columns: record.columns.map(explorerColumn),
        indexes: record.indexes.map {
            ExplorerTableIndex(
                name: $0.name,
                columns: $0.columns,
                isUnique: $0.isUnique,
                isPrimary: $0.isPrimary,
                indexType: $0.indexType,
                cardinality: $0.cardinality
            )
        },
        stats: ExplorerTableStats(
            engine: record.stats.engine,
            collation: record.stats.collation,
            comment: record.stats.comment,
            estimatedRows: record.stats.estimatedRows,
            dataLength: record.stats.dataLength,
            indexLength: record.stats.indexLength,
            createdAt: record.stats.createdAt,
            updatedAt: record.stats.updatedAt,
            dataFree: record.stats.dataFree,
            avgRowLength: record.stats.avgRowLength,
            rowFormat: record.stats.rowFormat,
            charset: record.stats.charset,
            autoIncrementNext: record.stats.autoIncrementNext
        )
    )
}

private func tableExportInput(_ request: ExplorerTableExportRequest) -> TableExportInput {
    TableExportInput(
        afterPrimaryKey: request.afterPrimaryKey.map {
            $0.map { PrimaryKeyValueInput(column: $0.column, value: $0.value) }
        },
        offset: UInt64(request.offset),
        pageSize: UInt32(request.pageSize)
    )
}

private func explorerPrimaryKeyValue(_ record: PrimaryKeyValueInput) -> ExplorerPrimaryKeyValue {
    ExplorerPrimaryKeyValue(column: record.column, value: record.value)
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
                value: $0.operator.requiresValue ? $0.value : nil,
                secondValue: $0.operator.requiresSecondValue ? $0.secondValue : nil
            )
        },
        defaultSort: nil
    )
}

private func explorerTableBrowsePreference(_ record: TableBrowsePreferenceRecord) -> ExplorerTableBrowsePreference {
    ExplorerTableBrowsePreference(
        filters: record.filters.map {
            ExplorerTableFilter(
                column: $0.column,
                operator: explorerFilterOperator($0.operator),
                value: $0.value,
                secondValue: $0.secondValue
            )
        },
        sort: record.sort.map {
            ExplorerTableSort(column: $0.column, direction: explorerSortDirection($0.direction))
        }
    )
}

private func tableBrowsePreferenceInput(_ preference: ExplorerTableBrowsePreference) -> TableBrowsePreferenceRecord {
    TableBrowsePreferenceRecord(
        filters: preference.filters.map {
            TableFilterInput(
                column: $0.column,
                operator: tableFilterOperator($0.operator),
                value: $0.operator.requiresValue ? $0.value : nil,
                secondValue: $0.operator.requiresSecondValue ? $0.secondValue : nil
            )
        },
        sort: preference.sort.map {
            TableSortInput(column: $0.column, direction: tableSortDirection($0.direction))
        }
    )
}

private func cellUpdateInput(_ command: ExplorerCellUpdate) -> CellUpdateInput {
    CellUpdateInput(
        targetColumn: command.targetColumn,
        primaryKeyValues: command.primaryKeyValues.map {
            PrimaryKeyValueInput(column: $0.column, value: $0.value)
        },
        newValue: command.newValue
    )
}

private func cellReadInput(
    targetColumn: String,
    primaryKeyValues: [ExplorerPrimaryKeyValue]
) -> CellReadInput {
    CellReadInput(
        targetColumn: targetColumn,
        primaryKeyValues: primaryKeyValues.map {
            PrimaryKeyValueInput(column: $0.column, value: $0.value)
        }
    )
}

private func rowDeleteInput(_ command: ExplorerRowDelete) -> RowDeleteInput {
    RowDeleteInput(
        rows: command.rows.map { row in
            RowDeleteRowInput(
                primaryKeyValues: row.map {
                    PrimaryKeyValueInput(column: $0.column, value: $0.value)
                }
            )
        }
    )
}

private func explorerTableBrowseRequest(_ input: TableBrowseInput) -> ExplorerTableBrowseRequest {
    ExplorerTableBrowseRequest(
        offset: Int(input.offset),
        pageSize: explorerBrowsePageSize(input.pageSize),
        sort: input.sort.map {
            ExplorerTableSort(column: $0.column, direction: explorerSortDirection($0.direction))
        },
        filters: input.filters.map {
            ExplorerTableFilter(
                column: $0.column,
                operator: explorerFilterOperator($0.operator),
                value: $0.value,
                secondValue: $0.secondValue
            )
        }
    )
}

private func explorerBrowsePageSize(_ value: BrowsePageSize) -> ExplorerBrowsePageSize {
    switch value {
    case .twentyFive: .twentyFive
    case .fifty: .fifty
    case .oneHundred: .oneHundred
    case .twoHundred: .twoHundred
    }
}

private func explorerSortDirection(_ value: TableSortDirection) -> ExplorerTableSortDirection {
    switch value {
    case .ascending: .ascending
    case .descending: .descending
    }
}

private func explorerFilterOperator(_ value: TableFilterOperator) -> ExplorerTableFilterOperator {
    switch value {
    case .contains: .contains
    case .doesNotContain: .doesNotContain
    case .startsWith: .startsWith
    case .doesNotStartWith: .doesNotStartWith
    case .endsWith: .endsWith
    case .doesNotEndWith: .doesNotEndWith
    case .matchesRegex: .matchesRegex
    case .doesNotMatchRegex: .doesNotMatchRegex
    case .equal: .equal
    case .notEqual: .notEqual
    case .in: .inList
    case .notIn: .notInList
    case .greaterThan: .greaterThan
    case .greaterOrEqual: .greaterOrEqual
    case .lessThan: .lessThan
    case .lessOrEqual: .lessOrEqual
    case .between: .between
    case .notBetween: .notBetween
    case .isEmpty: .isEmpty
    case .isNotEmpty: .isNotEmpty
    case .isTrue: .isTrue
    case .isFalse: .isFalse
    case .jsonContains: .jsonContains
    case .jsonDoesNotContain: .jsonDoesNotContain
    case .hasJsonPath: .hasJsonPath
    case .doesNotHaveJsonPath: .doesNotHaveJsonPath
    case .isNull: .isNull
    case .isNotNull: .isNotNull
    }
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
    case .doesNotContain: .doesNotContain
    case .startsWith: .startsWith
    case .doesNotStartWith: .doesNotStartWith
    case .endsWith: .endsWith
    case .doesNotEndWith: .doesNotEndWith
    case .matchesRegex: .matchesRegex
    case .doesNotMatchRegex: .doesNotMatchRegex
    case .equal: .equal
    case .notEqual: .notEqual
    case .inList: .in
    case .notInList: .notIn
    case .greaterThan: .greaterThan
    case .greaterOrEqual: .greaterOrEqual
    case .lessThan: .lessThan
    case .lessOrEqual: .lessOrEqual
    case .between: .between
    case .notBetween: .notBetween
    case .isEmpty: .isEmpty
    case .isNotEmpty: .isNotEmpty
    case .isTrue: .isTrue
    case .isFalse: .isFalse
    case .jsonContains: .jsonContains
    case .jsonDoesNotContain: .jsonDoesNotContain
    case .hasJsonPath: .hasJsonPath
    case .doesNotHaveJsonPath: .doesNotHaveJsonPath
    case .isNull: .isNull
    case .isNotNull: .isNotNull
    }
}

private func profileEngine(_ value: ExplorerDatabaseEngine) -> ProfileEngine {
    switch value {
    case .mySQL: .mySql
    case .d1: .d1
    }
}

private func explorerDatabaseEngine(_ value: ProfileEngine) -> ExplorerDatabaseEngine {
    switch value {
    case .mySql: .mySQL
    case .d1: .d1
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
        browse: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        browseInSession: { _, _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        restoreTableSession: { _, _ in throw ExplorerClientError.bindingsUnavailable },
        clearTableSession: { _ in throw ExplorerClientError.bindingsUnavailable },
        updateCell: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        readCell: { _, _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        deleteRows: { _, _, _ in throw ExplorerClientError.bindingsUnavailable },
        overview: { _ in throw ExplorerClientError.bindingsUnavailable },
        createTableSQL: { _ in throw ExplorerClientError.bindingsUnavailable }
    )
}
