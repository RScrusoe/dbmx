@testable import DBMSUI
import XCTest

final class RowDetailEscapeTargetTests: XCTestCase {
    func testFirstEscapeTargetsCellInspectorWhenBothLayersArePresented() {
        XCTAssertEqual(
            RowDetailEscapeTarget.resolve(cellInspectorPresented: true, rowDetailPresented: true),
            .cellInspector
        )
    }

    func testSecondEscapeTargetsPanelAfterCellInspectorDismisses() {
        // This models the two user-visible Escape presses: the first is
        // forwarded to the sheet, then the sheet is gone before the second.
        var cellInspectorPresented = true
        XCTAssertEqual(
            RowDetailEscapeTarget.resolve(cellInspectorPresented: cellInspectorPresented, rowDetailPresented: true),
            .cellInspector
        )

        cellInspectorPresented = false
        XCTAssertEqual(
            RowDetailEscapeTarget.resolve(cellInspectorPresented: cellInspectorPresented, rowDetailPresented: true),
            .rowDetail
        )
    }

    func testPanelOnlyEscapeTargetsRowDetail() {
        XCTAssertEqual(
            RowDetailEscapeTarget.resolve(cellInspectorPresented: false, rowDetailPresented: true),
            .rowDetail
        )
    }

    func testEscapeIsIgnoredWhenNeitherLayerIsPresented() {
        XCTAssertEqual(
            RowDetailEscapeTarget.resolve(cellInspectorPresented: false, rowDetailPresented: false),
            .none
        )
    }
}
