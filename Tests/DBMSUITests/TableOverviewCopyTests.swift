@testable import DBMSUI
import XCTest

final class TableOverviewCopyTests: XCTestCase {
    func testIdleDescriptionInterpolatesTheTableName() {
        XCTAssertEqual(
            TableOverviewCopy.idleDescription(tableName: "orders"),
            "Load schema, index, and table statistics for orders."
        )
    }

    func testIdleDescriptionKeepsUnusualTableNamesVerbatim() {
        XCTAssertEqual(
            TableOverviewCopy.idleDescription(tableName: "`weird (name)`"),
            "Load schema, index, and table statistics for `weird (name)`."
        )
    }
}
