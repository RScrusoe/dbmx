import Foundation

/// The database engine behind a saved connection profile.
public enum ExplorerDatabaseEngine: String, CaseIterable, Sendable, Equatable, Identifiable {
    case mySQL
    case d1

    public var id: String { rawValue }
    public var displayName: String { self == .mySQL ? "MySQL" : "Cloudflare D1" }
}

/// A saved connection profile. Credentials are deliberately excluded.
public struct ExplorerProfile: Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let host: String
    public let port: Int
    public let username: String
    public let accessMode: ExplorerAccessMode
    public let tlsMode: ExplorerTLSMode
    public let defaultDatabase: String?
    /// Optional one-level grouping label shown in the connection sidebar.
    public let folder: String?
    /// For D1 profiles, `defaultDatabase` is the D1 database name.
    public let engine: ExplorerDatabaseEngine
    public let d1AccountID: String?

    public init(
        id: String,
        name: String,
        host: String,
        port: Int,
        username: String,
        accessMode: ExplorerAccessMode,
        tlsMode: ExplorerTLSMode,
        defaultDatabase: String? = nil,
        folder: String? = nil,
        engine: ExplorerDatabaseEngine = .mySQL,
        d1AccountID: String? = nil
    ) {
        self.id = id
        self.name = name
        self.host = host
        self.port = port
        self.username = username
        self.accessMode = accessMode
        self.tlsMode = tlsMode
        self.defaultDatabase = defaultDatabase
        self.folder = folder
        self.engine = engine
        self.d1AccountID = d1AccountID
    }
}

/// An editable profile including local-prototype credentials.
///
/// Do not log, serialize, or retain this value after a save/test operation.
public struct ExplorerProfileDraft: Sendable, Equatable, CustomStringConvertible, CustomDebugStringConvertible {
    public var id: String?
    public var name: String
    public var host: String
    public var port: String
    public var username: String
    public var password: String
    public var replaceSavedPassword: Bool
    public var accessMode: ExplorerAccessMode
    public var tlsMode: ExplorerTLSMode
    public var defaultDatabase: String
    public var folder: String
    public var engine: ExplorerDatabaseEngine
    public var d1AccountID: String

    public init(
        id: String? = nil,
        name: String = "",
        host: String = "",
        port: String = "3306",
        username: String = "",
        password: String = "",
        replaceSavedPassword: Bool = true,
        accessMode: ExplorerAccessMode = .readOnly,
        tlsMode: ExplorerTLSMode = .preferred,
        defaultDatabase: String = "",
        folder: String = "",
        engine: ExplorerDatabaseEngine = .mySQL,
        d1AccountID: String = ""
    ) {
        self.id = id
        self.name = name
        self.host = host
        self.port = port
        self.username = username
        self.password = password
        self.replaceSavedPassword = replaceSavedPassword
        self.accessMode = accessMode
        self.tlsMode = tlsMode
        self.defaultDatabase = defaultDatabase
        self.folder = folder
        self.engine = engine
        self.d1AccountID = d1AccountID
    }

    public init(profile: ExplorerProfile) {
        self.init(
            id: profile.id,
            name: profile.name,
            host: profile.host,
            port: String(profile.port),
            username: profile.username,
            replaceSavedPassword: false,
            accessMode: profile.accessMode,
            tlsMode: profile.tlsMode,
            defaultDatabase: profile.defaultDatabase ?? "",
            folder: profile.folder ?? "",
            engine: profile.engine,
            d1AccountID: profile.d1AccountID ?? ""
        )
    }

    public var description: String { "ExplorerProfileDraft(<redacted>)" }
    public var debugDescription: String { description }
}

public enum ExplorerAccessMode: String, CaseIterable, Sendable, Equatable, Identifiable {
    case readOnly
    case readWrite

    public var id: String { rawValue }
    public var displayName: String { self == .readOnly ? "Read only" : "Read/write" }
}

public enum ExplorerTLSMode: String, CaseIterable, Sendable, Equatable, Identifiable {
    case preferred
    case required
    case disabled

    public var id: String { rawValue }
    public var displayName: String { rawValue.capitalized }
}

public struct ExplorerDatabase: Identifiable, Sendable, Equatable, Hashable {
    public let profileID: String
    public let name: String

    public init(profileID: String, name: String) {
        self.profileID = profileID
        self.name = name
    }

    public var id: String { "\(profileID):\(name)" }
}

public struct ExplorerTable: Identifiable, Sendable, Equatable, Hashable {
    public let database: ExplorerDatabase
    public let name: String

    public init(database: ExplorerDatabase, name: String) {
        self.database = database
        self.name = name
    }

    public var id: String { "\(database.id):\(name)" }
}

/// One durable quick-connect destination returned by the Rust navigation
/// memory. The profile/database pair is unique; table is its latest landing
/// point.
public struct ExplorerRecentQuickConnect: Sendable, Equatable, Hashable {
    public let profileID: String
    public let databaseName: String
    public let tableName: String

    public init(profileID: String, databaseName: String, tableName: String) {
        self.profileID = profileID
        self.databaseName = databaseName
        self.tableName = tableName
    }
}

/// One durable visited-table destination behind the palette's Recent Tables
/// route. The full profile/database/table triple is unique; revisits promote
/// it to the front of the global LRU.
public struct ExplorerRecentVisitedTable: Sendable, Equatable, Hashable {
    public let profileID: String
    public let databaseName: String
    public let tableName: String

