import AppKit
import XCTest
@testable import DBMSUI

/// Pins the sidebar table-name copy: right-click "Copy Table Name" and
/// double-click both land the verbatim table name on the clipboard for
/// pasting into the query editor.
@MainActor
final class TableNameClipboardTests: XCTestCase {
    func testCopyTableNamePutsTheTableNameOnTheClipboard() {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("MyDBMSTableNameTests"))

        TableNameClipboard.copyTableName("audit_log", to: pasteboard)

        XCTAssertEqual(pasteboard.string(forType: .string), "audit_log")
    }

    func testCopyTableNameReplacesEarlierClipboardContents() {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("MyDBMSTableNameTestsReplace"))
        TableNameClipboard.copyTableName("users", to: pasteboard)

        TableNameClipboard.copyTableName("orders", to: pasteboard)

        XCTAssertEqual(pasteboard.string(forType: .string), "orders")
    }
}
