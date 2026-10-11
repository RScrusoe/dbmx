import Foundation

/// Local, allocation-light catalog search over bounded in-memory catalogs
/// (database and table names). No I/O, no FFI, no server round trips.
///
/// Matching semantics: the query is split into whitespace-separated tokens,
/// and every token must appear case-insensitively in the name, scanning left
/// to right. "nor mul" matches `north_multitenant`; "auto work" matches
/// `background_workflow`. Reversed tokens ("mul nor") do not match, which
/// keeps results predictable.
///
/// Ranking gives high preference to starting matches: names beginning with
/// the whole query sort first, then names whose first token hit is earliest.
/// Ties keep the catalog's original order.
public enum CatalogSearch {
    /// Returns matching items best-first. An empty or whitespace-only query
    /// returns the input unchanged.
    public static func filter<T>(_ items: [T], name: KeyPath<T, String>, query: String) -> [T] {
        let loweredQuery = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !loweredQuery.isEmpty else { return items }
        let tokens = loweredQuery.split(whereSeparator: { $0.isWhitespace })

        // Sorts offsets rather than generic items so the sort moves small
        // tuples instead of copying each catalog element.
        var ranked: [(offset: Int, rank: Int)] = []
        ranked.reserveCapacity(min(items.count, 64))
        for (offset, item) in items.enumerated() {
            if let rank = rank(name: item[keyPath: name], tokens: tokens, loweredQuery: loweredQuery) {
                ranked.append((offset, rank))
            }
        }
        ranked.sort { lhs, rhs in
            lhs.rank == rhs.rank ? lhs.offset < rhs.offset : lhs.rank < rhs.rank
        }
        return ranked.map { items[$0.offset] }
    }

    private static func rank(
        name: String,
        tokens: [Substring],
        loweredQuery: String
    ) -> Int? {
        let loweredName = name.lowercased()
        var cursor = loweredName.startIndex
        var firstIndex: Int?
        for token in tokens {
            guard let range = loweredName.range(of: token, range: cursor..<loweredName.endIndex) else {
                return nil
            }
            if firstIndex == nil {
                firstIndex = loweredName.distance(from: loweredName.startIndex, to: range.lowerBound)
            }
            cursor = range.upperBound
        }
        guard let firstIndex else { return nil }
        let prefixTier = loweredName.hasPrefix(loweredQuery) ? 0 : 1
        // Names are short identifiers; 1_000_000 keeps tiers disjoint while
        // ordering by earliest first-token hit within a tier.
        return prefixTier * 1_000_000 + firstIndex
    }
}
