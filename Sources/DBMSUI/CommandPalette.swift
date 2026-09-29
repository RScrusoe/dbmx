import DBMSFFI
import Foundation
import os

/// One selectable palette row. The palette model produces these; the shell
/// owns the actual navigation and action side effects.
public struct CommandPaletteItem: Equatable, Identifiable, Sendable {
    public enum Destination: Equatable, Sendable {
        case table(ExplorerTable)
        case database(ExplorerDatabase)
        case connection(ExplorerProfile)
        /// An explicit user request to fill a cold cache. Merely entering or
        /// filtering a browse stage never creates one of these requests.
        case loadDatabaseCatalog(profileID: String)
        case loadTableCatalog(ExplorerDatabase)
        case tab(contextID: UUID, title: String)
        case recentDestination(table: ExplorerTable, contextID: UUID)
        case action(CommandPaletteAction)
    }

    public let id: String
    public let title: String
    public let subtitle: String?
    public let destination: Destination
    /// Recency rank (0 = most recent). Higher is older; nil means never used.
    public let recencyRank: Int?
    /// How many times this destination was visited. Nil means unknown.
    public let frequency: Int?
    /// Extra match text beyond the title (profile and database names for
    /// recent tables). Nil means the title alone is matched.
    public let searchText: String?

    public init(
        id: String,
        title: String,
        subtitle: String? = nil,
        destination: Destination,
        recencyRank: Int? = nil,
        frequency: Int? = nil,
        searchText: String? = nil
    ) {
        self.id = id
        self.title = title
        self.subtitle = subtitle
        self.destination = destination
        self.recencyRank = recencyRank
        self.frequency = frequency
        self.searchText = searchText
    }
}

public enum CommandPaletteAction: String, CaseIterable, Sendable, Equatable {
    case browseTable
    case recentTables
    case changeDatabase
    case changeTable
    case refreshPage
    case reloadTables
    case refreshDatabaseCatalog
    case duplicateTab
    case newTab
    case clearFilters
    case exportTable
    case openSettings
    case openDiagnostics

    public var title: String {
        switch self {
        case .browseTable: "Quick Jump…"
        case .recentTables: "Recent Tables…"
        case .changeDatabase: "Change database…"
        case .changeTable: "Change table…"
        case .refreshPage: "Refresh page"
        case .reloadTables: "Reload tables"
        case .refreshDatabaseCatalog: "Refresh database catalog"
        case .duplicateTab: "Duplicate tab"
        case .newTab: "New tab"
        case .clearFilters: "Clear filters"
        case .exportTable: "Export full table…"
        case .openSettings: "Open Settings"
        case .openDiagnostics: "Open Diagnostics"
        }
    }

    public var subtitle: String {
        switch self {
        case .browseTable: "Open a connection, database, and table in a new tab"
        case .recentTables: "Reopen a recently visited table in a new tab"
        case .changeDatabase: "Switch this tab to another database on the current connection"
        case .changeTable: "Choose another table in the current database"
        case .refreshPage: "Refetch the current page with diff highlighting"
        case .reloadTables: "Refetch this database's table catalog"
        case .refreshDatabaseCatalog: "Refetch the profile's database catalog"
        case .duplicateTab: "Open this connection and database in a new tab"
        case .newTab: "Open an empty tab"
        case .clearFilters: "Remove all filter rows from this table"
        case .exportTable: "Save every row of this table to a file"
        case .openSettings: "Show application settings"
        case .openDiagnostics: "Inspect SQL, latency, cache, and connection activity"
        }
    }
}

public enum CommandPaletteLayer: Equatable, Sendable {
    case `default`
    /// Direct browse flow. These states intentionally carry no mutable UI
    /// selection: warm results are cache-only; cold catalogs are loaded once
    /// on entry and then read from the same cache.
    case connections
    case browseDatabases(profileID: String)
    case browseTables(database: ExplorerDatabase)
    /// Durable visited-table LRU. Unlike the drill above this needs no
    /// catalogs: every entry already names its connection and database.
    case recentTables
    /// `db:` remains the compact, current-profile shortcut.
    case databases
    case tables(database: ExplorerDatabase)
    case actions

    public var label: String {
        switch self {
        case .default: "Search"
        case .connections: "Browse · Connection"
        case .browseDatabases: "Browse · Database"
        case .browseTables: "Browse · Table"
        case .recentTables: "Recent Tables"
        case .databases: "Databases"
        case .tables: "Tables"
        case .actions: "Actions"
        }
    }

