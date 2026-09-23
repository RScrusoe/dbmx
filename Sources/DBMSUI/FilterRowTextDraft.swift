import Foundation

/// Local text-editing state for one filter row's value editors.
///
/// Keystrokes accumulate here without touching the view model. Publishing
/// every keystroke to the view model invalidates the whole shell, which
/// reconciles the thousand-row sidebar list per character and makes typing
/// lag. Commit points (Return, focus loss, Apply-click focus resignation)
/// flush once through the normal setters, so committed state is identical.
struct FilterRowTextDraft: Equatable {
    var value: String?
    var secondValue: String?

    var isEditing: Bool { value != nil || secondValue != nil }

    /// Text to display in the value editor: the in-progress draft, if any.
    func displayValue(committed: String) -> String { value ?? committed }

    /// Text to display in the second value editor.
    func displaySecondValue(committed: String) -> String { secondValue ?? committed }

    /// Flushes an in-progress edit. Returns the texts to commit, or nil when
    /// nothing changed, and always clears the draft so a commit echo from the
    /// view model never replays.
    mutating func takeCommit(row: ExplorerFilterRow) -> (value: String, secondValue: String)? {
        let newValue = value ?? row.value
        let newSecondValue = secondValue ?? row.secondValue
        value = nil
        secondValue = nil
        guard newValue != row.value || newSecondValue != row.secondValue else { return nil }
        return (newValue, newSecondValue)
    }
}
