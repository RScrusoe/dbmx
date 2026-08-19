import Foundation

/// A saved MySQL connection profile. Credentials are deliberately excluded.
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

    public init(
        id: String,
        name: String,
        host: String,
        port: Int,
        username: String,
        accessMode: ExplorerAccessMode,
        tlsMode: ExplorerTLSMode,
        defaultDatabase: String? = nil,
        folder: String? = nil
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
        folder: String = ""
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
            folder: profile.folder ?? ""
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

    public init(name: String, type: String, isNullable: Bool, isPrimaryKey: Bool = false) {
        self.name = name
        self.type = type
        self.isNullable = isNullable
        self.isPrimaryKey = isPrimaryKey
    }

    public var id: String { name }
}

/// One immutable, already-bounded page ready for a native table view.
public struct ExplorerTableSnapshot: Sendable, Equatable {
    public let table: ExplorerTable
    public let columns: [ExplorerColumn]
    public let rows: [[String]]
    public let offset: Int
    public let hasMore: Bool
    public let loadedAt: Date

    public init(
        table: ExplorerTable,
        columns: [ExplorerColumn],
        rows: [[String]],
        offset: Int,
        hasMore: Bool,
        loadedAt: Date = .now
    ) {
        self.table = table
        self.columns = columns
        self.rows = rows
        self.offset = offset
        self.hasMore = hasMore
        self.loadedAt = loadedAt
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

public enum ExplorerTableFilterOperator: String, CaseIterable, Sendable, Equatable, Hashable, Identifiable {
    case contains
    case equal
    case notEqual
    case greaterThan
    case greaterOrEqual
    case lessThan
    case lessOrEqual
    case isNull
    case isNotNull

    public var id: String { rawValue }
    public var displayName: String {
        switch self {
        case .contains: "Contains"
        case .equal: "Equals"
        case .notEqual: "Does not equal"
        case .greaterThan: "Greater than"
        case .greaterOrEqual: "Greater than or equal"
        case .lessThan: "Less than"
        case .lessOrEqual: "Less than or equal"
        case .isNull: "Is null"
        case .isNotNull: "Is not null"
        }
    }

    public var requiresValue: Bool {
        switch self {
        case .isNull, .isNotNull: false
        case .contains, .equal, .notEqual, .greaterThan, .greaterOrEqual, .lessThan, .lessOrEqual: true
        }
    }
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

    public init(column: String, operator: ExplorerTableFilterOperator, value: String?) {
        self.column = column
        self.`operator` = `operator`
        self.value = value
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

/// A process-lifetime, byte-bounded cache of immutable table pages.
///
/// A key includes the table and requested page bounds, so returning to a table
/// cannot accidentally show a different page. This intentionally has no disk
/// representation: catalog and row data belong only to the active process.
struct ExplorerTablePageCache: Sendable {
    /// Catalog entries have their own 128 MiB budget. The remaining 896 MiB
    /// keeps row pages bounded while allowing a practical development session
    /// to revisit a substantial number of tables without durable caching.
    static let defaultMaximumBytes = 896 * 1024 * 1024

    struct Key: Hashable, Sendable {
        let table: ExplorerTable
        let request: ExplorerTableBrowseRequest
    }

    struct Mutation: Sendable, Equatable {
        let stored: Bool
        let evictedEntryCount: Int
    }

    private struct Entry: Sendable {
        let snapshot: ExplorerTableSnapshot
        let byteCount: Int
        var lastUsed: UInt64
    }

    private let maximumBytes: Int
    private var entries: [Key: Entry] = [:]
    private var storedBytes = 0
    private var usageCounter: UInt64 = 0

    init(maximumBytes: Int = ExplorerTablePageCache.defaultMaximumBytes) {
        self.maximumBytes = max(0, maximumBytes)
    }

    var byteCount: Int { storedBytes }
    var count: Int { entries.count }

    mutating func value(for key: Key) -> ExplorerTableSnapshot? {
        guard var entry = entries[key] else { return nil }
        entry.lastUsed = nextUsage()
        entries[key] = entry
        return entry.snapshot
    }

    @discardableResult
    mutating func insert(_ snapshot: ExplorerTableSnapshot, for key: Key) -> Mutation {
        removeValue(for: key)

        let estimatedBytes = Self.estimatedByteCount(of: snapshot, key: key)
        guard estimatedBytes <= maximumBytes else {
            return Mutation(stored: false, evictedEntryCount: 0)
        }

        var evictedEntryCount = 0
        while storedBytes + estimatedBytes > maximumBytes, let victim = leastRecentlyUsedKey() {
            removeValue(for: victim)
            evictedEntryCount += 1
        }

        entries[key] = Entry(
            snapshot: snapshot,
            byteCount: estimatedBytes,
            lastUsed: nextUsage()
        )
        storedBytes += estimatedBytes
        return Mutation(stored: true, evictedEntryCount: evictedEntryCount)
    }

    mutating func removeValue(for key: Key) {
        guard let removed = entries.removeValue(forKey: key) else { return }
        storedBytes -= removed.byteCount
    }

    mutating func removeAll() {
        entries.removeAll(keepingCapacity: true)
        storedBytes = 0
    }

    mutating func removeAll(forProfileID profileID: String) {
        let keys = entries.keys.filter { $0.table.database.profileID == profileID }
        for key in keys { removeValue(for: key) }
    }

    private mutating func nextUsage() -> UInt64 {
        usageCounter &+= 1
        return usageCounter
    }

    private func leastRecentlyUsedKey() -> Key? {
        entries.min { $0.value.lastUsed < $1.value.lastUsed }?.key
    }

    private static func estimatedByteCount(of snapshot: ExplorerTableSnapshot, key: Key) -> Int {
        // This is intentionally conservative. It bounds the cache using the
        // UTF-8 payload plus collection/object overhead without retaining a
        // second encoded copy of potentially large result sets.
        let stringOverhead = 32
        let arrayOverhead = 24
        let columnBytes = snapshot.columns.reduce(arrayOverhead) { partial, column in
            partial + column.name.utf8.count + column.type.utf8.count + (2 * stringOverhead)
        }
        let rowBytes = snapshot.rows.reduce(arrayOverhead) { partial, row in
            partial + row.reduce(arrayOverhead) { rowPartial, value in
                rowPartial + value.utf8.count + stringOverhead
            }
        }
        return columnBytes + rowBytes + key.table.id.utf8.count + 320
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
        guard var entry = entries[key] else { return nil }
        entry.lastUsed = nextUsage()
        entries[key] = entry
        return entry.value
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
}

extension ExplorerClientError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .bindingsUnavailable:
            "The embedded database explorer is unavailable."
        case let .validation(message), let .connection(message), let .operation(message):
            message
        }
    }
}

/// A single, injectable application boundary for explorer commands.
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
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase?
    func recentDatabases(profileID: String) async throws -> [String]
    func recordRecentDatabase(profileID: String, database: String) async throws
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable>
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot
}

public extension ExplorerClient {
    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? { nil }
    func recentDatabases(profileID: String) async throws -> [String] { [] }
    func recordRecentDatabase(profileID: String, database: String) async throws {}
}