    public var hint: String {
        switch self {
        case .default: "Browse a table, type db: for databases, > for actions"
        case .connections: "Search connections — Enter chooses one"
        case .browseDatabases: "Search cached databases — Enter chooses one"
        case .browseTables(let database): "Search cached tables in \(database.name)"
        case .recentTables: "Search recently visited tables — Enter reopens in a new tab"
        case .databases: "Search databases — Enter opens its tables"
        case .tables(let database): "Tables in \(database.name)"
        case .actions: "Run an action"
        }
    }
}

/// Result of parsing one palette query against the current layer.
public struct CommandPaletteQuery: Equatable, Sendable {
    public let layer: CommandPaletteLayer
    public let text: String

    /// Routes raw input through prefix rules. `db:` is the current-profile
    /// shortcut; `conn:` enters the explicit cache-only browse flow. Once in
    /// a browse stage, all input filters that stage rather than changing it.
    public static func parse(_ rawText: String, currentLayer: CommandPaletteLayer) -> CommandPaletteQuery {
        switch currentLayer {
        case .connections, .browseDatabases, .browseTables, .tables, .recentTables:
            return CommandPaletteQuery(layer: currentLayer, text: rawText)
        case .actions:
            // Clearing the field after an action selection must not collapse
            // the action layer before its destination can run.
            return CommandPaletteQuery(layer: .actions, text: rawText)
        case .default, .databases:
            if rawText.hasPrefix(">") {
                return CommandPaletteQuery(layer: .actions, text: String(rawText.dropFirst()))
            }
            let lowercased = rawText.lowercased()
            if lowercased.hasPrefix("connection:") {
                return CommandPaletteQuery(
                    layer: .connections,
                    text: String(rawText.dropFirst("connection:".count))
                )
            }
            if lowercased.hasPrefix("conn:") {
                return CommandPaletteQuery(
                    layer: .connections,
                    text: String(rawText.dropFirst("conn:".count))
                )
            }
            if lowercased.hasPrefix("db:") {
                let rest = String(rawText.dropFirst(3))
                if currentLayer == .databases || !rest.isEmpty {
                    return CommandPaletteQuery(layer: .databases, text: rest)
                }
                // Bare "db:" with nothing typed yet stays in default until a
                // character confirms the intent.
                return CommandPaletteQuery(layer: .default, text: "")
            }
            return CommandPaletteQuery(layer: .default, text: rawText)
        }
    }

    /// Backspace on empty query exits a deeper layer. Returns nil when already
    /// at the default layer (the caller closes or keeps it).
    public static func exit(layer: CommandPaletteLayer) -> CommandPaletteLayer? {
        switch layer {
        case .default: nil
        case .connections, .databases, .actions, .tables, .recentTables: .default
        case .browseDatabases: .connections
        case let .browseTables(database): .browseDatabases(profileID: database.profileID)
        }
    }
}

public struct FuzzyMatchResult: Equatable, Sendable {
    public let score: Int
    public let matchedIndexes: [Int]
}

/// Subsequence fuzzy matcher. Score rewards prefix hits and tight runs of
/// consecutive characters; unmatched gaps and long targets cost so compact
/// matches outrank scattered ones. Case-insensitive.
public enum FuzzyMatcher {
    public static func match(query: String, target: String) -> FuzzyMatchResult? {
        match(query: query, targetChars: Array(target.lowercased()))
    }

    /// Pre-lowered form for callers ranking many stable titles per keystroke.
    public static func match(query: String, targetChars: [Character]) -> FuzzyMatchResult? {
        match(queryChars: Array(query.lowercased()), targetChars: targetChars)
    }

    /// Pre-lowered query and target: the per-keystroke loop over thousands of
    /// catalog names lowers the query once instead of once per candidate.
    public static func match(queryChars: [Character], targetChars: [Character]) -> FuzzyMatchResult? {
        guard !queryChars.isEmpty else {
            return FuzzyMatchResult(score: 0, matchedIndexes: [])
        }

        var score = 0
        var indexes: [Int] = []
        var previousIndex: Int?

        for queryChar in queryChars {
            guard
                let index = targetChars.firstIndex(of: queryChar, after: previousIndex ?? -1)
            else { return nil }
            if let previousIndex, index == previousIndex + 1 {
                score += 12
            } else {
                if index == 0 { score += 25 }
                if previousIndex == nil { score -= min(index, 8) }
                else { score -= 3 }
            }
            indexes.append(index)
            previousIndex = index
        }
        score -= targetChars.count - indexes.count
        return FuzzyMatchResult(score: score, matchedIndexes: indexes)
    }
}

private extension Array where Element == Character {
    func firstIndex(of element: Character, after index: Int) -> Int? {
        // ArraySlice indices are absolute, so the slice lookup already yields
        // the position in this array.
        self[(index + 1)...].firstIndex(of: element)
    }
}

