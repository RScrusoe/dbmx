import XCTest
@testable import DBMSUI
import DBMSFFI

final class CommandPaletteTests: XCTestCase {
    private func item(
        _ title: String,
        rank: Int? = nil,
        frequency: Int? = nil,
        id: String? = nil
    ) -> CommandPaletteItem {
        CommandPaletteItem(
            id: id ?? title,
            title: title,
            subtitle: nil,
            destination: .action(.refreshPage),
            recencyRank: rank,
            frequency: frequency
        )
    }

    // MARK: Layer routing

    func testParseRoutesPrefixesFromDefaultLayer() {
        let db = CommandPaletteQuery.parse("db:tenant", currentLayer: .default)
        XCTAssertEqual(db.layer, .databases)
        XCTAssertEqual(db.text, "tenant")

        let actions = CommandPaletteQuery.parse(">refre", currentLayer: .default)
        XCTAssertEqual(actions.layer, .actions)
        XCTAssertEqual(actions.text, "refre")

        let plain = CommandPaletteQuery.parse("events", currentLayer: .default)
        XCTAssertEqual(plain.layer, .default)
        XCTAssertEqual(plain.text, "events")
    }

    func testBareDBPrefixStaysInDefaultUntilTextArrives() {
        let bare = CommandPaletteQuery.parse("db:", currentLayer: .default)
        XCTAssertEqual(bare.layer, .default)

        let typed = CommandPaletteQuery.parse("db:t", currentLayer: .default)
        XCTAssertEqual(typed.layer, .databases)
    }

    func testClearingActionsQueryKeepsActionsLayerOpen() {
        let parsed = CommandPaletteQuery.parse("", currentLayer: .actions)
        XCTAssertEqual(parsed.layer, .actions)
        XCTAssertEqual(parsed.text, "")
    }

    func testTableLayerIgnoresPrefixes() {
        let database = ExplorerDatabase(profileID: "p1", name: "tenant_a")
        let parsed = CommandPaletteQuery.parse(">whatever", currentLayer: .tables(database: database))
        XCTAssertEqual(parsed.layer, .tables(database: database))
        XCTAssertEqual(parsed.text, ">whatever")
    }

    func testBackspaceExitReturnsToDefault() {
        XCTAssertNil(CommandPaletteQuery.exit(layer: .default))
        XCTAssertEqual(CommandPaletteQuery.exit(layer: .databases), .default)
        XCTAssertEqual(CommandPaletteQuery.exit(layer: .actions), .default)
        XCTAssertEqual(
            CommandPaletteQuery.exit(layer: .tables(database: ExplorerDatabase(profileID: "p", name: "d"))),
            .default
        )
    }

    // MARK: Fuzzy matching

    func testFuzzyMatchRequiresSubsequence() {
        XCTAssertNotNil(FuzzyMatcher.match(query: "evn", target: "events"))
        XCTAssertNil(FuzzyMatcher.match(query: "zxq", target: "events"))
    }

    func testFuzzyMatchRewardsContiguityAndPrefix() {
        let prefix = FuzzyMatcher.match(query: "ev", target: "events")!
        let scattered = FuzzyMatcher.match(query: "ev", target: "resolve_everything_value")!
        XCTAssertGreaterThan(prefix.score, scattered.score)
    }

    // MARK: Ranking

    func testRankOrdersByScoreThenRecencyThenFrequency() {
        let model = CommandPaletteModel()
        let items = [
            item("payments_history", rank: 5),
            item("events", rank: 3, frequency: 1),
            item("event_log", rank: 0, frequency: 9),
        ]
        // Score first: the compact prefix hit "events" beats everything.
        let ranked = model.rank(items, matching: "ev")
        XCTAssertEqual(ranked.items.first?.title, "events")

        // Equal scores fall through to recency, then frequency.
        let tied = [
            item("tenant_c", rank: 7, frequency: 99),
            item("tenant_a", rank: 4, frequency: 2),
            item("tenant_b", rank: 4, frequency: 8),
        ]
        let tiedRanked = model.rank(tied, matching: "tenant_")
        XCTAssertEqual(tiedRanked.items.map(\.title), ["tenant_b", "tenant_a", "tenant_c"])
    }

