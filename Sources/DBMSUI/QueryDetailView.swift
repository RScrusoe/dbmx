import AppKit
import DBMSFFI
import SwiftUI

/// The Query destination: SQL editor on top, bounded results grid below.
public struct QueryDetailView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    /// Owns the editor text and row limit so leaving Query mode for Browse and
    /// returning does not discard an in-progress query.
    @ObservedObject var session: QueryEditorSession
    /// Reports the suggestion panel's visibility so the shell can route Escape
    /// to it. See `SQLEditorView.onCompletionVisibilityChange`.
    var onCompletionVisibilityChange: (Bool) -> Void
    /// Bumped by the shell's Escape router to dismiss the suggestion panel.
    var completionDismissRequest: Int
    private static let rowLimits = [25, 50, 100, 200, 500]

    /// The caret lives here rather than in the session: the AppKit text view is
    /// rebuilt with a fresh selection, so a remembered offset would run a
    /// different statement than the caret on screen points at.
    @State private var caretUTF16Offset = 0

    /// Read through the session so a rebuilt editor shows the retained draft.
    var sql: String { session.sql }
    var rowLimit: Int { session.rowLimit }

    public init(
        viewModel: ExplorerViewModel,
        session: QueryEditorSession = QueryEditorSession(),
        onCompletionVisibilityChange: @escaping (Bool) -> Void = { _ in },
        completionDismissRequest: Int = 0
    ) {
        self.viewModel = viewModel
        self.session = session
        self.onCompletionVisibilityChange = onCompletionVisibilityChange
        self.completionDismissRequest = completionDismissRequest
    }

    public var body: some View {
        VStack(spacing: 0) {
            editorPane
                .frame(minHeight: 140, maxHeight: .infinity)
            Divider()
            resultsPane
                .frame(minHeight: 160, maxHeight: .infinity)
        }
        .accessibilityIdentifier("query-detail")
    }

    private var editorPane: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button {
                    runStatement()
                } label: {
                    Label("Run", systemImage: "play.fill")
                }
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!canRunCurrentSQL)
                .accessibilityIdentifier("run-query")

                Menu {
                    Button("Run Statement") { runStatement() }
                        .disabled(!canRunCurrentSQL)
                        .accessibilityIdentifier("run-statement")
                    Button("Run Entire File") { runEntireFile() }
                        .disabled(!canRunAnySQL)
                        .accessibilityIdentifier("run-entire-file")
                } label: {
                    Image(systemName: "chevron.down")
                }
                .menuStyle(.borderlessButton)
                .accessibilityLabel("Run options")

                // Buttons rather than a Picker: a Picker nested in a Menu
                // renders as its own submenu, costing an extra hover to reach
                // values the user can see at a glance.
                Menu {
                    ForEach(Self.rowLimits, id: \.self) { limit in
                        Button {
                            session.rowLimit = limit
                        } label: {
                            if limit == rowLimit {
                                Label("\(limit)", systemImage: "checkmark")
                            } else {
                                Text("\(limit)")
                            }
                        }
                    }
                } label: {
                    Text("Limit \(rowLimit)")
                        .font(.caption.monospacedDigit())
                }
                .menuStyle(.borderedButton)
                .accessibilityLabel("Query row limit")

                if case .loading = viewModel.queryState {
                    ProgressView()
                        .controlSize(.small)
                    Button("Cancel") { viewModel.cancelQuery() }
                        .controlSize(.small)
                }
                Spacer()
                if let running = viewModel.runningQuerySQL,
                   !running.isEmpty, sql.isEmpty {
                    Text("previous run")
                        .font(.caption)
                        .foregroundStyle(.tertiary)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)

            SQLEditorView(
                text: $session.sql,
                onRunQuery: runStatement,
                fetchCompletions: { sqlText, caret in
                    guard
                        let profileID = viewModel.selectedProfileID,
                        let database = viewModel.selectedDatabase
                    else { return [] }
                    return (try? await viewModel.completions(
                        profileID: profileID,
                        database: database.name,
                        sql: sqlText,
                        caretUTF8Offset: caret,
                        activeTable: viewModel.selectedTable?.name
                    )) ?? []
                },
                onCaretChange: { caretUTF16Offset = $0 },
                onCompletionVisibilityChange: onCompletionVisibilityChange,
                completionDismissRequest: completionDismissRequest
            )
            .padding(.horizontal, 12)
            .padding(.bottom, 10)
        }
        .background(.bar)
    }

    private var canRunAnySQL: Bool {
        viewModel.canRunQuery && !session.statements.isEmpty
    }

    private var canRunCurrentSQL: Bool {
        canRunAnySQL && currentStatement != nil
    }

    private var currentStatement: SQLStatementSegment? {
        SQLStatementSplitter.statement(
            containingUTF16Offset: caretUTF16Offset,
            in: session.statements,
            utf16Length: session.utf16Length
        )
    }

    private func runStatement() {
        guard let statement = currentStatement else { return }
        viewModel.runQuery(sql: statement.text, rowLimit: rowLimit)
    }

    private func runEntireFile() {
        viewModel.runQueryFile(sql: sql, rowLimit: rowLimit)
    }

    @ViewBuilder
    private var resultsPane: some View {
        switch viewModel.queryState {
        case let .loaded(snapshot):
            QueryResultsView(viewModel: viewModel, snapshot: snapshot)
        case .loading:
            ContentUnavailableView("Running query…", systemImage: "bolt.horizontal")
        case .empty:
            ContentUnavailableView("No rows", systemImage: "tablecells")
        case let .failed(message):
            ContentUnavailableView {
                Label("Query failed", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            }
            .accessibilityIdentifier("query-failed")
        case .idle:
            ContentUnavailableView(
                "Write a query and press Command-Return",
                systemImage: "chevron.up.chevron.down",
                description: Text("Suggestions include keywords, tables, and columns of referenced tables.")
            )
        }
    }
}
