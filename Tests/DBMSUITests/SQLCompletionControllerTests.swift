import AppKit
import DBMSFFI
import XCTest
@testable import DBMSUI

/// Headless-safe coverage for the SQL suggestion panel lifecycle. No test
/// orders a panel front; window operations are covered by review and the
/// running app.
@MainActor
final class SQLCompletionControllerTests: XCTestCase {
    private func keyword(_ label: String) -> ExplorerSQLCompletion {
        ExplorerSQLCompletion(kind: .keyword, label: label, detail: "keyword")
    }

    func testPanelHidesItselfWhenTheAppDeactivates() {
        let controller = SQLCompletionController()
        XCTAssertTrue(
            controller.hidesWhenAppDeactivates,
            "Minimizing or hiding the app must never strand suggestions on screen."
        )
    }

    func testMiniaturizeNotificationDismissesSuggestions() {
        let controller = SQLCompletionController()
        controller.update(items: [keyword("SELECT"), keyword("FROM")])
        XCTAssertEqual(controller.items.count, 2)

        NotificationCenter.default.post(name: NSWindow.didMiniaturizeNotification, object: nil)

        XCTAssertTrue(
            controller.items.isEmpty,
            "A miniaturized window must not leave a floating suggestion panel behind."
        )
    }

    func testEmptyShowHidesInsteadOfPresenting() {
        let controller = SQLCompletionController()
        controller.update(items: [keyword("WHERE")])
        controller.show(items: [], anchoredToScreenRect: .zero, parent: nil)
        XCTAssertTrue(controller.items.isEmpty)
        XCTAssertFalse(controller.isVisible)
    }

    func testUpdateResetsSelectionState() {
        let controller = SQLCompletionController()
        controller.update(items: [keyword("SELECT")])
        XCTAssertEqual(controller.items.map(\.label), ["SELECT"])
        // The panel was never ordered front, so guarded key handling stays
        // quiet rather than acting on an invisible list.
        XCTAssertFalse(controller.moveSelection(delta: 1))
        XCTAssertNil(controller.accept())
    }

    func testHideClearsItemsAndSelection() {
        let controller = SQLCompletionController()
        controller.update(items: [keyword("SELECT"), keyword("AND")])
        controller.hide()
        XCTAssertTrue(controller.items.isEmpty)
        XCTAssertNil(controller.accept())
    }
}
