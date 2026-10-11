import Foundation

/// Physical key codes the window-level router inspects. Centralized so the
/// Escape path and the arrow-walk paths cannot drift apart.
enum WindowKeyCode {
    static let escape: UInt16 = 53
    static let downArrow: UInt16 = 125
    static let upArrow: UInt16 = 126
}

/// Every layer the window can stack, ordered topmost first. The raw values
/// *are* the stacking order Escape follows, so `allCases` is the resolution
/// order and adding a layer is a single line here plus its state field.
enum EscapeLayer: Int, CaseIterable, Comparable {
    /// Write confirmation raised from a cell edit.
    case writeConfirmation
    /// New/edit connection sheet.
    case profileEditor
    /// Database chooser sheet.
    case databaseChooser
    /// Full-window command palette scrim.
    case commandPalette
    /// Cell value modal over the active tab's detail container.
    case cellInspector
    /// Caret-anchored SQL suggestion panel. Sits above the browse layers
    /// because browse state (an open row panel, the scratchpad) survives a
    /// switch into Query mode, and Escape there must dismiss the suggestions
    /// rather than close a panel the user cannot even see.
    case sqlCompletion
    /// Inline in-page find pill.
    case gridFind
    /// Floating investigation scratchpad.
    case scratchpad
    /// Docked right-hand row detail panel.
    case rowDetail
    /// Table sidebar search field. Focus-gated: it only participates while the
    /// sidebar owns the keyboard, so Escape elsewhere is never stolen.
    case tableSearch

    static func < (lhs: Self, rhs: Self) -> Bool { lhs.rawValue < rhs.rawValue }
}

/// What one Escape press does. Every case except `none` is a dismissal the app
/// owns, so the router consumes the key and the press can never fall through to
/// AppKit's window-level default (which is "exit full screen").
enum EscapeAction: Equatable {
    case none
    case cancelWrite
    case dismissProfileEditor
    case dismissDatabaseChooser
    case dismissCommandPalette
    case dismissCellInspector
    case dismissSQLCompletion
    case closeGridFind
    case hideScratchpad
    case clearRowDetailColumnFilter
    case closeRowDetail
    case clearTableSearch
    case clearTableHighlight

    /// True when the app owns this press and must swallow the key event.
    var isHandled: Bool { self != .none }
}

/// Snapshot of everything that can answer an Escape press. Captured by value so
/// routing is a pure decision with no view or window access, which is what
/// makes the ordering directly testable.
struct EscapeLayerState: Equatable {
    /// An AppKit alert or confirmation dialog is up. Those run their own modal
    /// loop and own Escape; the router must stand down entirely so their
    /// Cancel/OK buttons keep working.
    var alertPresented = false
    var writeConfirmationPresented = false
    var profileEditorPresented = false
    var databaseChooserPresented = false
    var commandPalettePresented = false
    var cellInspectorPresented = false
    var sqlCompletionPresented = false
    var gridFindPresented = false
    var scratchpadPresented = false
    var rowDetailPresented = false
    var rowDetailColumnFilter = ""
    var tableSearchText = ""
    var tableSearchFocused = false

    /// Presentation-state mutation, kept beside `isPresented` so the two can
    /// never describe different mappings.
    mutating func setPresented(_ layer: EscapeLayer, _ presented: Bool) {
        switch layer {
        case .writeConfirmation: writeConfirmationPresented = presented
        case .profileEditor: profileEditorPresented = presented
        case .databaseChooser: databaseChooserPresented = presented
        case .commandPalette: commandPalettePresented = presented
        case .cellInspector: cellInspectorPresented = presented
        case .sqlCompletion: sqlCompletionPresented = presented
        case .gridFind: gridFindPresented = presented
        case .scratchpad: scratchpadPresented = presented
        case .rowDetail: rowDetailPresented = presented
        case .tableSearch: tableSearchFocused = presented
        }
    }

    func isPresented(_ layer: EscapeLayer) -> Bool {
        switch layer {
        case .writeConfirmation: writeConfirmationPresented
        case .profileEditor: profileEditorPresented
        case .databaseChooser: databaseChooserPresented
        case .commandPalette: commandPalettePresented
        case .cellInspector: cellInspectorPresented
        case .sqlCompletion: sqlCompletionPresented
        case .gridFind: gridFindPresented
        case .scratchpad: scratchpadPresented
        case .rowDetail: rowDetailPresented
        case .tableSearch: tableSearchFocused
        }
    }
}

