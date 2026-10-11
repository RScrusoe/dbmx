import AppKit

/// Clipboard writes for column header actions.
///
/// The pasteboard is injectable so the copy behavior is testable without
/// touching the developer's real clipboard.
enum ColumnHeaderClipboard {
    @MainActor
    static func copyColumnName(_ columnName: String, to pasteboard: NSPasteboard = .general) {
        pasteboard.clearContents()
        pasteboard.setString(columnName, forType: .string)
    }
}