    public init(profileID: String, databaseName: String, tableName: String) {
        self.profileID = profileID
        self.databaseName = databaseName
        self.tableName = tableName
    }

    public var table: ExplorerTable {
        ExplorerTable(
            database: ExplorerDatabase(profileID: profileID, name: databaseName),
            name: tableName
        )
    }
}

/// A bounded catalog snapshot. `hasMore` makes truncation explicit so the UI
/// can guide the user to refine a search instead of implying an incomplete
/// list is exhaustive.
public struct ExplorerCatalogResult<Item: Sendable & Equatable>: Sendable, Equatable {
    public let items: [Item]
    public let hasMore: Bool

    public init(items: [Item], hasMore: Bool) {
        self.items = items
        self.hasMore = hasMore
    }
}

public struct ExplorerColumn: Identifiable, Sendable, Equatable {
    public let name: String
    public let type: String
    public let isNullable: Bool
    public let isPrimaryKey: Bool
    /// Raw MySQL `information_schema.columns.column_key` value. Keeping it
    /// intact lets the overview distinguish unique and non-unique indexes.
    public let columnKey: String
    public let isAutoIncrement: Bool

    public init(
        name: String,
        type: String,
        isNullable: Bool,
        isPrimaryKey: Bool = false,
        columnKey: String = "",
        isAutoIncrement: Bool = false
    ) {
        self.name = name
        self.type = type
        self.isNullable = isNullable
        self.isPrimaryKey = isPrimaryKey
        self.columnKey = columnKey
        self.isAutoIncrement = isAutoIncrement
    }

    public var id: String { name }
}

public struct ExplorerTableIndex: Identifiable, Sendable, Equatable {
    public let name: String
    public let columns: [String]
    public let isUnique: Bool
    public let isPrimary: Bool
    public let indexType: String
    public let cardinality: UInt64?

    public init(
        name: String,
        columns: [String],
        isUnique: Bool,
        isPrimary: Bool,
        indexType: String,
        cardinality: UInt64? = nil
    ) {
        self.name = name
        self.columns = columns
        self.isUnique = isUnique
        self.isPrimary = isPrimary
        self.indexType = indexType
        self.cardinality = cardinality
    }
    public var id: String { name }
}

/// One SQL autocomplete suggestion.
public struct ExplorerSQLCompletion: Sendable, Equatable, Hashable {
    public enum Kind: Sendable, Equatable, Hashable {
        case keyword
        case table
        case column
    }

    public let kind: Kind
    public let label: String
    public let detail: String

    public init(kind: Kind, label: String, detail: String) {
        self.kind = kind
        self.label = label
        self.detail = detail
    }
}

public struct ExplorerTableStats: Sendable, Equatable {
    public let engine: String?
    public let collation: String?
    public let comment: String?
    public let estimatedRows: UInt64?
    public let dataLength: UInt64?
    public let indexLength: UInt64?
    public let createdAt: String?
    public let updatedAt: String?
    public let dataFree: UInt64?
    public let avgRowLength: UInt64?
    public let rowFormat: String?
    public let charset: String?
    public let autoIncrementNext: UInt64?

    public init(
        engine: String? = nil,
        collation: String? = nil,
        comment: String? = nil,
        estimatedRows: UInt64? = nil,
        dataLength: UInt64? = nil,
        indexLength: UInt64? = nil,
        createdAt: String? = nil,
        updatedAt: String? = nil,
        dataFree: UInt64? = nil,
        avgRowLength: UInt64? = nil,
        rowFormat: String? = nil,
        charset: String? = nil,
        autoIncrementNext: UInt64? = nil
    ) {
        self.engine = engine
        self.collation = collation
        self.comment = comment
        self.estimatedRows = estimatedRows
        self.dataLength = dataLength
        self.indexLength = indexLength
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.dataFree = dataFree
        self.avgRowLength = avgRowLength
        self.rowFormat = rowFormat
        self.charset = charset
        self.autoIncrementNext = autoIncrementNext
    }

    public var totalSize: UInt64? {
        guard let dataLength, let indexLength else { return nil }
        return dataLength + indexLength
    }
}

public struct ExplorerTableOverview: Sendable, Equatable {
    public let table: ExplorerTable
    public let columns: [ExplorerColumn]
    public let indexes: [ExplorerTableIndex]
    public let stats: ExplorerTableStats

    public init(
        table: ExplorerTable,
        columns: [ExplorerColumn],
        indexes: [ExplorerTableIndex],
        stats: ExplorerTableStats
    ) {
        self.table = table
        self.columns = columns
        self.indexes = indexes
        self.stats = stats
    }
}

/// A typed value returned by a bounded table page.
///
/// The Rust connector keeps the database type through this boundary. The
/// visible grid can ask for `displayText`, while exporters and row identity
/// code can use the original typed value without reparsing a display string.
public enum ExplorerTableCell: Sendable, Equatable, Hashable {
    case null
    case boolean(Bool)
    case signedInteger(Int64)
    case unsignedInteger(UInt64)
    case floatingPoint(Double)
    case decimal(String)
    case text(String, truncated: Bool)
    case bytes(Data, truncated: Bool)
    case date(String)
    case dateTime(String)
    case time(String)
    case json(String, truncated: Bool)

