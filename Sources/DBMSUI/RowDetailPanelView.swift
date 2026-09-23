import AppKit
import DBMSFFI
import SwiftUI

/// Reference-type memo held in @State: mutating it during body evaluation
/// is deliberate and untracked, so repeated body evals while walking or
/// resolving fields reuse the built model instead of re-parsing every JSON
/// field per pass. Any input change rebuilds synchronously.
@MainActor
final class RowDetailModelCache {
    private(set) var buildCount = 0
    private var model: RowDetailModel?
    private var rowIndex: Int?
    private var resolvedValues: [Int: String]?
    private var displayGeneration = 0
    private var loadedAt: Date?

    func model(
        snapshot: ExplorerTableSnapshot,
        rowIndex: Int,
        resolvedValues: [Int: String] = [:],
        displayGeneration: Int = 0,
        timestampRenderer: @escaping RowDetailModel.TimestampRenderer = { _, _ in nil }
    ) -> RowDetailModel? {
        if rowIndex == self.rowIndex,
           resolvedValues == self.resolvedValues,
           displayGeneration == self.displayGeneration,
           loadedAt == snapshot.loadedAt,
           let model {
            return model
        }
        let built = RowDetailModel.build(
            snapshot: snapshot,
            rowIndex: rowIndex,
            resolvedValues: resolvedValues,
            timestampRenderer: timestampRenderer
        )
        buildCount += 1
        self.model = built
        self.rowIndex = rowIndex
        self.resolvedValues = resolvedValues
        self.displayGeneration = displayGeneration
        self.loadedAt = snapshot.loadedAt
        return built
    }
}

/// The row panel and the cell inspector share the window's key-event path.
/// Resolve Escape explicitly so a modal presented above the panel gets the
/// first dismissal, while a later Escape can close the panel itself.
enum RowDetailEscapeTarget: Equatable {
    case cellInspector
    case rowDetail
    case none

    static func resolve(cellInspectorPresented: Bool, rowDetailPresented: Bool) -> Self {
        if cellInspectorPresented { return .cellInspector }
        if rowDetailPresented { return .rowDetail }
        return .none
    }
}

/// What one Escape press does while the row panel is presented. A modal cell
/// sheet always wins; otherwise the first press clears a non-empty column
/// filter (mirroring the sidebar search) and the next closes the panel.
enum RowDetailEscapeAction: Equatable {
    case forwardToSheet
    case clearFilter
    case closePanel
    case none

