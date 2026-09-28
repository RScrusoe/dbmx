import DBMSFFI
import SwiftUI

enum TableSidebarFocus: Hashable {
    case search
    case list
}

/// Compared inputs of `TableSidebarListView`. Equality is synthesized, so every
/// field added here automatically participates in the render-skip check below.
///
/// Synthesized equality compares fields in declaration order, so the cheap
/// scalars come first: a tab switch changes the selection and exits before
/// walking two equal-but-distinct catalog arrays element by element, which
/// SwiftUI otherwise repeats many times per update (~150ms per switch at
/// ~700 tables).
struct TableSidebarListInputs: Equatable {
    let selectedTableID: String?
    let highlightedTableID: String?
    let isListFocused: Bool
    let recentTables: [ExplorerTable]
    let filteredTables: [ExplorerTable]

    init(
        filteredTables: [ExplorerTable],
        recentTables: [ExplorerTable],
        selectedTableID: String?,
        highlightedTableID: String?,
        isListFocused: Bool
    ) {
        self.selectedTableID = selectedTableID
        self.highlightedTableID = highlightedTableID
        self.isListFocused = isListFocused
        self.recentTables = recentTables
        self.filteredTables = filteredTables
    }
}

/// The sidebar's table list, isolated behind value-type inputs.
///
/// Reconciling thousands of sidebar rows costs ~1s with a full catalog, and
/// the shell used to pay it on every publish — including each filter
/// keystroke. The parent applies `.equatable()`, so this subtree re-renders
/// only when its catalog, selection, highlight, or focus actually changes.
/// Action closures and the focus binding are stable storage owned by the
/// parent and deliberately excluded from equality.
///
/// The struct itself is nonisolated so `==` never crosses actor boundaries;
/// rendering still happens on the main actor through `body`, which is where
/// the main-actor-bound callbacks run.
struct TableSidebarListView: View, Equatable {
    let inputs: TableSidebarListInputs
    var focusedTableRegion: FocusState<TableSidebarFocus?>.Binding
    let onSelect: @MainActor (ExplorerTable) -> Void
    let onCommitHighlighted: @MainActor () -> Void
    let onCopyCreateTableSQL: @MainActor (ExplorerTable) -> Void
    let onBeginCompleteExport: @MainActor (ExplorerTable, CompleteTableExportFormat) -> Void
    let onOpenWithoutSavedFilters: @MainActor (ExplorerTable) -> Void
    let onForgetSavedFilters: @MainActor (ExplorerTable) -> Void

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool { lhs.inputs == rhs.inputs }

    /// The catalog rows outside Recent. Recent is the canonical visible row;
    /// rendering a table twice would paint two selections for one table.
    private var catalogRowsExcludingRecent: [ExplorerTable] {
        let recentIDs = Set(inputs.recentTables.map(\.id))
        return inputs.filteredTables.filter { !recentIDs.contains($0.id) }
    }

    private var keyboardTables: [ExplorerTable] {
        TableSidebarKeyboardNavigation.visibleTables(
            filteredTables: inputs.filteredTables,
            recentTables: inputs.recentTables
        )
    }

    var body: some View {
        List {
            if !inputs.recentTables.isEmpty {
                Section("Recent") {
                    ForEach(inputs.recentTables) { table in
                        tableRow(table)
                    }
                }
                Section("All Tables") {
                    ForEach(catalogRowsExcludingRecent) { table in
                        tableRow(table)
                    }
                }
            } else {
                ForEach(inputs.filteredTables) { table in
                    tableRow(table)
                }
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .background(.clear)
        .focusable()
        .focused(focusedTableRegion, equals: .list)
        .onKeyPress(.return) {
            guard inputs.isListFocused else { return .ignored }
            onCommitHighlighted()
            return .handled
        }
        .accessibilityIdentifier("table-list")
    }

    private func tableRow(_ table: ExplorerTable) -> some View {
        let isSelected = table.id == inputs.selectedTableID
        return Button {
            onSelect(table)
        } label: {
            HStack(spacing: 8) {
                Label(table.name, systemImage: "tablecells")
                Spacer(minLength: 0)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.vertical, 1)
        .selectableRow(isSelected ? .selected : (inputs.highlightedTableID == table.id ? .preview : .none))
        .accessibilityIdentifier("table-\(table.id)")
        .help("⌘-click to open in a new tab")
        .contextMenu {
            Section("Table definition") {
                Button("Copy CREATE TABLE SQL") {
                    onCopyCreateTableSQL(table)
                }
                .accessibilityIdentifier("copy-create-table-sql-\(table.id)")
            }
            Divider()
            Section("Saved filters") {
                Button("Open without saved filters") {
                    onOpenWithoutSavedFilters(table)
                }
                .accessibilityIdentifier("open-without-filters-\(table.id)")
                Button("Forget saved filters", role: .destructive) {
                    onForgetSavedFilters(table)
                }
                .accessibilityIdentifier("forget-saved-filters-\(table.id)")
            }
            Divider()
            Section("Full table export") {
                ForEach(CompleteTableExportFormat.allCases) { format in
                    Button("Export \(format.title)…") {
                        onBeginCompleteExport(table, format)
                    }
                }
            }
        }
    }
}