    func testEmptyQueryFallsBackToRecencyOrder() {
        let model = CommandPaletteModel()
        let items = [
            item("oldest", rank: 9),
            item("newest", rank: 0),
            item("unknown", rank: nil),
        ]
        let ranked = model.rank(items, matching: "")
        XCTAssertEqual(ranked.items.map(\.title), ["newest", "oldest", "unknown"])
    }

    func testRankCapsAtFiftyWithTruncationHint() {
        let model = CommandPaletteModel()
        let items = (0..<70).map { item("table_\($0)") }
        let ranked = model.rank(items, matching: "table_")
        XCTAssertEqual(ranked.items.count, CommandPaletteModel.maximumResults)
        XCTAssertTrue(ranked.isTruncated)

        let small = model.rank(Array(items.prefix(20)), matching: "table_")
        XCTAssertFalse(small.isTruncated)
    }

    func testNonMatchingItemsAreDropped() {
        let model = CommandPaletteModel()
        let items = [item("users"), item("orders")]
        let ranked = model.rank(items, matching: "zzz")
        XCTAssertTrue(ranked.items.isEmpty)
        XCTAssertFalse(ranked.isTruncated)
    }

    func testConcurrentRankingMatchesSequentialResults() {
        let model = CommandPaletteModel()
        let items = (0..<200).map { index in
            item(
                "tenant_table_\(index % 37)_\(index)",
                rank: index % 11,
                frequency: index % 5
            )
        }
        let queries = ["tenant", "table_1", "t_3", ""]
        let reference = queries.map { model.rank(items, matching: $0) }

        // Repeated titles force the lowered-title cache to serve concurrent
        // hits and inserts; results must stay identical to sequential runs.
        DispatchQueue.concurrentPerform(iterations: 32) { iteration in
            XCTAssertEqual(model.rank(items, matching: queries[iteration % queries.count]), reference[iteration % queries.count])
        }
    }

    // MARK: Pre-lowered overload equivalence

    func testPreLoweredQueryCharsMatchStringOverloads() {
        let pairs: [(query: String, target: String)] = [
            ("", "events"),
            ("ev", ""),
            ("", ""),
            ("events", "events"),
            ("evn", "events"),
            ("zxq", "events"),
            ("eee", "resolve_everything_value"),
            ("globe", "🌍 globe"),
            ("EVENTS", "events"),
            ("ev", "events_are_everywhere"),
            ("events_table_name", "ev"),
            ("Mc", "MiXeD CaSe"),
        ]
        for (query, target) in pairs {
            let byStrings = FuzzyMatcher.match(query: query, target: target)
            let byTargetChars = FuzzyMatcher.match(query: query, targetChars: Array(target.lowercased()))
            let byBoth = FuzzyMatcher.match(
                queryChars: Array(query.lowercased()),
                targetChars: Array(target.lowercased())
            )
            XCTAssertEqual(
                byTargetChars, byStrings,
                "query: \(query.debugDescription) target: \(target.debugDescription)"
            )
            XCTAssertEqual(
                byBoth, byStrings,
                "query: \(query.debugDescription) target: \(target.debugDescription)"
            )
        }
    }

    // MARK: Rank identity against the pre-change implementation

    private func searchableItem(
        id: String,
        title: String,
        searchText: String? = nil,
        rank: Int? = nil,
        frequency: Int? = nil
    ) -> CommandPaletteItem {
        CommandPaletteItem(
            id: id,
            title: title,
            subtitle: nil,
            destination: .action(.refreshPage),
            recencyRank: rank,
            frequency: frequency,
            searchText: searchText
        )
    }

