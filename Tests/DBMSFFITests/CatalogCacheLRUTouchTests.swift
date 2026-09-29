@testable import DBMSFFI
import XCTest

/// Pins the LRU-touch path of `ExplorerCatalogCache.value(for:)` (reached via
/// the public-ish `databases(for:)` / `tables(for:)` readers): a read keeps
/// the value reachable and moves it to most-recently-used, a missing-key read
/// disturbs nothing, and byte accounting plus `Mutation` results are unchanged.
final class CatalogCacheLRUTouchTests: XCTestCase {
    private var profileA: String { "lru-a" }
    private var profileB: String { "lru-b" }
    private var mainDatabase: ExplorerDatabase {
        ExplorerDatabase(profileID: profileA, name: String(repeating: "m", count: 128))
    }

    private func databases(_ profileID: String, name: String) -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [ExplorerDatabase(profileID: profileID, name: name)], hasMore: false)
    }

    private func tables(_ database: ExplorerDatabase, name: String) -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [ExplorerTable(database: database, name: name)], hasMore: false)
    }

    private func measuredBytes(
        databases catalog: ExplorerCatalogResult<ExplorerDatabase>? = nil,
        profileID: String = "",
        tables tableCatalog: ExplorerCatalogResult<ExplorerTable>? = nil,
        database: ExplorerDatabase? = nil
    ) -> Int {
        var measurer = ExplorerCatalogCache(maximumBytes: .max)
        if let catalog { measurer.insertDatabases(catalog, profileID: profileID) }
        if let tableCatalog, let database { measurer.insertTables(tableCatalog, database: database) }
        return measurer.byteCount
    }

    func testReadMovesEntryToMostRecentlyUsed() {
        let databaseA = databases(profileA, name: String(repeating: "a", count: 128))
        let tablesMain = tables(mainDatabase, name: String(repeating: "b", count: 128))
        let databaseB = databases(profileB, name: "g")
        let aBytes = measuredBytes(databases: databaseA, profileID: profileA)
        let bBytes = measuredBytes(tables: tablesMain, database: mainDatabase)
        let cBytes = measuredBytes(databases: databaseB, profileID: profileB)
        XCTAssertLessThan(cBytes, min(aBytes, bBytes), "the third insert must evict exactly one entry")

        // Touching the OLDER entry (A) saves it; the untouched B is evicted.
        var cache = ExplorerCatalogCache(maximumBytes: aBytes + bBytes)
        XCTAssertEqual(
            cache.insertDatabases(databaseA, profileID: profileA),
            ExplorerCatalogCache.Mutation(stored: true, evictedEntryCount: 0)
        )
        XCTAssertEqual(
            cache.insertTables(tablesMain, database: mainDatabase),
            ExplorerCatalogCache.Mutation(stored: true, evictedEntryCount: 0)
        )
        XCTAssertEqual(cache.count, 2)
        XCTAssertEqual(cache.byteCount, aBytes + bBytes)
        XCTAssertEqual(cache.databases(for: profileA), databaseA)

        XCTAssertEqual(
            cache.insertDatabases(databaseB, profileID: profileB),
            ExplorerCatalogCache.Mutation(stored: true, evictedEntryCount: 1)
        )
        XCTAssertEqual(cache.databases(for: profileA), databaseA, "the touched entry must survive")
        XCTAssertNil(cache.tables(for: mainDatabase), "the untouched entry must be evicted")
        XCTAssertEqual(cache.databases(for: profileB), databaseB)
        XCTAssertEqual(cache.count, 2)
        XCTAssertEqual(cache.byteCount, aBytes + cBytes)

        // Mirrored: touching B saves it while A is evicted.
        var mirrored = ExplorerCatalogCache(maximumBytes: aBytes + bBytes)
        mirrored.insertDatabases(databaseA, profileID: profileA)
        mirrored.insertTables(tablesMain, database: mainDatabase)
        XCTAssertEqual(mirrored.tables(for: mainDatabase), tablesMain)

        XCTAssertEqual(
            mirrored.insertDatabases(databaseB, profileID: profileB),
            ExplorerCatalogCache.Mutation(stored: true, evictedEntryCount: 1)
        )
        XCTAssertNil(mirrored.databases(for: profileA), "the untouched entry must be evicted")
        XCTAssertEqual(mirrored.tables(for: mainDatabase), tablesMain, "the touched entry must survive")
        XCTAssertEqual(mirrored.databases(for: profileB), databaseB)
        XCTAssertEqual(mirrored.count, 2)
        XCTAssertEqual(mirrored.byteCount, bBytes + cBytes)
    }

    func testMissingReadLeavesRecencyAndAccountingUnchanged() {
        let databaseA = databases(profileA, name: String(repeating: "a", count: 128))
        let tablesMain = tables(mainDatabase, name: String(repeating: "b", count: 128))
        let databaseB = databases(profileB, name: "g")
        let aBytes = measuredBytes(databases: databaseA, profileID: profileA)
        let bBytes = measuredBytes(tables: tablesMain, database: mainDatabase)

        var cache = ExplorerCatalogCache(maximumBytes: aBytes + bBytes)
        cache.insertDatabases(databaseA, profileID: profileA)
        cache.insertTables(tablesMain, database: mainDatabase)
        let bytesBefore = cache.byteCount

        XCTAssertNil(cache.databases(for: "no-such-profile"))
        XCTAssertNil(cache.tables(for: ExplorerDatabase(profileID: "no-such-profile", name: "nope")))
        XCTAssertEqual(cache.byteCount, bytesBefore, "missing reads must not change accounting")
        XCTAssertEqual(cache.count, 2)

        // A is still LRU (the missing reads touched nothing), so inserting C
        // evicts A while B survives.
        cache.insertDatabases(databaseB, profileID: profileB)
        XCTAssertNil(cache.databases(for: profileA))
        XCTAssertEqual(cache.tables(for: mainDatabase), tablesMain)
        XCTAssertEqual(cache.databases(for: profileB), databaseB)
    }

    func testRemoveAllPathsStillBehave() {
        let databaseA = databases(profileA, name: String(repeating: "a", count: 64))
        let tablesMain = tables(mainDatabase, name: String(repeating: "b", count: 64))
        let databaseB = databases(profileB, name: "g")
        let cBytes = measuredBytes(databases: databaseB, profileID: profileB)

        var cache = ExplorerCatalogCache()
        cache.insertDatabases(databaseA, profileID: profileA)
        cache.insertTables(tablesMain, database: mainDatabase)
        cache.insertDatabases(databaseB, profileID: profileB)
        XCTAssertEqual(cache.count, 3)

        cache.removeAll(forProfileID: profileA)
        XCTAssertNil(cache.databases(for: profileA))
        XCTAssertNil(cache.tables(for: mainDatabase))
        XCTAssertEqual(cache.databases(for: profileB), databaseB)
        XCTAssertEqual(cache.count, 1)
        XCTAssertEqual(cache.byteCount, cBytes)

        cache.removeAll()
        XCTAssertNil(cache.databases(for: profileB))
        XCTAssertEqual(cache.count, 0)
        XCTAssertEqual(cache.byteCount, 0)
    }
}