    public var isNull: Bool {
        if case .null = self { return true }
        return false
    }

    public var displayText: String {
        switch self {
        case .null: "NULL"
        case let .boolean(value): value ? "1" : "0"
        case let .signedInteger(value): String(value)
        case let .unsignedInteger(value): String(value)
        case let .floatingPoint(value): String(value)
        case let .decimal(value), let .date(value), let .dateTime(value), let .time(value): value
        case let .text(value, _), let .json(value, _): value
        case let .bytes(value, _): Self.hexString(value)
        }
    }

    /// Bounded values are previewed at the connector boundary. This mirrors
    /// the existing inspector behavior without requiring another round trip
    /// for ordinary scalar cells.
    public var isPreviewLikelyTruncated: Bool {
        switch self {
        case let .text(_, truncated), let .json(_, truncated): truncated
        case let .bytes(_, truncated): truncated
        default: false
        }
    }

    private static let lowercaseHexByteFragments: [String] = (0..<256).map { String(format: "%02x", $0) }

    private static func hexString(_ data: Data) -> String {
        guard !data.isEmpty else { return "0x" }
        var utf8: [UInt8] = Array("0x".utf8)
        utf8.reserveCapacity(2 + data.count * 2)
        for byte in data {
            utf8.append(contentsOf: lowercaseHexByteFragments[Int(byte)].utf8)
        }
        return String(decoding: utf8, as: UTF8.self)
    }
}

/// One ordered primary-key component used to identify a row for a cell edit.
public struct ExplorerPrimaryKeyValue: Sendable, Equatable {
    public let column: String
    public let value: String

    public init(column: String, value: String) {
        self.column = column
        self.value = value
    }
}

/// Typed cell-update command. A nil `newValue` writes SQL NULL.
public struct ExplorerCellUpdate: Sendable, Equatable {
    public let targetColumn: String
    public let primaryKeyValues: [ExplorerPrimaryKeyValue]
    public let newValue: String?

    public init(
        targetColumn: String,
        primaryKeyValues: [ExplorerPrimaryKeyValue],
        newValue: String?
    ) {
        self.targetColumn = targetColumn
        self.primaryKeyValues = primaryKeyValues
        self.newValue = newValue
    }
}

/// Typed row-delete command. Each entry is one row's complete, ordered
/// primary-key identity.
public struct ExplorerRowDelete: Sendable, Equatable {
    public let rows: [[ExplorerPrimaryKeyValue]]

    public init(rows: [[ExplorerPrimaryKeyValue]]) {
        self.rows = rows
    }
}

/// One immutable, already-bounded page ready for a native table view.
public struct ExplorerTableSnapshot: Sendable, Equatable {
    public let table: ExplorerTable
    public let columns: [ExplorerColumn]
    public let cells: [[ExplorerTableCell]]
    public let offset: Int
    public let hasMore: Bool
    /// Engine-side fingerprint of the column layout this page was built from.
    /// A session-cache probe returning the same generation means the retained
    /// page is still current without transferring it again.
    public let schemaGeneration: UInt64
    public let loadedAt: Date

    /// Compatibility display projection for callers that only need strings.
    /// New table/grid code should retain `cells` and format only at its final
    /// rendering or export edge.
    public var rows: [[String]] {
        cells.map { $0.map(\.displayText) }
    }

    public init(
        table: ExplorerTable,
        columns: [ExplorerColumn],
        rows: [[String]],
        offset: Int,
        hasMore: Bool,
        schemaGeneration: UInt64 = 0,
        loadedAt: Date = .now
    ) {
        self.table = table
        self.columns = columns
        self.cells = rows.map { row in row.map(Self.cellFromDisplayText) }
        self.offset = offset
        self.hasMore = hasMore
        self.schemaGeneration = schemaGeneration
        self.loadedAt = loadedAt
    }

    public init(
        table: ExplorerTable,
        columns: [ExplorerColumn],
        cells: [[ExplorerTableCell]],
        offset: Int,
        hasMore: Bool,
        schemaGeneration: UInt64 = 0,
        loadedAt: Date = .now
    ) {
        self.table = table
        self.columns = columns
        self.cells = cells
        self.offset = offset
        self.hasMore = hasMore
        self.schemaGeneration = schemaGeneration
        self.loadedAt = loadedAt
    }

    /// Returns the same bounded page with one visible cell replaced locally.
    ///
    /// Cell writes invalidate the retained Rust page cache, but the UI should
    /// not blank or reload the whole page while that write is in flight. The
    /// next explicit refresh (or revisit after cache invalidation) still
    /// obtains authoritative server values.
    public func replacingCell(row: Int, column: Int, with value: String?) -> ExplorerTableSnapshot {
        guard cells.indices.contains(row), cells[row].indices.contains(column) else { return self }
        var updatedCells = cells
        updatedCells[row][column] = value == nil ? .null : .text(value ?? "", truncated: false)
        return ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: updatedCells,
            offset: offset,
            hasMore: hasMore,
            schemaGeneration: schemaGeneration,
            loadedAt: .now
        )
    }

    /// Returns the same bounded page with the given rows removed locally.
    ///
    /// Deletes invalidate the retained Rust page cache, but the UI should not
    /// blank or reload the whole page while the delete is in flight. The next
    /// explicit refresh (or revisit after cache invalidation) still obtains
    /// authoritative server values.
    public func removingRows(at indexes: IndexSet) -> ExplorerTableSnapshot {
        let updatedCells = cells.enumerated().filter { !indexes.contains($0.offset) }.map(\.element)
        return ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: updatedCells,
            offset: offset,
            hasMore: hasMore,
            schemaGeneration: schemaGeneration,
            loadedAt: .now
        )
    }

    private static func cellFromDisplayText(_ value: String) -> ExplorerTableCell {
        value == "NULL" ? .null : .text(value, truncated: false)
    }
}

