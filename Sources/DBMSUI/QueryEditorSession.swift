import Foundation

/// Query editor state that must outlive the editor view.
///
/// The Query destination is torn down and rebuilt every time the shell leaves
/// Query mode, so `@State` inside `QueryDetailView` is discarded on the way to
/// Browse and cannot come back. Owning the draft here keeps an investigation's
/// SQL intact across that round trip.
@MainActor
public final class QueryEditorSession: ObservableObject {
    /// The editor's live text. Splitting happens here, once per edit, so body
    /// evaluations and caret moves read `statements` instead of rescanning.
    @Published public var sql: String = "" {
        didSet {
            statements = SQLStatementSplitter.statements(in: sql)
            utf16Length = (sql as NSString).length
        }
    }
    /// Executable segments of `sql`, kept in step with every edit.
    public private(set) var statements: [SQLStatementSegment] = []
    public private(set) var utf16Length = 0
    /// Rows requested per statement, shared by Run Statement and Run File.
    @Published public var rowLimit: Int = 200

    public init() {}
}

/// Keeps the session alive across shell rebuilds without subscribing the shell
/// to its keystrokes.
///
/// The shell must not hold the session as `@StateObject`: that subscribes the
/// shell's body to every character typed, re-running the whole shell — tab
/// strip, sidebar catalog, detail — per keystroke. Holding this in `@State`
/// and vending the inner object keeps the same lifetime with an unobserved
/// owner; only `QueryDetailView` observes the session, so a keystroke
/// re-renders the editor alone.
@MainActor
public final class QueryEditorSessionHolder {
    public let session: QueryEditorSession

    public init(session: QueryEditorSession = QueryEditorSession()) {
        self.session = session
    }
}