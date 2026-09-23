import DBMSFFI
import Foundation

/// One durable visited-table destination. The profile is the user's saved
/// cluster identity; the full profile/database/table triple is the LRU key,
/// so two tables in the same database are two distinct entries.
public struct RecentVisitedTable: Codable, Equatable, Hashable, Identifiable, Sendable {
    public let profileID: String
    public let databaseName: String
    public let tableName: String

    public init(profileID: String, databaseName: String, tableName: String) {
        self.profileID = profileID
        self.databaseName = databaseName
        self.tableName = tableName
    }

    init(_ record: ExplorerRecentVisitedTable) {
        self.init(
            profileID: record.profileID,
            databaseName: record.databaseName,
            tableName: record.tableName
        )
    }

    public var id: String { "\(profileID):\(databaseName):\(tableName)" }

    public var table: ExplorerTable { ExplorerTable(
        database: ExplorerDatabase(profileID: profileID, name: databaseName),
        name: tableName
    ) }
}

/// Bounded LRU semantics for visited-table destinations. Revisiting a triple
/// promotes it to the front instead of duplicating it.
struct RecentVisitedTableSnapshot: Codable, Equatable, Sendable {
    var entries: [RecentVisitedTable]

    static let maximumEntries = 50

    init(entries: [RecentVisitedTable]) {
        var seen = Set<String>()
        self.entries = entries.filter { entry in
            guard !entry.profileID.isEmpty,
                  !entry.databaseName.isEmpty,
                  !entry.tableName.isEmpty,
                  seen.insert(entry.id).inserted
            else { return false }
            return true
        }
        .prefix(Self.maximumEntries)
        .map { $0 }
    }

    mutating func promote(_ destination: RecentVisitedTable) {
        entries.removeAll { $0.id == destination.id }
        entries.insert(destination, at: 0)
        if entries.count > Self.maximumEntries {
            entries.removeLast(entries.count - Self.maximumEntries)
        }
    }
}