/// The single authority for "what does Escape do right now".
///
/// Every Escape press resolves through here exactly once, from one
/// window-level key monitor, so layering is decided by `EscapeLayer`'s declared
/// order instead of by whichever `NSEvent` monitor happened to register last.
/// Nothing below this type competes for the key: individual views no longer
/// install Escape handling of their own.
enum EscapeRouter {
    /// Topmost presented layer, ignoring AppKit alerts. Callers that need to
    /// know whether a lower layer may still react to *other* keys (the row
    /// panel's arrow walking) ask this instead of tracking presentation by hand.
    static func topmostLayer(in state: EscapeLayerState) -> EscapeLayer? {
        EscapeLayer.allCases.first { state.isPresented($0) }
    }

    /// Resolves one Escape press. `.none` means the app has nothing to
    /// dismiss, and the key is passed on untouched.
    static func resolve(_ state: EscapeLayerState) -> EscapeAction {
        // An alert owns Escape outright. Resolving anything here would close a
        // layer *behind* the alert and leave the alert stranded.
        guard !state.alertPresented else { return .none }
        guard let topmost = topmostLayer(in: state) else { return .none }
        return action(for: topmost, state: state)
    }

    private static func action(for layer: EscapeLayer, state: EscapeLayerState) -> EscapeAction {
        switch layer {
        case .writeConfirmation:
            return .cancelWrite
        case .profileEditor:
            return .dismissProfileEditor
        case .databaseChooser:
            return .dismissDatabaseChooser
        case .commandPalette:
            return .dismissCommandPalette
        case .cellInspector:
            return .dismissCellInspector
        case .sqlCompletion:
            return .dismissSQLCompletion
        case .gridFind:
            return .closeGridFind
        case .scratchpad:
            return .hideScratchpad
        case .rowDetail:
            return rowDetailAction(columnFilter: state.rowDetailColumnFilter)
        case .tableSearch:
            return state.tableSearchText.isEmpty ? .clearTableHighlight : .clearTableSearch
        }
    }

    /// The panel's own two-stage rule stays the single definition of it, so the
    /// routing tests that already pin that behaviour keep their meaning. The
    /// cell inspector outranks the panel, so reaching this case already means
    /// no modal is above it.
    private static func rowDetailAction(columnFilter: String) -> EscapeAction {
        switch RowDetailEscapeAction.resolve(
            columnFilter: columnFilter,
            cellInspectorPresented: false,
            rowDetailPresented: true
        ) {
        case .clearFilter: return .clearRowDetailColumnFilter
        case .closePanel: return .closeRowDetail
        case .forwardToSheet, .none: return .none
        }
    }
}

/// Which layer owns the vertical arrow keys for one press. Arrows are separate
/// from Escape because most layers want them: a text field needs caret
/// movement, the grid needs row selection. Only layers that explicitly claim
/// them get them, everything else keeps native behavior.
enum ArrowKeyOwner: Equatable {
    case none
    case commandPalette
    case rowDetail

    var isPanelOwner: Bool { self == .rowDetail }
    var isPaletteOwner: Bool { self == .commandPalette }
}

enum ArrowKeyRouter {
    static func resolve(_ state: EscapeLayerState) -> ArrowKeyOwner {
        guard !state.alertPresented else { return .none }
        // A focused text field owns its own arrows, even while a lower layer
        // that also wants them is presented. The sidebar's search field is the
        // case that matters: without this the row panel's window-level monitor
        // walks rows while the user is trying to move through the table list.
        if state.tableSearchFocused { return .none }
        switch EscapeRouter.topmostLayer(in: state) {
        case .commandPalette: return .commandPalette
        case .rowDetail: return .rowDetail
        // Every other layer either has no arrow meaning or genuinely needs the
        // keys (the cell editor's text view, the find pill's field).
        case .writeConfirmation, .profileEditor, .databaseChooser, .cellInspector,
             .sqlCompletion, .gridFind, .scratchpad, .tableSearch, nil:
            return .none
        }
    }
}