/// Pure layered command-palette model. It ranks cached inputs only and never
/// touches the network; the shell supplies catalogs, history, tabs, and the
/// dispatch closure.
public struct CommandPaletteModel: Equatable, Sendable {
    public static let maximumResults = 50

    public struct RankedResults: Equatable, Sendable {
        public let items: [CommandPaletteItem]
        public let isTruncated: Bool

        public static let empty = RankedResults(items: [], isTruncated: false)
    }

    public init() {}

    /// Fuzzy-ranks items: fuzzy score first, then recency (lower rank = newer),
    /// then frequency (higher = more used), then title for determinism.
    /// Matching runs against each item's `searchText` when present so recent
    /// tables match profile, database, and table names — not just the title.
    public func rank(
        _ items: [CommandPaletteItem],
        matching query: String
    ) -> RankedResults {
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else {
            return rankedByRecency(items)
        }
        let queryChars = Array(query.lowercased())
        let scored: [(item: CommandPaletteItem, score: Int)] = items.compactMap { item in
            FuzzyMatcher.match(queryChars: queryChars, targetChars: Self.loweredMatchChars(for: item))
                .map { (item, $0.score) }
        }
        let sorted = sortedByRankingRules(scored)
        let capped = Array(sorted.prefix(Self.maximumResults))
        return RankedResults(items: capped.map(\.item), isTruncated: sorted.count > capped.count)
    }

    private func rankedByRecency(_ items: [CommandPaletteItem]) -> RankedResults {
        let limit = Self.maximumResults
        // Never-used items and explicit Int.max recency share the maximal key,
        // so they form one key-disjoint class: sorting each class separately
        // with the same comparator and concatenating matches a full stable
        // sort while only ranking the candidates that can reach the prefix.
        let leading = items.filter { ($0.recencyRank ?? Int.max) != Int.max }
        let trailing = items.filter { ($0.recencyRank ?? Int.max) == Int.max }
        if leading.count >= limit {
            return RankedResults(
                items: Array(leading.sorted { orderingKey(for: $0) < orderingKey(for: $1) }.prefix(limit)),
                isTruncated: true
            )
        }
        let sortedLeading = leading.sorted { orderingKey(for: $0) < orderingKey(for: $1) }
        let neededFromTrailing = limit - sortedLeading.count
        let sortedTrailingPrefix = Array(
            trailing.sorted { orderingKey(for: $0) < orderingKey(for: $1) }.prefix(neededFromTrailing)
        )
        return RankedResults(
            items: sortedLeading + sortedTrailingPrefix,
            isTruncated: trailing.count > neededFromTrailing
        )
    }

    /// Lowering every stable match string per keystroke dominates match cost
    /// for large catalogs; memoize the lowered character arrays instead.
    private static func loweredMatchChars(for item: CommandPaletteItem) -> [Character] {
        loweredTargetChars(for: item.searchText ?? item.title)
    }

    private static func loweredTargetChars(for title: String) -> [Character] {
        if let cached = loweredTitleCache.withLock({ $0[title] }) {
            return cached
        }

        let lowered = Array(title.lowercased())

        loweredTitleCache.withLock { cache in
            if cache.count >= loweredTitleCacheCapacity {
                cache.removeAll()
            }
            cache[title] = lowered
        }
        return lowered
    }

    private static let loweredTitleCache = OSAllocatedUnfairLock<[String: [Character]]>(initialState: [:])
    private static let loweredTitleCacheCapacity = 16_384

    private func orderingKey(for item: CommandPaletteItem) -> (Int, Int) {
        let frequency = item.frequency ?? 0
        // Never-used destinations sort after every ranked one.
        return switch item.recencyRank {
        case .some(let recencyRank): (recencyRank, -frequency)
        case .none: (Int.max, -frequency)
        }
    }

    private func sortedByRankingRules(
        _ scored: [(item: CommandPaletteItem, score: Int)]
    ) -> [(item: CommandPaletteItem, score: Int)] {
        scored.sorted { lhs, rhs in
            if lhs.score != rhs.score { return lhs.score > rhs.score }
            let leftRank = lhs.item.recencyRank ?? Int.max
            let rightRank = rhs.item.recencyRank ?? Int.max
            if leftRank != rightRank { return leftRank < rightRank }
            let leftFrequency = lhs.item.frequency ?? 0
            let rightFrequency = rhs.item.frequency ?? 0
            if leftFrequency != rightFrequency { return leftFrequency > rightFrequency }
            return lhs.item.title.localizedStandardCompare(rhs.item.title) == .orderedAscending
        }
    }
}
