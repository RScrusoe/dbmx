import DBMSDomain
import XCTest

final class CatalogSearchTests: XCTestCase {
    private struct Entry {
        let name: String
    }

    private func names(_ entries: [Entry]) -> [String] {
        entries.map(\.name)
    }

    private func filter(_ databaseNames: [String], query: String) -> [String] {
        CatalogSearch.filter(databaseNames.map(Entry.init), name: \.name, query: query).map(\.name)
    }

    func testTokenQueryMatchesNamesAcrossSeparators() {
        let databases = ["north_core", "north_multitenant", "system", "tenant_north_multi_tenant"]

        XCTAssertEqual(filter(databases, query: "nor mul"), ["north_multitenant", "tenant_north_multi_tenant"])
        XCTAssertEqual(filter(databases, query: "mul"), ["north_multitenant", "tenant_north_multi_tenant"])
    }

    func testTableTokensMatchUnderscoredNames() {
        let tables = ["background_workflow", "workflow_runs", "background_runs"]

        XCTAssertEqual(
            filter(tables, query: "auto work"),
            ["background_workflow"],
            "'auto work' must find background_workflow"
        )
        XCTAssertEqual(
            filter(tables, query: "work"),
            ["workflow_runs", "background_workflow"],
            "the name starting with the query ranks first"
        )
    }

    func testReversedTokensDoNotMatch() {
        let tables = ["background_workflow"]

        XCTAssertTrue(filter(tables, query: "work back").isEmpty)
    }

    func testStartingMatchesRankFirst() {
        let databases = [
            "tenant_north_multitenant",
            "north_multitenant",
            "multitenant_prod"
        ]

        XCTAssertEqual(
            filter(databases, query: "multi"),
            ["multitenant_prod", "north_multitenant", "tenant_north_multitenant"]
        )
        XCTAssertEqual(filter(databases, query: "multitenant p"), ["multitenant_prod"])
    }

    func testEqualRanksKeepCatalogOrder() {
        let databases = ["tenant_b", "tenant_a"]

        XCTAssertEqual(filter(databases, query: "tenant"), ["tenant_b", "tenant_a"])
    }

    func testCaseAndWhitespaceAreNormalized() {
        let databases = ["North_MultiTenant"]

        XCTAssertEqual(filter(databases, query: "  SEN   mul  "), ["North_MultiTenant"])
    }

    func testEmptyQueryReturnsInputUnchanged() {
        let databases = ["tenant_b", "tenant_a"]

        XCTAssertEqual(filter(databases, query: ""), ["tenant_b", "tenant_a"])
        XCTAssertEqual(filter(databases, query: "   "), ["tenant_b", "tenant_a"])
    }
}
