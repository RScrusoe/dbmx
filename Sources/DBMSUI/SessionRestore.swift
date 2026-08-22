import Foundation

/// Startup behavior chosen in Settings. `resume` reopens the previous
/// session's tabs and re-runs their queries fresh; `fresh` starts with one
/// blank tab.
public enum StartupMode: String, CaseIterable, Sendable, Identifiable {
    case resume
    case fresh

    public static let standard: StartupMode = .resume

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .resume: "Resume last session"
        case .fresh: "Start fresh"
        }
    }

    public var explanation: String {
        switch self {
        case .resume:
            "Reopen your tabs and reconnect. Table data is always queried fresh from the server."
        case .fresh:
            "Open with a single blank tab."
        }
    }
}

enum AppSettingKey {
    static let startupMode = "startup.mode"
    static let savedSession = "session.tabs"
    static let recentTables = "navigation.recentTables"
    static let defaultTimestampMode = "display.defaultTimestampMode"
}

/// Identifies one connection profile + database pair's recent-table list.
public struct RecentTablesKey: Hashable, Codable, Sendable {
    public let profileID: String
    public let databaseName: String

    public init(profileID: String, databaseName: String) {
        self.profileID = profileID
        self.databaseName = databaseName
    }
}

/// One database's bounded MRU of table names. Names only — never catalog or
/// row data.
struct RecentTablesEntry: Codable, Equatable, Sendable {
    var profileID: String
    var databaseName: String
    var tableNames: [String]
}

/// The durable recent-tables navigation preference written behind a debounce,
/// mirroring `SavedSession`. Bounded by databases and names per database.
struct RecentTablesSnapshot: Codable, Equatable, Sendable {
    var entries: [RecentTablesEntry]

    static let maximumDatabases = 64

    init(entries: [RecentTablesEntry]) {
        self.entries = Array(entries.prefix(Self.maximumDatabases))
    }

    func encodedJSON() -> String? {
        guard let data = try? JSONEncoder().encode(self) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func decode(_ json: String) -> RecentTablesSnapshot? {
        guard let data = json.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(RecentTablesSnapshot.self, from: data)
        else { return nil }
        return RecentTablesSnapshot(entries: decoded.entries)
    }
}

/// One restorable tab target. Only navigation identity is persisted; row
/// pages, filters, sort, and scroll state stay process-only, so a restored
/// tab always shows freshly queried server data.
struct SavedSessionTab: Codable, Equatable, Sendable {
    var profileID: String
    var databaseName: String?
    var tableName: String?

    var isBlank: Bool { profileID.isEmpty }
}

/// The durable navigation snapshot written behind a debounce after tab or
/// selection changes. `flushPendingSaves` writes the latest snapshot when the
/// app terminates, so quitting never drops it.
struct SavedSession: Codable, Equatable, Sendable {
    var tabs: [SavedSessionTab]
    var activeTabIndex: Int

    static let maximumTabs = ExplorerViewModel.maximumContextCount

    init(tabs: [SavedSessionTab], activeTabIndex: Int) {
        self.tabs = Array(tabs.prefix(Self.maximumTabs))
        self.activeTabIndex = self.tabs.isEmpty
            ? 0
            : max(0, min(activeTabIndex, self.tabs.count - 1))
    }

    func encodedJSON() -> String? {
        guard let data = try? JSONEncoder().encode(self) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func decode(_ json: String) -> SavedSession? {
        guard let data = json.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(SavedSession.self, from: data),
              !decoded.tabs.isEmpty
        else { return nil }
        return SavedSession(tabs: decoded.tabs, activeTabIndex: decoded.activeTabIndex)
    }
}
