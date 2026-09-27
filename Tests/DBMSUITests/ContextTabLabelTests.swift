@testable import DBMSUI
import XCTest

/// Covers the compact tab-strip label split: table name is promoted to the
/// primary (visible) text while the profile/database path is demoted to the
/// tooltip, so tab tiles stay narrow with many tabs open.
final class ContextTabLabelTests: XCTestCase {
    func testTableSelectedSplitsTableNameFromTooltip() {
        let label = ContextTabLabel.resolve(fullTitle: "Prod · tenant_a › users")

        XCTAssertEqual(label.primary, "users")
        XCTAssertEqual(label.tooltip, "Prod · tenant_a › users")
    }

    func testNoTableSelectedShowsFullTitleWithNoTooltip() {
        let label = ContextTabLabel.resolve(fullTitle: "Prod · tenant_a")

        XCTAssertEqual(label.primary, "Prod · tenant_a")
        XCTAssertNil(label.tooltip)
    }

    func testNoDatabaseSelectedShowsFullTitleWithNoTooltip() {
        let label = ContextTabLabel.resolve(fullTitle: "New Tab")

        XCTAssertEqual(label.primary, "New Tab")
        XCTAssertNil(label.tooltip)
    }

    func testTableNameContainingSeparatorSubstringIsNotMisparsed() {
        let label = ContextTabLabel.resolve(fullTitle: "Prod · tenant_a › orders › archive")

        XCTAssertEqual(label.primary, "orders › archive")
        XCTAssertEqual(label.tooltip, "Prod · tenant_a › orders › archive")
    }
}