    static func resolve(
        columnFilter: String,
        cellInspectorPresented: Bool,
        rowDetailPresented: Bool
    ) -> Self {
        switch RowDetailEscapeTarget.resolve(
            cellInspectorPresented: cellInspectorPresented,
            rowDetailPresented: rowDetailPresented
        ) {
        case .cellInspector:
            return .forwardToSheet
        case .none:
            return .none
        case .rowDetail:
            return columnFilter.isEmpty ? .closePanel : .clearFilter
        }
    }
}
/// Right-hand docked inspector for one retained snapshot row. It takes real
/// layout space beside the grid, and once opened it persists for the table
/// view until explicitly closed; row selection only changes its content.
@MainActor
struct RowDetailPanelView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    let snapshot: ExplorerTableSnapshot
    /// Passed from the shell because the cell inspector is a sibling sheet.
    /// Keeping this as a value also lets SwiftUI reinstall the monitor when
    /// the sheet changes presentation state.
    let cellInspectorPresented: Bool

    @State private var keyMonitor: Any?
    @State private var modelCache = RowDetailModelCache()

    var body: some View {
        Group {
            if let rowIndex = viewModel.rowDetailRowIndex {
                panelContent(rowIndex: rowIndex)
            }
        }
    }

    private func panelContent(rowIndex: Int) -> some View {
        Group {
            if let model = modelCache.model(
                snapshot: snapshot,
                rowIndex: rowIndex,
                resolvedValues: viewModel.rowDetailResolvedCellValues,
                displayGeneration: viewModel.timestampDisplayGeneration,
                timestampRenderer: timestampRenderer
            ) {
                let visibleFields = RowDetailModel.fields(model.fields, matching: viewModel.rowDetailColumnFilter)
                VStack(spacing: 0) {
                    header(model: model)
                    Divider()
                    filterField(total: model.fields.count, visibleCount: visibleFields.count)
                    Divider()
                    if visibleFields.isEmpty {
                        emptyFilterResult
                    } else {
                        fieldList(fields: visibleFields)
                    }
                    Divider()
                    footer
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(.bar)
                .accessibilityIdentifier("row-detail-panel")
                .onExitCommand { _ = handleEscape() }
                .onAppear {
                    installKeyMonitor()
                    Task { await viewModel.resolveTruncatedRowDetailFields() }
                }
                .onChange(of: viewModel.rowDetailRowIndex) { _, _ in
                    Task { await viewModel.resolveTruncatedRowDetailFields() }
                }
                .onChange(of: cellInspectorPresented) { _, _ in
                    // The local monitor is installed while the panel is
                    // visible, so refresh its captured presentation state as
                    // the sibling cell sheet opens or dismisses.
                    installKeyMonitor()
                }
                .onDisappear {
                    if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
                    keyMonitor = nil
                }
            }
        }
    }

    private func header(model: RowDetailModel) -> some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 1) {
                Text(model.tableName)
                    .font(.headline)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text("Row \(model.absoluteRowNumber)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            Spacer()
            CopyButton(accessibilityLabel: "Copy row as JSON") {
                copyRowAsJSON(model)
            }
            .accessibilityIdentifier("row-detail-copy-row")
            Button {
                viewModel.closeRowDetail()
            } label: {
                Image(systemName: "xmark.circle.fill")
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            .help("Close row detail")
            .accessibilityIdentifier("row-detail-close")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }

    private func filterField(total: Int, visibleCount: Int) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.caption2)
                .foregroundStyle(.tertiary)
            TextField("Filter columns", text: $viewModel.rowDetailColumnFilter)
                .textFieldStyle(.plain)
                .font(.caption)
                .accessibilityIdentifier("row-detail-filter")
            if !viewModel.rowDetailColumnFilter.isEmpty {
                Text("\(visibleCount) of \(total)")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                Button {
                    viewModel.rowDetailColumnFilter = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .help("Clear column filter")
                .accessibilityIdentifier("row-detail-filter-clear")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
    }

    private var emptyFilterResult: some View {
        Text("No columns match")
            .font(.caption)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func fieldList(fields: [RowDetailField]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 8) {
                ForEach(fields) { field in
                    RowDetailFieldView(field: field)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 10)
        }
        // Per-row UI state (tree toggles, disclosure state, scroll position)
        // resets with the row so a walk always lands on a clean view. The
        // filter field above deliberately sits outside this identity so the
        // query and its focus survive row walks.
        .id(viewModel.rowDetailRowIndex)
    }

    private var footer: some View {
        HStack(spacing: 14) {
            keyHint("↑↓", "Walk rows")
            keyHint("esc", "Close")
            Spacer()
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    private func keyHint(_ key: String, _ meaning: String) -> some View {
        HStack(spacing: 3) {
            Text(key)
                .padding(.horizontal, 4)
                .background(Theme.neutralWash, in: RoundedRectangle(cornerRadius: Theme.Radius.chip, style: .continuous))
            Text(meaning)
        }
    }

    /// Arrows and Escape must win over the scroll view's default handling, so
    /// they run through a local event monitor while the panel is presented.
    /// A sibling sheet does not remove this monitor from the window's event
    /// path, therefore Escape is explicitly forwarded while the cell
    /// inspector is presented. The sheet then dismisses itself, and a later
    /// Escape reaches the panel.
    private func installKeyMonitor() {
        // onAppear can run again for the same identity (for example after a
        // parent re-layout). Removing any previous monitor first keeps a
        // single active installation so arrow keys never walk two rows.
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard !viewModel.isCommandPalettePresented, !viewModel.isProfileEditorPresented else {
                return event
            }
            switch event.keyCode {
            case 125: // down arrow
                viewModel.walkRowDetail(by: 1)
                return nil
            case 126: // up arrow
                viewModel.walkRowDetail(by: -1)
                return nil
            case 53: // escape
                // Returning the event is important while the sheet is up:
                // swallowing it here would leave the modal open while the
                // panel closes underneath it.
                return handleEscape() ? nil : event
            default:
                return event
            }
        }
    }

    /// One Escape press. Returns true when consumed. Shared by the local key
    /// monitor and the `.onExitCommand` backup so Esc closes the panel even
    /// when a focused field eats the key event before the monitor runs.
    private func handleEscape() -> Bool {
        switch RowDetailEscapeAction.resolve(
            columnFilter: viewModel.rowDetailColumnFilter,
            cellInspectorPresented: cellInspectorPresented,
            rowDetailPresented: viewModel.rowDetailRowIndex != nil
        ) {
        case .forwardToSheet, .none:
            return false
        case .clearFilter:
            viewModel.rowDetailColumnFilter = ""
            return true
        case .closePanel:
            viewModel.closeRowDetail()
            return true
        }
    }

    private func timestampRenderer(_ cell: ExplorerTableCell, _ column: ExplorerColumn) -> RenderedTimestamp? {
        guard
            let table = viewModel.loadedSnapshot?.table,
            let kind = TimestampFormatter.kind(ofColumnType: column.type),
            !cell.isNull,
            let mode = viewModel.effectiveTimestampMode(forColumn: column.name, ofTable: table)
        else { return nil }
        let interpretation = viewModel.effectiveTimestampInterpretation(
            forColumn: column.name,
            ofTable: table
        )
        let text = TimestampFormatter().render(
            cell: cell,
            columnKind: kind,
            interpretation: interpretation,
            mode: mode
        )
        return .init(text: text, modeLabel: mode.displayName)
    }

    private func copyRowAsJSON(_ model: RowDetailModel) {
        guard
            let payload = try? TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: IndexSet([model.rowIndex]),
                format: .json,
                options: TableExportOptions(includeAutoIncrementPrimaryKey: true)
            )
        else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(RowDetailModel.unwrappingSingleRowJSON(payload), forType: .string)
    }
}

@MainActor
private struct RowDetailFieldView: View {
    let field: RowDetailField

    @State private var showsTree = true
    @State private var collapsedPaths: Set<String> = []

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            headerRow
            valueArea
            captionArea
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.raisedBackground, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Theme.cardStroke)
        }
        .accessibilityIdentifier("row-detail-field-\(field.id)")
    }

    private var headerRow: some View {
        HStack(spacing: 6) {
            Text(field.columnName)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            if field.isPrimaryKey {
                Text("PK")
                    .font(.caption2.weight(.semibold))
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Theme.accentWash, in: Capsule())
                    .foregroundStyle(Theme.accent)
            }
            Text(field.columnType)
                .font(.caption2)
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .truncationMode(.tail)
            Spacer(minLength: 4)
            if field.isJSONTreeEligible {
                Picker("Rendering", selection: $showsTree) {
                    Text("Tree").tag(true)
                    Text("Raw").tag(false)
                }
                .pickerStyle(.segmented)
                .controlSize(.mini)
                .labelsHidden()
                .fixedSize()
                .help("Toggle tree rendering")
            }
            CopyButton(accessibilityLabel: "Copy raw database value") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(field.copyValue, forType: .string)
            }
            .help("Copies the raw database value")
        }
    }

    @ViewBuilder
    private var valueArea: some View {
        if field.isJSONTreeEligible, showsTree, let root = field.jsonTreeRoot {
            RowDetailJSONNodeView(key: nil, value: root, path: "$", collapsedPaths: $collapsedPaths)
        } else if let tint = field.tint {
            HStack(spacing: 5) {
                Circle()
                    .fill(tint == .positive ? Theme.Status.positive : Theme.Status.danger)
                    .frame(width: 7, height: 7)
                Text(field.renderedText)
                    .font(.callout.weight(.medium).monospaced())
            }
        } else {
            HStack(spacing: 6) {
                if let modeLabel = field.timestampModeLabel {
                    Text(modeLabel.uppercased())
                        .font(.caption2.weight(.semibold).monospaced())
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 4)
                        .padding(.vertical, 1)
                        .background(Theme.neutralWash, in: RoundedRectangle(cornerRadius: Theme.Radius.chip, style: .continuous))
                }
                Text(field.renderedText)
                    .font(.callout.monospaced())
                    .foregroundStyle(field.isNull ? Color.secondary : Color.primary)
                    .textSelection(.enabled)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder
    private var captionArea: some View {
        if field.secondaryText != nil || field.caption != nil || field.isTruncatedPreview {
            VStack(alignment: .leading, spacing: 2) {
                if let secondary = field.secondaryText {
                    HStack(spacing: 6) {
                        Text("DB")
                            .font(.caption2.weight(.semibold).monospaced())
                            .foregroundStyle(.tertiary)
                            .padding(.horizontal, 4)
                            .padding(.vertical, 1)
                            .background(Theme.neutralWash, in: RoundedRectangle(cornerRadius: Theme.Radius.chip, style: .continuous))
                        Text(secondary)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
                if let caption = field.caption {
                    Text(caption)
                        .font(.caption2.monospacedDigit())
                        .foregroundStyle(.tertiary)
                }
                if field.isTruncatedPreview {
                    Text("Showing bounded preview")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                }
            }
        }
    }
}

/// Draggable boundary between the grid and the docked row detail panel.
/// Nothing re-renders while dragging: the new width is computed once from
/// the total translation and applied on release.
@MainActor
struct RowDetailPanelDivider: View {
    /// Signed width delta on release: positive means the user dragged left
    /// and the panel should get wider.
    let onDragCompleted: (CGFloat) -> Void

    @GestureState private var isDragging = false
    @State private var isHovering = false

    var body: some View {
        Rectangle()
            .fill(.clear)
            .frame(width: 7)
            .contentShape(Rectangle())
            .overlay(alignment: .leading) {
                Rectangle()
                    .fill(isDragging || isHovering ? Theme.accent : Theme.hairline)
                    .frame(width: 1)
            }
            .onHover { hovering in
                isHovering = hovering
                (hovering ? NSCursor.resizeLeftRight : NSCursor.arrow).set()
            }
            .gesture(
                DragGesture(minimumDistance: 0)
                    .updating($isDragging) { _, state, _ in state = true }
                    .onEnded { value in
                        onDragCompleted(-value.translation.width)
                    }
            )
            .accessibilityIdentifier("row-detail-divider")
    }
}

/// One recursive node of the rendered JSON tree. A concrete struct keeps the
/// recursive type explicit; DisclosureGroups collapse per path.
@MainActor
private struct RowDetailJSONNodeView: View {
    let key: String?
    let value: RowDetailJSONValue
    let path: String
    @Binding var collapsedPaths: Set<String>

    var body: some View {
        switch value {
        case let .array(items):
            container(summary: "[\(items.count)]") {
                ForEach(items.indices, id: \.self) { index in
                    RowDetailJSONNodeView(
                        key: "[\(index)]",
                        value: items[index],
                        path: "\(path)[\(index)]",
                        collapsedPaths: $collapsedPaths
                    )
                }
            }
        case let .object(members):
            container(summary: "{\(members.count)}") {
                ForEach(members) { member in
                    RowDetailJSONNodeView(
                        key: member.key,
                        value: member.value,
                        path: "\(path).\(member.key)",
                        collapsedPaths: $collapsedPaths
                    )
                }
            }
        default:
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if let key {
                    Text(key)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                leafValue
                    .font(.caption2.monospaced())
                Spacer(minLength: 0)
            }
            .padding(.leading, key == nil ? 0 : 14)
        }
    }

    private func container(
        summary: String,
        @ViewBuilder children: @escaping () -> some View
    ) -> some View {
        DisclosureGroup(isExpanded: expandedBinding) {
            children()
                .padding(.leading, 10)
        } label: {
            HStack(spacing: 6) {
                if let key {
                    Text(key)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Text(summary)
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                Spacer(minLength: 0)
            }
        }
    }

    private var expandedBinding: Binding<Bool> {
        Binding(
            get: { !collapsedPaths.contains(path) },
            set: { isExpanded in
                if isExpanded {
                    collapsedPaths.remove(path)
                } else {
                    collapsedPaths.insert(path)
                }
            }
        )
    }

    @ViewBuilder
    private var leafValue: some View {
        switch value {
        case .null:
            Text("null").foregroundStyle(.tertiary)
        case let .boolean(isPositive):
            HStack(spacing: 4) {
                Circle()
                    .fill(isPositive ? Theme.Status.positive : Theme.Status.danger)
                    .frame(width: 6, height: 6)
                Text(isPositive ? "true" : "false")
            }
        case let .number(text):
            Text(text)
        case let .string(text):
            Text("\"\(text)\"")
                .foregroundStyle(Color.secondary)
                .multilineTextAlignment(.leading)
        case .array, .object:
            EmptyView()
        }
    }
}
