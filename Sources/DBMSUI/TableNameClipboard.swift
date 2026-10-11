import AppKit

/// Clipboard writes for table name actions.
///
/// The pasteboard is injectable so the copy behavior is testable without
/// touching the developer's real clipboard.
enum TableNameClipboard {
    @MainActor
    static func copyTableName(_ tableName: String, to pasteboard: NSPasteboard = .general) {
        pasteboard.clearContents()
        pasteboard.setString(tableName, forType: .string)
    }
}
