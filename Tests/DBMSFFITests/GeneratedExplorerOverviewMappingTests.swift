import XCTest
@testable import DBMSFFI
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

final class GeneratedExplorerOverviewMappingTests: XCTestCase {
    #if canImport(my_dbms_ffi)
    func testOverviewMappingCarriesRichStatsAndIndexCardinality() {
        let record = TableOverviewRecord(
            columns: [
                TableColumnRecord(
                    name: "id",
                    dataType: "BIGINT",
                    nullable: false,
                    columnKey: "PRI",
                    isAutoIncrement: true
                )
            ],
            indexes: [
                TableIndexRecord(
                    name: "PRIMARY",
                    columns: ["id"],
                    isUnique: true,
                    isPrimary: true,
                    indexType: "BTREE",
                    cardinality: 42
                )
            ],
            stats: TableStatsRecord(
                engine: "InnoDB",
                collation: "utf8mb4_0900_ai_ci",
                comment: "tenant rows",
                estimatedRows: 42,
                dataLength: 16_384,
                indexLength: 1_024,
                createdAt: "2026-01-02 03:04:05",
                updatedAt: "2026-02-03 04:05:06",
                dataFree: 2_048,
                avgRowLength: 256,
                rowFormat: "Dynamic",
                charset: "utf8mb4",
                autoIncrementNext: 43
            )
        )
        let table = ExplorerTable(
            database: ExplorerDatabase(profileID: "profile-a", name: "tenant_a"),
            name: "users"
        )

        let overview = explorerTableOverview(record, table: table)

        XCTAssertEqual(overview.table, table)
        XCTAssertEqual(overview.columns.count, 1)
        XCTAssertEqual(overview.stats.engine, "InnoDB")
        XCTAssertEqual(overview.stats.collation, "utf8mb4_0900_ai_ci")
        XCTAssertEqual(overview.stats.comment, "tenant rows")
        XCTAssertEqual(overview.stats.estimatedRows, 42)
        XCTAssertEqual(overview.stats.dataLength, 16_384)
        XCTAssertEqual(overview.stats.indexLength, 1_024)
        XCTAssertEqual(overview.stats.createdAt, "2026-01-02 03:04:05")
        XCTAssertEqual(overview.stats.updatedAt, "2026-02-03 04:05:06")
        XCTAssertEqual(overview.stats.dataFree, 2_048)
        XCTAssertEqual(overview.stats.avgRowLength, 256)
        XCTAssertEqual(overview.stats.rowFormat, "Dynamic")
        XCTAssertEqual(overview.stats.charset, "utf8mb4")
        XCTAssertEqual(overview.stats.autoIncrementNext, 43)
        XCTAssertEqual(overview.stats.totalSize, 17_408)
        XCTAssertEqual(overview.indexes.first?.cardinality, 42)

        let absent = TableIndexRecord(
            name: "email_idx",
            columns: ["email"],
            isUnique: false,
            isPrimary: false,
            indexType: "BTREE",
            cardinality: nil
        )
        let unmapped = explorerTableOverview(
            TableOverviewRecord(columns: [], indexes: [absent], stats: TableStatsRecord(
                engine: nil,
                collation: nil,
                comment: nil,
                estimatedRows: nil,
                dataLength: nil,
                indexLength: nil,
                createdAt: nil,
                updatedAt: nil,
                dataFree: nil,
                avgRowLength: nil,
                rowFormat: nil,
                charset: nil,
                autoIncrementNext: nil
            )),
            table: table
        )
        XCTAssertNil(unmapped.indexes.first?.cardinality)
        XCTAssertNil(unmapped.stats.totalSize)
        XCTAssertNil(unmapped.stats.autoIncrementNext)
    }
    #endif
}