/// The bounded page sizes available in the native table browser.
///
/// This stays separate from the generated FFI enum so application and UI tests
/// do not need to depend on generated binding spellings.
public enum ExplorerBrowsePageSize: Int, CaseIterable, Sendable, Equatable, Hashable, Identifiable {
    case twentyFive = 25
    case fifty = 50
    case oneHundred = 100
    case twoHundred = 200

    public var id: Int { rawValue }
    public var rowCount: Int { rawValue }
    public var displayName: String { "\(rawValue) rows" }
}

public enum ExplorerTableSortDirection: String, CaseIterable, Sendable, Equatable, Hashable, Identifiable {
    case ascending
    case descending

    public var id: String { rawValue }
    public var displayName: String { self == .ascending ? "Ascending" : "Descending" }
}

/// Scope of the grid's active single-column sort (F-025).
public enum ExplorerTableSortScope: String, CaseIterable, Sendable, Equatable, Hashable, Identifiable {
    case database
    case currentPage

    public var id: String { rawValue }
    public var displayName: String { self == .database ? "Database" : "Current Page" }
}

public enum ExplorerTableFilterOperator: String, CaseIterable, Sendable, Equatable, Hashable, Identifiable {
    case contains
    case doesNotContain
    case startsWith
    case doesNotStartWith
    case endsWith
    case doesNotEndWith
    case matchesRegex
    case doesNotMatchRegex
    case equal
    case notEqual
    case inList
    case notInList
    case greaterThan
    case greaterOrEqual
    case lessThan
    case lessOrEqual
    case between
    case notBetween
    case isEmpty
    case isNotEmpty
    case isTrue
    case isFalse
    case jsonContains
    case jsonDoesNotContain
    case hasJsonPath
    case doesNotHaveJsonPath
    case isNull
    case isNotNull

    public var id: String { rawValue }
    public var displayName: String {
        switch self {
        case .contains: "Contains"
        case .doesNotContain: "Does not contain"
        case .startsWith: "Starts with"
        case .doesNotStartWith: "Does not start with"
        case .endsWith: "Ends with"
        case .doesNotEndWith: "Does not end with"
        case .matchesRegex: "Matches regular expression"
        case .doesNotMatchRegex: "Does not match regular expression"
        case .equal: "Equals"
        case .notEqual: "Does not equal"
        case .inList: "In list"
        case .notInList: "Not in list"
        case .greaterThan: "Greater than"
        case .greaterOrEqual: "Greater than or equal"
        case .lessThan: "Less than"
        case .lessOrEqual: "Less than or equal"
        case .between: "Between"
        case .notBetween: "Not between"
        case .isEmpty: "Is empty"
        case .isNotEmpty: "Is not empty"
        case .isTrue: "Is true"
        case .isFalse: "Is false"
        case .jsonContains: "Contains JSON value"
        case .jsonDoesNotContain: "Does not contain JSON value"
        case .hasJsonPath: "Has JSON path"
        case .doesNotHaveJsonPath: "Does not have JSON path"
        case .isNull: "Is null"
        case .isNotNull: "Is not null"
        }
    }

    public var requiresValue: Bool {
        switch self {
        case .isNull, .isNotNull, .isEmpty, .isNotEmpty, .isTrue, .isFalse: false
        default: true
        }
    }

    public var requiresSecondValue: Bool { self == .between || self == .notBetween }
}

public struct ExplorerTableSort: Sendable, Equatable, Hashable {
    public let column: String
    public let direction: ExplorerTableSortDirection

    public init(column: String, direction: ExplorerTableSortDirection) {
        self.column = column
        self.direction = direction
    }
}

public struct ExplorerTableFilter: Sendable, Equatable, Hashable {
    public let column: String
    public let `operator`: ExplorerTableFilterOperator
    public let value: String?
    public let secondValue: String?

    public init(column: String, operator: ExplorerTableFilterOperator, value: String?, secondValue: String? = nil) {
        self.column = column
        self.`operator` = `operator`
        self.value = value
        self.secondValue = secondValue
    }
}

/// A table's durable last-used filters and sort, restored on fresh opens so
/// previously applied browse state survives relaunches.
public struct ExplorerTableBrowsePreference: Sendable, Equatable {
    public let filters: [ExplorerTableFilter]
    public let sort: ExplorerTableSort?

    public init(filters: [ExplorerTableFilter], sort: ExplorerTableSort?) {
        self.filters = filters
        self.sort = sort
    }
}

/// One complete, cacheable browse request. Changing any value produces a
/// distinct immutable page and never reuses rows from a different query.
public struct ExplorerTableBrowseRequest: Sendable, Equatable, Hashable {
    public let offset: Int
    public let pageSize: ExplorerBrowsePageSize
    public let sort: ExplorerTableSort?
    public let filters: [ExplorerTableFilter]

