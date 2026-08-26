import Foundation

/// One durable quick-connect destination. The profile is the user's saved
/// cluster identity; the pair of profile and database is the MRU key, while
/// the table is the last useful landing point inside that database.
public struct RecentQuickConnect: Codable, Equatable, Hashable, Identifiable, Sendable {
    public let profileID: String
    public let databaseName: String
    public let tableName: String

    public init(profileID: String, databaseName: String, tableName: String) {
        self.profileID = profileID
        self.databaseName = databaseName
        self.tableName = tableName
    }

    public var id: String { "\(profileID):\(databaseName)" }
}

/// Bounded MRU semantics for quick-connect destinations. There is exactly one
/// entry per cluster/database pair, and using a different table updates that
/// entry in place rather than creating another tile.
struct RecentQuickConnectSnapshot: Codable, Equatable, Sendable {
    var entries: [RecentQuickConnect]

    static let maximumEntries = 10

    init(entries: [RecentQuickConnect]) {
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

    mutating func promote(_ destination: RecentQuickConnect) {
        entries.removeAll { $0.id == destination.id }
        entries.insert(destination, at: 0)
        if entries.count > Self.maximumEntries {
            entries.removeLast(entries.count - Self.maximumEntries)
        }
    }

    func encodedJSON() -> String? {
        guard let data = try? JSONEncoder().encode(self) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func decode(_ json: String) -> RecentQuickConnectSnapshot? {
        guard let data = json.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(Self.self, from: data)
        else { return nil }
        return Self(entries: decoded.entries)
    }
}
