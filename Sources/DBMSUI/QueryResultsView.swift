import AppKit
import DBMSFFI
import SwiftUI
import UniformTypeIdentifiers

/// Owns every query-results interaction that outlives one body evaluation.
/// `NSMenu` actions and grid callbacks fire after the `View` struct that
/// created them is gone, so mutating `@State` through a captured struct copy
/// would silently no-op: all of it lives on this reference instead. Browse
/// state is never touched — the view model's sort, selection, and row detail
/// follow the loaded browse snapshot, never the synthetic query snapshot.
@MainActor
final class QueryResultsState: ObservableObject {
    @Published var findVisible = false
    @Published var findText = ""
    @Published var findMatches: [GridFindMatch] = []
    @Published var findMatchOffset = 0
    @Published var findScrollGeneration = 0
    @Published var findComputeGeneration = 0
    @Published var findResultLoadedAt: Date?
    @Published var findResultQuery = ""
    @Published var selectedRows = IndexSet()
    @Published var localSortColumn = ""
    @Published var localSortDirection: ExplorerTableSortDirection = .ascending
    @Published var detailRow: Int?
    @Published var inspectorRequest: QueryInspectorRequest?

    func reset() {
        findText = ""
        findMatches = []
        findMatchOffset = 0
        findResultLoadedAt = nil
        findResultQuery = ""
        selectedRows.removeAll()
        localSortColumn = ""
        localSortDirection = .ascending
        detailRow = nil
        inspectorRequest = nil
    }
}