    /// Source-compatible convenience for callers that still display one row.
    /// New callers should use `filters`; the Rust boundary combines them with AND.
    public var filter: ExplorerTableFilter? { filters.first }

    public init(
        offset: Int = 0,
        pageSize: ExplorerBrowsePageSize = .twentyFive,
        sort: ExplorerTableSort? = nil,
        filters: [ExplorerTableFilter] = []
    ) {
        self.offset = max(0, offset)
        self.pageSize = pageSize
        self.sort = sort
        self.filters = filters
    }

    public init(
        offset: Int = 0,
        pageSize: ExplorerBrowsePageSize = .twentyFive,
        sort: ExplorerTableSort? = nil,
        filter: ExplorerTableFilter?
    ) {
        self.init(offset: offset, pageSize: pageSize, sort: sort, filters: filter.map { [$0] } ?? [])
    }
}

/// The latest successful browse request and page for one table in one tab.
/// This is process-session state only; it is never persisted to SQLite.
public struct ExplorerTableSessionState: Sendable, Equatable {
    public let request: ExplorerTableBrowseRequest
    public let snapshot: ExplorerTableSnapshot

    public init(request: ExplorerTableBrowseRequest, snapshot: ExplorerTableSnapshot) {
        self.request = request
        self.snapshot = snapshot
    }
}

/// A shared, process-lifetime LRU cache for the database and table catalog.
///
/// Catalog metadata is deliberately not persisted. A database search can
/// return thousands of names, so it shares one byte budget with table lists
/// instead of allowing two independently unbounded dictionaries to grow.
struct ExplorerCatalogCache: Sendable {
    static let defaultMaximumBytes = 128 * 1024 * 1024

    enum Key: Hashable, Sendable {
        /// One full, bounded (at most 5,000) database catalog per profile.
        /// Search phrases are intentionally never cache keys: they filter this
        /// in-memory snapshot, so typing is network-free.
        case databases(profileID: String)
        case tables(database: ExplorerDatabase)
    }

    struct Mutation: Sendable, Equatable {
        let stored: Bool
        let evictedEntryCount: Int
    }

    private enum Value: Sendable {
        case databases(ExplorerCatalogResult<ExplorerDatabase>)
        case tables(ExplorerCatalogResult<ExplorerTable>)
    }

    private struct Entry: Sendable {
        let value: Value
        let byteCount: Int
        var lastUsed: UInt64
    }

    private let maximumBytes: Int
    private var entries: [Key: Entry] = [:]
    private var storedBytes = 0
    private var usageCounter: UInt64 = 0

    init(maximumBytes: Int = ExplorerCatalogCache.defaultMaximumBytes) {
        self.maximumBytes = max(0, maximumBytes)
    }

    var byteCount: Int { storedBytes }
    var count: Int { entries.count }

    mutating func databases(for profileID: String) -> ExplorerCatalogResult<ExplorerDatabase>? {
        let key = Key.databases(profileID: profileID)
        guard let value = value(for: key), case let .databases(values) = value else { return nil }
        return values
    }

    mutating func tables(for database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        let key = Key.tables(database: database)
        guard let value = value(for: key), case let .tables(values) = value else { return nil }
        return values
    }

    @discardableResult
    mutating func insertDatabases(
        _ databases: ExplorerCatalogResult<ExplorerDatabase>,
        profileID: String
    ) -> Mutation {
        insert(.databases(databases), for: .databases(profileID: profileID))
    }

    @discardableResult
    mutating func insertTables(
        _ tables: ExplorerCatalogResult<ExplorerTable>,
        database: ExplorerDatabase
    ) -> Mutation {
        insert(.tables(tables), for: .tables(database: database))
    }

    mutating func removeAll() {
        entries.removeAll(keepingCapacity: true)
        storedBytes = 0
    }

    mutating func removeAll(forProfileID profileID: String) {
        let keys = entries.keys.filter { key in
            switch key {
            case let .databases(cachedProfileID): cachedProfileID == profileID
            case let .tables(database): database.profileID == profileID
            }
        }
        for key in keys { removeValue(for: key) }
    }

    private mutating func value(for key: Key) -> Value? {
        guard entries[key] != nil else { return nil }
        let usage = nextUsage()
        entries[key]?.lastUsed = usage
        return entries[key]?.value
    }

    @discardableResult
    private mutating func insert(_ value: Value, for key: Key) -> Mutation {
        removeValue(for: key)
        let estimatedBytes = Self.estimatedByteCount(of: value, key: key)
        guard estimatedBytes <= maximumBytes else {
            return Mutation(stored: false, evictedEntryCount: 0)
        }

        var evictedEntryCount = 0
        while storedBytes + estimatedBytes > maximumBytes, let victim = leastRecentlyUsedKey() {
            removeValue(for: victim)
            evictedEntryCount += 1
        }

        entries[key] = Entry(value: value, byteCount: estimatedBytes, lastUsed: nextUsage())
        storedBytes += estimatedBytes
        return Mutation(stored: true, evictedEntryCount: evictedEntryCount)
    }

    private mutating func removeValue(for key: Key) {
        guard let removed = entries.removeValue(forKey: key) else { return }
        storedBytes -= removed.byteCount
    }

