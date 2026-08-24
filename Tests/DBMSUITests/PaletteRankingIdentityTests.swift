@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Ranking output must be identical to the legacy full-sort implementation,
/// including tie order, for both the fuzzy path and the empty-query recency
/// path. The reference here mirrors the pre-optimization algorithms.
final class PaletteRankingIdentityTests: XCTestCase {
    private func orderingKey(for item: CommandPaletteItem) -> (Int, Int) {
        let frequency = item.frequency ?? 0
        return switch item.recencyRank {
        case .some(let recencyRank): (recencyRank, -frequency)
        case .none: (Int.max, -frequency)
        }
    }

    private func legacyRankedByRecency(_ items: [CommandPaletteItem]) -> CommandPaletteModel.RankedResults {
        let sorted = items.sorted { orderingKey(for: $0) < orderingKey(for: $1) }
        let capped = Array(sorted.prefix(50))
        return CommandPaletteModel.RankedResults(items: capped, isTruncated: sorted.count > 50)
    }

    private func legacyFuzzyRank(_ items: [CommandPaletteItem], query: String) -> CommandPaletteModel.RankedResults {
        let scored: [(item: CommandPaletteItem, score: Int)] = items.compactMap { item in
            FuzzyMatcher.match(query: query, target: item.title).map { (item, $0.score) }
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
        let capped = Array(sorted.prefix(50))
        return CommandPaletteModel.RankedResults(items: capped.map(\.item), isTruncated: sorted.count > capped.count)
    }

    private func syntheticCorpus() -> [CommandPaletteItem] {
        var items: [CommandPaletteItem] = []
        for index in 0..<100 {
            let recencyRank: Int? = switch index % 4 {
            case 0: index / 4
            case 1: nil
            case 2: 7
            case 3: Int.max
            default: nil
            }
            let frequency = switch index % 5 {
            case 0: 9
            case 1: 0
            case 2: 3
            case 3: 1
            case 4: 12
            default: 0
            }
            let title = switch index % 7 {
            case 0: "users"
            case 1: "User Events \(index)"
            case 2: "billing_accounts"
            case 3: "Orders"
            case 4: "user_profiles"
            case 5: "ORDERS ARCHIVE \(index)"
            default: "settings\(index)"
            }
            items.append(CommandPaletteItem(
                id: "item-\(index)",
                title: title,
                subtitle: nil,
                destination: .action(.refreshPage),
                recencyRank: recencyRank,
                frequency: frequency
            ))
        }
        return items
    }

    func testEmptyQueryRecencyOrderingMatchesLegacyFullSort() {
        let model = CommandPaletteModel()
        let corpus = syntheticCorpus()
        let actual = model.rank(corpus, matching: "")
        let expected = legacyRankedByRecency(corpus)

        XCTAssertEqual(actual.items, expected.items)
        XCTAssertEqual(actual.isTruncated, expected.isTruncated)
    }

    func testEmptyQueryWithMostlyUnrankedItemsStillMatchesLegacy() {
        var corpus = syntheticCorpus()
        corpus.append(contentsOf: (100..<160).map { index in
            CommandPaletteItem(
                id: "unranked-\(index)",
                title: "table_\(index)",
                subtitle: nil,
                destination: .action(.newTab),
                recencyRank: nil,
                frequency: index % 6
            )
        })
        let model = CommandPaletteModel()
        let actual = model.rank(corpus, matching: "")
        let expected = legacyRankedByRecency(corpus)

        XCTAssertEqual(actual.items, expected.items)
        XCTAssertEqual(actual.isTruncated, expected.isTruncated)
    }

    func testFuzzyQueriesMatchLegacyOrdering() {
        let model = CommandPaletteModel()
        let corpus = syntheticCorpus()
        for query in ["u", "usr", "orders", "USER", "zzz", "s1", "billing"] {
            let actual = model.rank(corpus, matching: query)
            let expected = legacyFuzzyRank(corpus, query: query)
            XCTAssertEqual(actual.items, expected.items, "query: \(query)")
            XCTAssertEqual(actual.isTruncated, expected.isTruncated, "query: \(query)")
        }
    }

    func testPreLoweredTargetCharsProduceIdenticalScores() {
        for target in ["User Events", "users", "ORDERS", "🌍 globe", "", "MiXeD CaSe"] {
            for query in ["u", "ue", "orders", "globe", "mc", ""] {
                let direct = FuzzyMatcher.match(query: query, target: target)
                let lowered = FuzzyMatcher.match(query: query, targetChars: Array(target.lowercased()))
                XCTAssertEqual(direct, lowered, "target: \(target), query: \(query)")
            }
        }
    }

    func testLargeCorpusStaysWithinResultCap() {
        let corpus = (0..<5000).map { index in
            CommandPaletteItem(
                id: "t-\(index)",
                title: "tenant_table_\(index)",
                subtitle: nil,
                destination: .action(.reloadTables),
                recencyRank: index % 60 == 0 ? index / 60 : nil,
                frequency: index % 3
            )
        }
        let model = CommandPaletteModel()

        XCTAssertEqual(model.rank(corpus, matching: "").items.count, 50)
        XCTAssertTrue(model.rank(corpus, matching: "").isTruncated)

        let fuzzy = model.rank(corpus, matching: "tenant")
        XCTAssertEqual(fuzzy.items.count, 50)
        XCTAssertEqual(fuzzy.items, legacyFuzzyRank(corpus, query: "tenant").items)
    }
}