/// The query results grid: the same AppKit table the browse view uses, wired
/// over the executed statement's snapshot instead of a table browse page.
///
/// Parity with browse is deliberate — selection, export (JSON/CSV),
/// double-click inspector (read-only: query rows carry no primary-key
/// identity for full-value reads), row detail panel, find-in-page lens,
/// current-page sort, timestamp display, and scratchpad all behave the same.
/// Browse-only powers stay out on purpose: database sort and the filter bar
/// (the SQL itself owns ordering and filtering), cell editing and row
/// deletes (no PK-targeted writes for arbitrary result sets), INSERT export
/// (there is no target table), and complete-table export (the page is the
/// whole result).
public struct QueryResultsView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    let snapshot: ExplorerTableSnapshot
    @StateObject private var state = QueryResultsState()
    @FocusState private var findFieldFocused: Bool

    public init(viewModel: ExplorerViewModel, snapshot: ExplorerTableSnapshot) {
        self.viewModel = viewModel
        self.snapshot = snapshot
    }

    public var body: some View {
        if snapshot.columns.isEmpty {
            ContentUnavailableView {
                Label("No result columns", systemImage: "exclamationmark.triangle")
            } description: {
                Text("The statement ran but described no columns.")
            }
        } else {
            let plans = TimestampDisplayPlan.prepared(for: snapshot, viewModel: viewModel)
            let plansSignature = TimestampDisplayPlan.signature(of: plans)
            VStack(spacing: 0) {
                toolbar()
                HStack(spacing: 0) {
                    TableGridView(
                        snapshot: gridSnapshot(),
                        sortColumn: state.localSortColumn,
                        sortDirection: state.localSortDirection,
                        sortScope: .currentPage,
                        onHeaderMenu: { makeHeaderMenu(columnName: $0) },
                        onSelectionChange: { select(visible: $0) },
                        onContextMenu: { makeExportContextMenu(selectedRows: $0) },
                        selectedRows: visibleSelection(),
                        onCellDoubleClick: { inspect(visibleRow: $0, column: $1) },
                        onCellContextMenu: { row, column, visibleSelected in
                            makeCellContextMenu(visibleRow: row, column: column)
                        },
                        displayTextOverride: { column, cell in
                            (plans[safe: column] ?? nil)?.render(cell)
                        },
                        displayGeneration: viewModel.timestampDisplayGeneration,
                        findText: findFiltering ? findQuery : "",
                        scrollToRow: findScrollTarget(),
                        scrollGeneration: state.findScrollGeneration
                    )
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .accessibilityIdentifier("query-results-grid")

                    if let detailRow = state.detailRow,
                       let model = RowDetailModel.build(
                           snapshot: snapshot,
                           rowIndex: detailRow,
                           timestampRenderer: timestampRenderer(plans: plans)
                       ) {
                        Divider()
                        QueryRowDetailPanel(
                            model: model,
                            onClose: { state.detailRow = nil },
                            onStep: { stepDetail(by: $0) }
                        )
                        .frame(width: 300)
                        .transition(.move(edge: .trailing).combined(with: .opacity))
                    }
                }
                footer()
            }
            .animation(.easeInOut(duration: 0.15), value: state.detailRow != nil)
            .animation(.easeInOut(duration: 0.15), value: state.findVisible)
            .onChange(of: snapshot) { _, _ in state.reset() }
            .onChange(of: state.findText) { _, _ in relaunchFind(plans: plans) }
            .onChange(of: state.findVisible) { _, visible in
                if visible {
                    findFieldFocused = true
                    relaunchFind(plans: plans)
                }
            }
            .onChange(of: plansSignature) { _, _ in relaunchFind(plans: plans) }
            .onChange(of: viewModel.gridFindRequestGeneration) { _, _ in
                state.findVisible = true
                findFieldFocused = true
            }
            .sheet(item: $state.inspectorRequest) { request in
                CellValueEditorSheet(
                    columnName: request.columnName,
                    value: request.value,
                    readOnly: true,
                    readOnlyMessage: "Query results are read-only.",
                    timestampPreview: request.timestampPreview,
                    onSave: { _, _ in },
                    onCancel: {
                        state.inspectorRequest = nil
                        viewModel.isCellEditorPresentedForAutoRefresh = false
                    }
                )
            }
            .accessibilityIdentifier("query-results")
        }
    }

    // MARK: - Lenses (local sort + find filter)

    /// Source row order: the local sort when armed, else natural server order.
    private var baseOrder: [Int] {
        guard !state.localSortColumn.isEmpty,
              let column = snapshot.columns.firstIndex(where: { $0.name == state.localSortColumn })
        else { return Array(snapshot.cells.indices) }
        return LocalPageSort.sortedRowIndexes(
            cells: snapshot.cells,
            column: column,
            columnType: snapshot.columns[column].type,
            direction: state.localSortDirection
        )
    }

    private var findQuery: String {
        state.findText.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var findFiltering: Bool {
        state.findVisible && !findQuery.isEmpty
    }

    /// Source rows surviving the find lens, in page order.
    private var findSourceIndices: [Int] {
        guard findFiltering,
              state.findResultLoadedAt == snapshot.loadedAt,
              state.findResultQuery == findQuery
        else { return Array(snapshot.cells.indices) }
        return GridFind.visibleSourceIndices(matches: state.findMatches)
    }

    /// Visible row order: the local sort, narrowed by the find lens.
    private func displayedIndices() -> [Int] {
        guard findFiltering else { return baseOrder }
        let surviving = Set(findSourceIndices)
        return baseOrder.filter { surviving.contains($0) }
    }

    private func gridSnapshot() -> TableGridSnapshot {
        let displayed = displayedIndices()
        guard findFiltering else { return TableGridSnapshot(snapshot: snapshot) }
        return TableGridSnapshot(
            columns: snapshot.columns,
            cells: displayed.map { snapshot.cells[$0] },
            sourceTable: snapshot.table,
            loadedAt: snapshot.loadedAt,
            sourceRowIndices: displayed
        )
    }

    private func visibleSelection() -> IndexSet {
        guard findFiltering else { return state.selectedRows }
        return GridFind.visibleSelection(from: state.selectedRows, sourceIndices: displayedIndices())
    }

    private func sourceRow(forVisibleRow visibleRow: Int) -> Int? {
        guard findFiltering else { return visibleRow }
        return displayedIndices()[safe: visibleRow]
    }

    private func findScrollTarget() -> Int? {
        guard findFiltering, !state.findMatches.isEmpty else { return nil }
        let match = state.findMatches[min(state.findMatchOffset, state.findMatches.count - 1)]
        return displayedIndices().firstIndex(of: match.row)
    }

    private func timestampRenderer(plans: [TimestampDisplayPlan?]) -> RowDetailModel.TimestampRenderer {
        { cell, column in
            guard let index = snapshot.columns.firstIndex(of: column),
                  let rendered = (plans[safe: index] ?? nil)?.render(cell)
            else { return nil }
            return RenderedTimestamp(text: rendered)
        }
    }

    // MARK: - Toolbar

    private func toolbar() -> some View {
        HStack(spacing: 8) {
            Text("\(snapshot.cells.count) row\(snapshot.cells.count == 1 ? "" : "s")")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            if snapshot.hasMore {
                Text("(limit reached — raise the limit for more)")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
            if isStatusPage {
                Text("statement status")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
            Spacer()
            if state.findVisible {
                GridFindPill(
                    text: $state.findText,
                    countText: GridFind.countText(
                        current: state.findMatchOffset,
                        total: state.findMatches.count,
                        query: state.findText
                    ),
                    hasMatches: !state.findMatches.isEmpty,
                    onNext: { moveFind(by: 1) },
                    onPrevious: { moveFind(by: -1) },
                    onClear: {
                        state.findText = ""
                        state.findMatchOffset = 0
                    },
                    onClose: { closeFind() },
                    fieldFocused: $findFieldFocused
                )
                .transition(.opacity)
            } else {
                Button {
                    state.findVisible = true
                    findFieldFocused = true
                } label: {
                    Label("Find in page", systemImage: "magnifyingglass")
                }
                .help("Find in page (⌘F)")
                .accessibilityIdentifier("query-toggle-find")
            }
            Button {
                viewModel.toggleScratchpad()
            } label: {
                Label("Scratchpad", systemImage: "clipboard")
            }
            .help("Toggle investigation scratchpad (⇧⌘Y)")
            .accessibilityIdentifier("query-toggle-scratchpad")
            exportMenu()
        }
        .labelStyle(.iconOnly)
        .controlSize(.small)
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
    }

    private var isStatusPage: Bool {
        snapshot.columns.count == 1 && snapshot.columns.first?.name == "result"
    }

    private func exportMenu() -> some View {
        Menu {
            Section("Copy selected rows") {
                Button("Copy as JSON") {
                    performExport(format: .json, saveToFile: false)
                }
                Button("Copy as CSV") {
                    performExport(format: .csv, saveToFile: false)
                }
            }
            .disabled(state.selectedRows.isEmpty)
            Divider()
            Section("Save selected rows") {
                Button("Export JSON…") {
                    performExport(format: .json, saveToFile: true)
                }
                Button("Export CSV…") {
                    performExport(format: .csv, saveToFile: true)
                }
            }
            .disabled(state.selectedRows.isEmpty)
        } label: {
            Label(
                state.selectedRows.isEmpty ? "Export" : "Export (\(state.selectedRows.count))",
                systemImage: "square.and.arrow.up"
            )
        }
        .menuStyle(.borderedButton)
        .accessibilityIdentifier("query-export-menu")
        .help("Export selected rows")
    }

    private func performExport(format: TableExportFormat, saveToFile: Bool) {
        performExport(selectedRows: state.selectedRows, format: format, saveToFile: saveToFile)
    }

    private func performExport(selectedRows: IndexSet, format: TableExportFormat, saveToFile: Bool) {
        do {
            let content = try TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: selectedRows,
                format: format,
                options: TableExportOptions()
            )
            if saveToFile {
                let panel = NSSavePanel()
                panel.title = "Export selected rows"
                let base = snapshot.table.name.isEmpty ? "query" : snapshot.table.name
                panel.nameFieldStringValue = "\(base).\(format.fileExtension)"
                if let type = UTType(filenameExtension: format.fileExtension) {
                    panel.allowedContentTypes = [type]
                }
                guard panel.runModal() == .OK, let url = panel.url else { return }
                try content.write(to: url, atomically: true, encoding: .utf8)
            } else {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(content, forType: .string)
            }
        } catch {
            let alert = NSAlert(error: error)
            alert.alertStyle = .warning
            alert.runModal()
        }
    }

    // MARK: - Selection, find, sort, detail

    private func select(visible: IndexSet) {
        let displayed = displayedIndices()
        let source = findFiltering
            ? GridFind.sourceSelection(from: visible, sourceIndices: displayed)
            : visible
        state.selectedRows = source
        if source.isEmpty {
            state.detailRow = nil
        } else if let detailRow = state.detailRow, source.contains(detailRow) {
            // Keep showing the open row while it stays selected.
        } else if let first = source.sorted().first {
            state.detailRow = first
        }
    }

    private func relaunchFind(plans: [TimestampDisplayPlan?]) {
        state.findComputeGeneration &+= 1
        let generation = state.findComputeGeneration
        let query = findQuery
        guard state.findVisible, !query.isEmpty else {
            state.findMatches = []
            state.findMatchOffset = 0
            return
        }
        let page = snapshot
        Task {
            let texts = page.cells.map { row in
                row.enumerated().map { column, cell in
                    (plans[safe: column] ?? nil)?.render(cell) ?? cell.displayText
                }
            }
            let matches = GridFind.matches(displayTexts: texts, query: query)
            await MainActor.run {
                guard generation == self.state.findComputeGeneration else { return }
                self.state.findMatches = matches
                self.state.findMatchOffset = 0
                self.state.findResultLoadedAt = page.loadedAt
                self.state.findResultQuery = query
            }
        }
    }

    private func moveFind(by delta: Int) {
        guard !state.findMatches.isEmpty else { return }
        state.findMatchOffset = delta > 0
            ? GridFind.nextIndex(after: state.findMatchOffset, count: state.findMatches.count)
            : GridFind.previousIndex(before: state.findMatchOffset, count: state.findMatches.count)
        let match = state.findMatches[min(state.findMatchOffset, state.findMatches.count - 1)]
        state.selectedRows = IndexSet(integer: match.row)
        state.detailRow = match.row
        state.findScrollGeneration &+= 1
    }

    private func closeFind() {
        state.findVisible = false
        state.findText = ""
        state.findMatches = []
        state.findMatchOffset = 0
    }

    private func stepDetail(by delta: Int) {
        guard let detailRow = state.detailRow else { return }
        let displayed = displayedIndices()
        guard let position = displayed.firstIndex(of: detailRow) else {
            state.detailRow = displayed.first
            return
        }
        let next = position + delta
        guard displayed.indices.contains(next) else { return }
        let row = displayed[next]
        state.detailRow = row
        state.selectedRows = IndexSet(integer: row)
    }

    private func footer() -> some View {
        HStack(spacing: 12) {
            if snapshot.cells.isEmpty {
                Text("No matching rows")
            } else {
                Text("Rows 1–\(snapshot.cells.count)")
            }
            if state.selectedRows.count > 1 {
                Text("\(state.selectedRows.count) selected")
            }
            if !state.localSortColumn.isEmpty {
                Text("Sorted by \(state.localSortColumn) (\(state.localSortDirection.rawValue))")
                    .foregroundStyle(.tertiary)
            }
            Spacer()
            Text("Query results are read-only")
                .foregroundStyle(.tertiary)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
    }

    // MARK: - Inspector

    private func inspect(visibleRow: Int, column: Int) {
        guard let row = sourceRow(forVisibleRow: visibleRow),
              snapshot.cells.indices.contains(row),
              snapshot.columns.indices.contains(column)
        else { return }
        let cell = snapshot.cells[row][column]
        let explorerColumn = snapshot.columns[column]
        var timestampPreview: ((String) -> String?)?
        if let kind = TimestampFormatter.kind(ofColumnType: explorerColumn.type), !cell.isNull {
            timestampPreview = { [viewModel] raw in
                TimestampFormatter().render(
                    rawValue: raw,
                    columnKind: kind,
                    interpretation: viewModel.effectiveTimestampInterpretation(
                        forColumn: explorerColumn.name,
                        ofTable: snapshot.table
                    ),
                    mode: .local
                )
            }
        }
        state.inspectorRequest = QueryInspectorRequest(
            row: row,
            column: column,
            columnName: explorerColumn.name,
            value: cell.displayText,
            timestampPreview: timestampPreview
        )
        viewModel.isCellEditorPresentedForAutoRefresh = true
    }

    // MARK: - Menus

    private func makeHeaderMenu(columnName: String) -> NSMenu? {
        guard let columnIndex = snapshot.columns.firstIndex(where: { $0.name == columnName }) else {
            return nil
        }
        let menu = NSMenu(title: columnName)
        menu.autoenablesItems = false
        let isSortedColumn = state.localSortColumn == columnName
        let canSortLocally = LocalPageSort.canSortLocally(cells: snapshot.cells, column: columnIndex)
        addQueryMenuItem(
            to: menu,
            title: "Sort Current Page Ascending",
            state: isSortedColumn && state.localSortDirection == .ascending ? .on : .off,
            enabled: canSortLocally
        ) { [state] in
            state.localSortColumn = columnName
            state.localSortDirection = .ascending
        }
        addQueryMenuItem(
            to: menu,
            title: "Sort Current Page Descending",
            state: isSortedColumn && state.localSortDirection == .descending ? .on : .off,
            enabled: canSortLocally
        ) { [state] in
            state.localSortColumn = columnName
            state.localSortDirection = .descending
        }
        menu.addItem(.separator())
        addQueryMenuItem(to: menu, title: "Clear Sort", enabled: isSortedColumn) { [state] in
            state.localSortColumn = ""
            state.localSortDirection = .ascending
        }
        menu.addItem(.separator())
        addQueryMenuItem(to: menu, title: "Copy Column Name") {
            ColumnHeaderClipboard.copyColumnName(columnName)
        }
        appendTimestampSection(to: menu, columnName: columnName)
        return menu
    }

    private func appendTimestampSection(to menu: NSMenu, columnName: String) {
        guard TimestampFormatter.kind(
            ofColumnType: snapshot.columns.first(where: { $0.name == columnName })?.type ?? ""
        ) != nil else { return }
        menu.addItem(.separator())
        let currentMode = viewModel.effectiveTimestampMode(forColumn: columnName, ofTable: snapshot.table)
        for mode in TimestampDisplayMode.allCases {
            addQueryMenuItem(
                to: menu,
                title: mode.displayName,
                state: currentMode == mode ? .on : .off
            ) { [viewModel] in
                viewModel.setTimestampMode(mode, forColumn: columnName, ofTable: snapshot.table)
                viewModel.bumpTimestampDisplayGeneration()
            }
        }
        menu.addItem(.separator())
        addQueryMenuItem(to: menu, title: "Use global default") { [viewModel] in
            viewModel.setTimestampMode(nil, forColumn: columnName, ofTable: snapshot.table)
            viewModel.bumpTimestampDisplayGeneration()
        }
    }

    private func makeExportContextMenu(selectedRows visibleSelected: IndexSet) -> NSMenu? {
        let displayed = displayedIndices()
        let source = findFiltering
            ? GridFind.sourceSelection(from: visibleSelected, sourceIndices: displayed)
            : visibleSelected
        guard !source.isEmpty else { return nil }
        let menu = NSMenu(title: "Export selected rows")
        menu.autoenablesItems = false
        let heading = NSMenuItem(
            title: "Export \(source.count) selected row\(source.count == 1 ? "" : "s")",
            action: nil,
            keyEquivalent: ""
        )
        heading.isEnabled = false
        menu.addItem(heading)
        menu.addItem(.separator())
        addQueryMenuItem(to: menu, title: "Copy as JSON") {
            self.performExport(selectedRows: source, format: .json, saveToFile: false)
        }
        addQueryMenuItem(to: menu, title: "Copy as CSV") {
            self.performExport(selectedRows: source, format: .csv, saveToFile: false)
        }
        menu.addItem(.separator())
        addQueryMenuItem(to: menu, title: "Export JSON…") {
            self.performExport(selectedRows: source, format: .json, saveToFile: true)
        }
        addQueryMenuItem(to: menu, title: "Export CSV…") {
            self.performExport(selectedRows: source, format: .csv, saveToFile: true)
        }
        return menu
    }

    private func makeCellContextMenu(visibleRow: Int, column: Int) -> NSMenu? {
        guard let row = sourceRow(forVisibleRow: visibleRow),
              snapshot.cells.indices.contains(row),
              snapshot.columns.indices.contains(column)
        else { return nil }
        let explorerColumn = snapshot.columns[column]
        let cell = snapshot.cells[row][column]
        let menu = NSMenu(title: "Cell actions")
        menu.autoenablesItems = false
        addQueryMenuItem(to: menu, title: "Copy value") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(cell.isNull ? "NULL" : cell.displayText, forType: .string)
        }
        addQueryMenuItem(to: menu, title: "Copy as filter clause") {
            let clause = CellFilterActions.sqlClause(
                columnName: explorerColumn.name,
                rawValue: cell.isNull ? nil : cell.displayText
            )
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(clause, forType: .string)
        }
        addQueryMenuItem(to: menu, title: "Add to scratchpad") { [viewModel] in
            viewModel.addToScratchpad(snapshot: snapshot, row: row, column: column)
        }
        if TimestampFormatter.kind(ofColumnType: explorerColumn.type) != nil, !cell.isNull {
            let rawValue = cell.displayText
            let columnName = explorerColumn.name
            addQueryMenuItem(to: menu, title: "Copy as local ISO") { [viewModel] in
                let interpretation = viewModel.effectiveTimestampInterpretation(
                    forColumn: columnName,
                    ofTable: snapshot.table
                )
                let iso = TimestampFormatter().localISORawValue(rawValue, interpretation: interpretation)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(iso ?? rawValue, forType: .string)
            }
        }
        return menu
    }
}

struct QueryInspectorRequest: Identifiable {
    let id = UUID()
    let row: Int
    let column: Int
    let columnName: String
    let value: String
    let timestampPreview: ((String) -> String?)?
}

/// Compact row detail panel for query results. Renders the same pure
/// `RowDetailModel` as the browse panel; unlike browse it owns its selection
/// locally because the view model's row-detail state follows the loaded
/// browse snapshot, never the synthetic query snapshot.
private struct QueryRowDetailPanel: View {
    let model: RowDetailModel
    let onClose: () -> Void
    let onStep: (Int) -> Void
    @State private var columnFilter = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Text("Row \(model.absoluteRowNumber)")
                    .font(.headline)
                Spacer()
                Button {
                    onStep(-1)
                } label: {
                    Image(systemName: "chevron.up")
                }
                .buttonStyle(.plain)
                .help("Previous row")
                .accessibilityIdentifier("query-row-detail-previous")
                Button {
                    onStep(1)
                } label: {
                    Image(systemName: "chevron.down")
                }
                .buttonStyle(.plain)
                .help("Next row")
                .accessibilityIdentifier("query-row-detail-next")
                Button {
                    onClose()
                } label: {
                    Image(systemName: "xmark")
                }
                .buttonStyle(.plain)
                .help("Close row detail")
                .accessibilityIdentifier("query-row-detail-close")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)

            TextField("Filter columns", text: $columnFilter)
                .textFieldStyle(.roundedBorder)
                .font(.callout)
                .padding(.horizontal, 12)
                .padding(.bottom, 6)

            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(RowDetailModel.fields(model.fields, matching: columnFilter)) { field in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text(field.columnName)
                                    .font(.callout.weight(.semibold).monospaced())
                                if field.isPrimaryKey {
                                    Text("PK")
                                        .font(.caption2.weight(.bold))
                                        .foregroundStyle(.orange)
                                }
                                Spacer()
                                Button {
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(field.copyValue, forType: .string)
                                } label: {
                                    Image(systemName: "doc.on.doc")
                                }
                                .buttonStyle(.plain)
                                .foregroundStyle(.secondary)
                                .help("Copy value")
                            }
                            Text(field.columnType)
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                            Text(field.renderedText)
                                .font(.callout.monospaced())
                                .textSelection(.enabled)
                            if let secondary = field.secondaryText {
                                Text(secondary)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                            }
                            if let caption = field.caption {
                                Text(caption)
                                    .font(.caption)
                                    .foregroundStyle(.tertiary)
                            }
                            if field.isTruncatedPreview {
                                Text("Preview only — the full value can't be loaded for query results.")
                                    .font(.caption)
                                    .foregroundStyle(.orange)
                            }
                        }
                        Divider()
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 12)
            }
        }
        .background(.bar)
        .accessibilityIdentifier("query-row-detail")
    }
}

@MainActor
private func addQueryMenuItem(
    to menu: NSMenu,
    title: String,
    state: NSControl.StateValue = .off,
    enabled: Bool = true,
    action: @escaping @MainActor () -> Void
) {
    let target = QueryMenuActionTarget(action: action)
    let item = NSMenuItem(title: title, action: #selector(QueryMenuActionTarget.invoke(_:)), keyEquivalent: "")
    item.target = target
    item.representedObject = target
    item.state = state
    item.isEnabled = enabled
    menu.addItem(item)
}

@MainActor
private final class QueryMenuActionTarget: NSObject {
    private let action: @MainActor () -> Void

    init(action: @escaping @MainActor () -> Void) {
        self.action = action
    }

    @objc func invoke(_ sender: Any?) {
        action()
    }
}