    private mutating func nextUsage() -> UInt64 {
        usageCounter &+= 1
        return usageCounter
    }

    private func leastRecentlyUsedKey() -> Key? {
        entries.min { $0.value.lastUsed < $1.value.lastUsed }?.key
    }

    private static func estimatedByteCount(of value: Value, key: Key) -> Int {
        let stringOverhead = 32
        let arrayOverhead = 24
        let keyBytes: Int = switch key {
        case let .databases(profileID):
            profileID.utf8.count + stringOverhead
        case let .tables(database):
            database.profileID.utf8.count + database.name.utf8.count + (2 * stringOverhead)
        }
        let valuesBytes: Int = switch value {
        case let .databases(catalog):
            catalog.items.reduce(arrayOverhead) { partial, database in
                partial + database.profileID.utf8.count + database.name.utf8.count + (2 * stringOverhead)
            } + 1
        case let .tables(catalog):
            catalog.items.reduce(arrayOverhead) { partial, table in
                partial + table.database.profileID.utf8.count + table.database.name.utf8.count
                    + table.name.utf8.count + (3 * stringOverhead)
            } + 1
        }
        return keyBytes + valuesBytes + 128
    }
}

/// Stable UI-facing errors. Generated binding and driver details stay private.
public enum ExplorerClientError: Error, Sendable, Equatable {
    case bindingsUnavailable
    case validation(message: String)
    case connection(message: String)
    case operation(message: String)
    case readOnly
}

extension ExplorerClientError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .bindingsUnavailable:
            "The embedded database explorer is unavailable."
        case let .validation(message), let .connection(message), let .operation(message):
            message
        case .readOnly:
            "This connection profile is read-only."
        }
    }
}

/// One bounded request for a page of complete row values, for a
/// complete-table export.
///
/// `afterPrimaryKey` is an exclusive lower bound in primary-key order, so an
/// export walks the table forward instead of by row offset and cannot repeat or
/// skip a row while the table is being written to. `offset` applies only to a
/// table with no primary key, where the engine returns no cursor.
public struct ExplorerTableExportRequest: Sendable, Equatable {
    public let afterPrimaryKey: [ExplorerPrimaryKeyValue]?
    public let offset: Int
    public let pageSize: Int

    public init(
        afterPrimaryKey: [ExplorerPrimaryKeyValue]? = nil,
        offset: Int = 0,
        pageSize: Int = 200
    ) {
        self.afterPrimaryKey = afterPrimaryKey
        self.offset = offset
        self.pageSize = pageSize
    }
}

/// One bounded page of complete row values.
///
/// Values are whole, never the grid's bounded previews, and `nextPrimaryKey`
/// is where the following page starts. It is `nil` once the table is
/// exhausted, and `nil` for every page of a table with no primary key.
public struct ExplorerTableExportPage: Sendable, Equatable {
    public let table: ExplorerTable
    public let columns: [ExplorerColumn]
    public let cells: [[ExplorerTableCell]]
    public let hasMore: Bool
    public let nextPrimaryKey: [ExplorerPrimaryKeyValue]?

    public init(
        table: ExplorerTable,
        columns: [ExplorerColumn],
        cells: [[ExplorerTableCell]],
        hasMore: Bool,
        nextPrimaryKey: [ExplorerPrimaryKeyValue]?
    ) {
        self.table = table
        self.columns = columns
        self.cells = cells
        self.hasMore = hasMore
        self.nextPrimaryKey = nextPrimaryKey
    }

    /// A row-rendering view of this page. Only the row formatters consume it;
    /// nothing may read `offset` from it, because an export page is positioned
    /// by its primary-key cursor rather than by row number.
    public var asSnapshot: ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: cells,
            offset: 0,
            hasMore: hasMore
        )
    }
}

/// A single, injectable application boundary for explorer commands.
/// How many rows the current browse filters match in total.
public struct ExplorerRowCount: Sendable, Equatable {
    public let value: UInt64
    /// `false` when `value` is an optimizer estimate rather than a measured
    /// count. Presentation must mark an estimate as approximate.
    public let isExact: Bool

    public init(value: UInt64, isExact: Bool) {
        self.value = value
        self.isExact = isExact
    }
}

/// Outcome of one idle-only usage-retention pass: rows deleted under the
/// 90-day/20 MiB caps plus the estimated bytes reclaimed.
public struct UsageCleanupResult: Sendable, Equatable {
    public let rowsDeleted: UInt64
    public let bytesReclaimedEstimate: UInt64

    public init(rowsDeleted: UInt64, bytesReclaimedEstimate: UInt64) {
        self.rowsDeleted = rowsDeleted
        self.bytesReclaimedEstimate = bytesReclaimedEstimate
    }
}