    /// Mirrors the pre-change `rank`: the query lowered once per candidate via
    /// `match(query:targetChars:)` against `searchText ?? title`, with the
    /// same score/recency/frequency/title ordering and result cap.
    private func legacyRank(_ items: [CommandPaletteItem], query: String) -> CommandPaletteModel.RankedResults {
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else {
            // Same ordering key as the production recency path (no title
            // tiebreak there); Swift's stable sort keeps tied input order.
            let sorted = items.sorted { lhs, rhs in
                let leftRank = lhs.recencyRank ?? Int.max
                let rightRank = rhs.recencyRank ?? Int.max
                if leftRank != rightRank { return leftRank < rightRank }
                let leftFrequency = lhs.frequency ?? 0
                let rightFrequency = rhs.frequency ?? 0
                return leftFrequency > rightFrequency
            }
            let capped = Array(sorted.prefix(CommandPaletteModel.maximumResults))
            return CommandPaletteModel.RankedResults(
                items: capped,
                isTruncated: sorted.count > capped.count
            )
        }
        let scored: [(item: CommandPaletteItem, score: Int)] = items.compactMap { item in
            FuzzyMatcher.match(query: query, targetChars: Array((item.searchText ?? item.title).lowercased()))
                .map { (item, $0.score) }
        }
        let sorted = scored.sorted { lhs, rhs in
            if lhs.score != rhs.score { return lhs.score > rhs.score }
            let leftRank = lhs.item.recencyRank ?? Int.max
            let rightRank = rhs.item.recencyRank ?? Int.max
            if leftRank != rightRank { return leftRank < rightRank }
            let leftFrequency = lhs.item.frequency ?? 0
            let rightFrequency = rhs.item.frequency ?? 0
            if leftFrequency != rightFrequency { return leftFrequency > rightFrequency }
            return lhs.item.title.localizedStandardCompare(rhs.item.title) == .orderedAscending
        }
        let capped = Array(sorted.prefix(CommandPaletteModel.maximumResults))
        return CommandPaletteModel.RankedResults(
            items: capped.map(\.item),
            isTruncated: sorted.count > capped.count
        )
    }

    func testRankMatchesPreChangeImplementation() {
        let model = CommandPaletteModel()
        var items: [CommandPaletteItem] = [
            searchableItem(id: "a", title: "tenant_alpha", searchText: "prod tenant_alpha orders", rank: 4, frequency: 2),
            searchableItem(id: "b", title: "tenant_beta", searchText: "prod tenant_beta orders", rank: 4, frequency: 8),
            searchableItem(id: "c", title: "tenant_gamma", rank: 4, frequency: 8),
            searchableItem(id: "d", title: "tenant_delta", searchText: "prod tenant_delta archive", rank: 7, frequency: 99),
            searchableItem(id: "e", title: "unrelated_table", rank: 0, frequency: 1),
        ]
        items += (0..<70).map { index in
            searchableItem(id: "bulk-\(index)", title: "tenant_bulk_\(index)")
        }
        for query in ["tenant", "TENANT", "tenant_b", "bulk_1", "prod orders", "", "   "] {
            let actual = model.rank(items, matching: query)
            let expected = legacyRank(items, query: query)
            XCTAssertEqual(
                actual.items.map(\.id), expected.items.map(\.id),
                "query: \(query.debugDescription)"
            )
            XCTAssertEqual(actual.isTruncated, expected.isTruncated, "query: \(query.debugDescription)")
        }
    }

    func testLoweredTitleCacheHoldsBeyond4096Entries() {
        XCTAssertEqual(CommandPaletteModel.loweredTitleCacheCapacity, 16_384)
        let before = CommandPaletteModel.loweredTitleCache.withLock { $0.count }
        let model = CommandPaletteModel()
        let items = (0..<5000).map { index in
            CommandPaletteItem(
                id: "cache-probe-\(index)",
                title: "cache_probe_table_\(index)",
                subtitle: nil,
                destination: .action(.refreshPage)
            )
        }

        let first = model.rank(items, matching: "cache_probe")
        let afterFirst = CommandPaletteModel.loweredTitleCache.withLock { $0.count }
        XCTAssertEqual(afterFirst - before, 5000, "no eviction/reset while under capacity")

        let second = model.rank(items, matching: "cache_probe")
        let afterSecond = CommandPaletteModel.loweredTitleCache.withLock { $0.count }
        XCTAssertEqual(afterSecond, afterFirst, "second pass is fully cached")
        XCTAssertEqual(second.items.map(\.id), first.items.map(\.id))
    }

    // MARK: Navigation history recent entries

    func testRecentEntriesAreNewestFirstAndDeduplicatedByTable() {
        var history = TableNavigationHistory()
        let alpha = ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "db"), name: "alpha")
        let beta = ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "db"), name: "beta")
        let contextA = UUID()

        history.recordVisit(TableHistoryEntry(contextID: contextA, table: alpha), comingFrom: nil)
        // Only the second visit records an entry: alpha becomes the newest
        // stacked destination while beta remains the current view.
        history.recordVisit(TableHistoryEntry(contextID: contextA, table: beta), comingFrom: TableHistoryEntry(contextID: contextA, table: alpha))
        let entries = history.recentEntries()
        XCTAssertEqual(entries.map(\.table.name), ["alpha"])
    }
}
