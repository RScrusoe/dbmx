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