public protocol ExplorerClient: Sendable {
    func profiles() async throws -> [ExplorerProfile]
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile
    func delete(profileID: String) async throws
    func test(profile: ExplorerProfileDraft) async throws
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase>
    /// Returns a process-memory catalog immediately when this client already
    /// has one. `nil` means the caller should use the async fetch path.
    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>?
    /// Returns a process-memory table catalog for one database without any
    /// network I/O. `nil` means that catalog was never loaded this session.
    func cachedTables(
        in database: ExplorerDatabase
    ) -> ExplorerCatalogResult<ExplorerTable>?
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase?
    func recentDatabases(profileID: String) async throws -> [String]
    func recordRecentDatabase(profileID: String, database: String) async throws
    func recentQuickConnects() async throws -> [ExplorerRecentQuickConnect]
    func recordRecentQuickConnect(profileID: String, database: String, table: String) async throws
    func recentVisitedTables() async throws -> [ExplorerRecentVisitedTable]
    func recordRecentVisitedTable(profileID: String, database: String, table: String) async throws
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable>
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot
    /// Renders the bounded SQL for the currently displayed browse page,
    /// including its filters, ordering, limit, and offset.
    func browseSQL(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        columns: [ExplorerColumn]
    ) async throws -> String
    /// Estimates the rows the request's filters match in total, ignoring its
    /// page size, offset, and sort. This is the estimate-first default behind
    /// the browse footer: cheap on any table size, always marked approximate.
    /// Callers treat a thrown error as "no count".
    func estimateRowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount
    /// Counts the rows the request's filters match in total, ignoring its page
    /// size, offset, and sort. This is the on-demand exact path behind the
    /// footer's "Get exact count" action. Callers treat a thrown error as
    /// "no count".
    func rowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount
    /// Loads a page through the Rust process cache for one tab. Implementations
    /// that do not have a native session cache fall back to the ordinary browse
    /// operation, which keeps fixture clients source-compatible.
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot
    /// Reports whether the engine's tab-scoped cache already holds a page for
    /// this exact request. `nil` means no matching snapshot; a generation lets
    /// a caller that retains that snapshot skip the next page transfer.
    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64?
    func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState?
    func clearTableSession(sessionID: String) async throws
    func updateCell(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws
    /// Loads the complete value for one cell. Browse snapshots may contain
    /// only a bounded preview, so callers use this only for focused editing
    /// and inspection.
    func readCell(
        table: ExplorerTable,
        sessionID: String,
        targetColumn: String,
        primaryKeyValues: [ExplorerPrimaryKeyValue]
    ) async throws -> String?
    /// Deletes one or more rows identified by their complete primary-key
    /// values. Returns the number of rows actually deleted.
    func deleteRows(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> UInt64
    /// Renders the exact UPDATE a cell save would execute, for confirmation.
    func previewCellUpdate(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws -> String
    /// Renders the exact per-row DELETE statements, in execution order.
    func previewRowDelete(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> [String]
    func overview(table: ExplorerTable) async throws -> ExplorerTableOverview
    func createTableSQL(table: ExplorerTable) async throws -> String
    /// Loads one page of complete row values for a complete-table export.
    ///
    /// Deliberately not `browse`: an export must not receive the grid's
    /// bounded previews, and it must page forward by primary key so a table
    /// being written to cannot make it repeat or skip a row.
    func exportPage(
        table: ExplorerTable,
        request: ExplorerTableExportRequest
    ) async throws -> ExplorerTableExportPage
    /// Executes one validated, bounded ad-hoc read statement against the
    /// table's database and returns one bounded result snapshot.
    func executeQuery(
        profileID: String,
        database: String,
        sql: String,
        rowLimit: Int
    ) async throws -> ExplorerTableSnapshot
    /// Computes schema-aware SQL suggestions for the editor at `caret`
    /// (a UTF-8 byte offset into `sql`). `activeTable` is the browsed table,
    /// previewed while the statement names no table yet.
    func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion]
    /// Reads one durable, non-secret application setting. `nil` means unset.
    func readAppSetting(key: String) async throws -> String?
    /// Persists one durable, non-secret application setting. Callers batch
    /// writes off the UI path.
    func writeAppSetting(key: String, value: String) async throws
    /// Reads the durable connect timeout override in seconds. `nil` means
    /// unset, so the connector applies its own default.
    func readConnectTimeoutSeconds() async throws -> Int?
    /// Persists the connect timeout override in seconds. The engine rejects
    /// values outside 1-600.
    func writeConnectTimeoutSeconds(_ seconds: Int) async throws
    /// Reads the durable page/general query timeout override in seconds.
    /// `nil` means unset, so the connector applies its own default.
    func readQueryTimeoutSeconds() async throws -> Int?
    /// Persists the page/general query timeout override in seconds. The
    /// engine rejects values outside 1-600.
    func writeQueryTimeoutSeconds(_ seconds: Int) async throws
    /// Records one session-restore summary (restored tab count plus restore
    /// duration). Buffered engine-side and flushed with the debounced saver;
    /// never called on the browse path or per keystroke.
    func recordSessionRestoreSummary(tabCount: Int, durationMs: Int) async throws
    /// Runs the idle-only usage-retention pass. Called at most once per
    /// launch from the idle scheduler, never on the query path.
    func cleanupUsageEvents() async throws -> UsageCleanupResult
    /// Loads the durable last-used filters and sort saved for one table.
    func readTableBrowsePreference(
        profileID: String,
        database: String,
        table: String
    ) async throws -> ExplorerTableBrowsePreference?    /// Replaces the durable last-used filters and sort for one table.
    func saveTableBrowsePreference(
        profileID: String,
        database: String,
        table: String,
        preference: ExplorerTableBrowsePreference
    ) async throws
}

/// Connect/query timeout preferences. Defaults report "unset" and no-op so
/// fakes and adapters without a Rust engine opt in explicitly.
public extension ExplorerClient {
    func readConnectTimeoutSeconds() async throws -> Int? { nil }
    func writeConnectTimeoutSeconds(_ seconds: Int) async throws {}
    func readQueryTimeoutSeconds() async throws -> Int? { nil }
    func writeQueryTimeoutSeconds(_ seconds: Int) async throws {}
}

/// Exact-SQL confirmation previews. Defaults throw so fakes and adapters
/// without a Rust engine opt in explicitly.
public extension ExplorerClient {
    func previewCellUpdate(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws -> String {
        throw ExplorerClientError.bindingsUnavailable
    }

    func previewRowDelete(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> [String] {
        throw ExplorerClientError.bindingsUnavailable
    }
}

/// Complete-table export. Defaults throw so fakes and adapters without a Rust
/// engine opt in explicitly, and so an accidental export can never silently
/// fall back to the truncating browse page.
public extension ExplorerClient {
    func exportPage(
        table: ExplorerTable,
        request: ExplorerTableExportRequest
    ) async throws -> ExplorerTableExportPage {
        throw ExplorerClientError.bindingsUnavailable
    }
}

public extension ExplorerClient {
    func browseSQL(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        columns: [ExplorerColumn]
    ) async throws -> String {
        throw ExplorerClientError.bindingsUnavailable
    }

    func estimateRowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        // Clients without a cheap estimate path answer with their best count;
        // the footer marks it approximate unless it reports `isExact`.
        try await rowCount(table: table, request: request)
    }

    func rowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        throw ExplorerClientError.bindingsUnavailable
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        try await browse(table: table, request: request, refresh: refresh)
    }

    func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState? { nil }

    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? { nil }

    func clearTableSession(sessionID: String) async throws {}

    func updateCell(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerCellUpdate
    ) async throws {
        throw ExplorerClientError.bindingsUnavailable
    }

    func readCell(
        table: ExplorerTable,
        sessionID: String,
        targetColumn: String,
        primaryKeyValues: [ExplorerPrimaryKeyValue]
    ) async throws -> String? {
        throw ExplorerClientError.bindingsUnavailable
    }

    func deleteRows(
        table: ExplorerTable,
        sessionID: String,
        command: ExplorerRowDelete
    ) async throws -> UInt64 {
        throw ExplorerClientError.bindingsUnavailable
    }

    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? { nil }
    func cachedTables(
        in database: ExplorerDatabase
    ) -> ExplorerCatalogResult<ExplorerTable>? { nil }
    func recentDatabases(profileID: String) async throws -> [String] { [] }
    func recordRecentDatabase(profileID: String, database: String) async throws {}
    func recentQuickConnects() async throws -> [ExplorerRecentQuickConnect] { [] }
    func recordRecentQuickConnect(profileID: String, database: String, table: String) async throws {}
    func recentVisitedTables() async throws -> [ExplorerRecentVisitedTable] { [] }
    func recordRecentVisitedTable(profileID: String, database: String, table: String) async throws {}
    func overview(table: ExplorerTable) async throws -> ExplorerTableOverview {
        let snapshot = try await browse(
            table: table,
            request: ExplorerTableBrowseRequest(pageSize: .twentyFive),
            refresh: false
        )
        let indexes = snapshot.columns.compactMap { column -> ExplorerTableIndex? in
            guard !column.columnKey.isEmpty else { return nil }
            let isPrimary = column.columnKey == "PRI"
            return ExplorerTableIndex(
                name: isPrimary ? "PRIMARY" : column.name,
                columns: [column.name],
                isUnique: isPrimary || column.columnKey == "UNI",
                isPrimary: isPrimary,
                indexType: "Column metadata"
            )
        }
        return ExplorerTableOverview(
            table: table,
            columns: snapshot.columns,
            indexes: indexes,
            stats: ExplorerTableStats(estimatedRows: UInt64(snapshot.cells.count))
        )
    }

    func createTableSQL(table: ExplorerTable) async throws -> String {
        throw ExplorerClientError.bindingsUnavailable
    }

    func executeQuery(
        profileID: String,
        database: String,
        sql: String,
        rowLimit: Int
    ) async throws -> ExplorerTableSnapshot {
        throw ExplorerClientError.bindingsUnavailable
    }

    func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion] {
        throw ExplorerClientError.bindingsUnavailable
    }

    func readAppSetting(key: String) async throws -> String? { nil }

    func writeAppSetting(key: String, value: String) async throws {}

    /// Records one session-restore summary (restored tab count plus restore
    /// duration). Buffered engine-side and flushed with the debounced saver;
    /// never called on the browse path or per keystroke.
    func recordSessionRestoreSummary(tabCount: Int, durationMs: Int) async throws {}

    /// Runs the idle-only usage-retention pass. Called at most once per
    /// launch from the idle scheduler, never on the query path.
    func cleanupUsageEvents() async throws -> UsageCleanupResult {
        UsageCleanupResult(rowsDeleted: 0, bytesReclaimedEstimate: 0)
    }

    func readTableBrowsePreference(
        profileID: String,
        database: String,
        table: String
    ) async throws -> ExplorerTableBrowsePreference? { nil }

    func saveTableBrowsePreference(
        profileID: String,
        database: String,
        table: String,
        preference: ExplorerTableBrowsePreference
    ) async throws {}
}
