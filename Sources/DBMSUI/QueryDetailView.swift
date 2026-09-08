import AppKit
import DBMSFFI
import SwiftUI

/// The Query destination: SQL editor on top, bounded results grid below.
public struct QueryDetailView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    @State private var sql = ""
    @State private var rowLimit = 200
    @State private var caretUTF16Offset = 0

    public init(viewModel: ExplorerViewModel) {
        self.viewModel = viewModel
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

                Menu {
                    Picker("Row limit", selection: $rowLimit) {
                        ForEach([25, 50, 100, 200, 500], id: \.self) { limit in
                            Text("\(limit)").tag(limit)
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
                text: $sql,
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
                        caretUTF8Offset: caret
                    )) ?? []
                },
                onCaretChange: { caretUTF16Offset = $0 }
            )
            .padding(.horizontal, 12)
            .padding(.bottom, 10)
        }
        .background(.bar)
    }

    private var executableStatements: [SQLStatementSegment] {
        SQLStatementSplitter.statements(in: sql)
    }

    private var canRunAnySQL: Bool {
        viewModel.canRunQuery && !executableStatements.isEmpty
    }

    private var canRunCurrentSQL: Bool {
        canRunAnySQL && SQLStatementSplitter.statement(
            containingUTF16Offset: caretUTF16Offset,
            in: sql
        ) != nil
    }

    private func runStatement() {
        guard let statement = SQLStatementSplitter.statement(
            containingUTF16Offset: caretUTF16Offset,
            in: sql
        ) else { return }
        viewModel.runQuery(sql: statement.text, rowLimit: rowLimit)
    }

    private func runEntireFile() {
        viewModel.runQueryFile(sql: sql, rowLimit: rowLimit)
    }

    @ViewBuilder
    private var resultsPane: some View {
        switch viewModel.queryState {
        case let .loaded(snapshot):
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Text("\(snapshot.cells.count) row\(snapshot.cells.count == 1 ? "" : "s")")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    if snapshot.hasMore {
                        Text("(limit reached — refine the query for more)")
                            .font(.caption)
                            .foregroundStyle(.tertiary)
                    }
                    Spacer()
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 6)
                TableGridView(
                    snapshot: TableGridSnapshot(snapshot: snapshot),
                    onHeaderClick: { _ in },
                    onSelectionChange: { _ in },
                    onContextMenu: { _ in nil },
                    onCellContextMenu: { row, column, _ in
                        makeCellClauseMenu(snapshot: snapshot, row: row, column: column)
                    }
                )
            }
            .accessibilityIdentifier("query-results")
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

    /// Query results have no table browse workspace behind them, so only the
    /// clipboard-oriented clause action applies here.
    private func makeCellClauseMenu(snapshot: ExplorerTableSnapshot, row: Int, column: Int) -> NSMenu? {
        guard snapshot.cells.indices.contains(row), snapshot.columns.indices.contains(column) else { return nil }
        let explorerColumn = snapshot.columns[column]
        let cell = snapshot.cells[row][column]
        let menu = NSMenu(title: "Cell actions")
        menu.autoenablesItems = false
        let target = CellClauseMenuTarget {
            let clause = CellFilterActions.sqlClause(
                columnName: explorerColumn.name,
                rawValue: cell.isNull ? nil : cell.displayText
            )
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(clause, forType: .string)
        }
        let item = NSMenuItem(title: "Copy as filter clause", action: #selector(CellClauseMenuTarget.invoke(_:)), keyEquivalent: "")
        item.target = target
        item.representedObject = target
        menu.addItem(item)
        return menu
    }
}

@MainActor
private final class CellClauseMenuTarget: NSObject {
    private let action: () -> Void

    init(action: @escaping () -> Void) {
        self.action = action
    }

    @objc func invoke(_ sender: Any?) {
        action()
    }
}
