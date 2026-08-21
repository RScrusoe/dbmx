import AppKit
import DBMSFFI
import SwiftUI

/// The Query destination: SQL editor on top, bounded results grid below.
public struct QueryDetailView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    @State private var sql = ""
    @State private var rowLimit = 200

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
                    viewModel.runQuery(sql: sql, rowLimit: rowLimit)
                } label: {
                    Label("Run", systemImage: "play.fill")
                }
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!viewModel.canRunQuery || sql.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityIdentifier("run-query")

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
                onRunQuery: { viewModel.runQuery(sql: sql, rowLimit: rowLimit) },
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
                }
            )
            .padding(.horizontal, 12)
            .padding(.bottom, 10)
        }
        .background(.bar)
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
                    onContextMenu: { _ in nil }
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
}
