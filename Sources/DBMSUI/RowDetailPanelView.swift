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

/// Right-hand slide-in inspector for one retained snapshot row. Purely an
/// overlay on the browse branch: presenting, walking, or closing never
/// disturbs filters, sort, pagination, or the retained page.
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
                content(rowIndex: rowIndex)
            }
        }
    }

    private func content(rowIndex: Int) -> some View {
        Group {
            if let model = modelCache.model(
                snapshot: snapshot,
                rowIndex: rowIndex,
                resolvedValues: viewModel.rowDetailResolvedCellValues,
                displayGeneration: viewModel.timestampDisplayGeneration,
                timestampRenderer: timestampRenderer
            ) {
                VStack(spacing: 0) {
                    header(model: model)
                    Divider()
                    fieldList(model: model)
                    Divider()
                    footer
                }
                .frame(width: 360)
                .frame(maxHeight: .infinity)
                .background(.bar)
                .clipShape(RoundedRectangle(cornerRadius: 12))
                .overlay {
                    RoundedRectangle(cornerRadius: 12)
                        .strokeBorder(Color.secondary.opacity(0.35))
                }
                .shadow(color: .black.opacity(0.18), radius: 14, y: 4)
                .accessibilityIdentifier("row-detail-panel")
            }
        }
        // Per-row UI state (tree toggles, disclosure state, scroll position)
        // resets with the row so a walk always lands on a clean view.
        .id(rowIndex)
        .onAppear {
            installKeyMonitor()
            Task { await viewModel.resolveTruncatedRowDetailFields() }
        }
        .onChange(of: cellInspectorPresented) { _, _ in
            installKeyMonitor()
        }
        .onDisappear {
            if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
            keyMonitor = nil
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

    private func fieldList(model: RowDetailModel) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 6) {
                ForEach(model.fields) { field in
                    RowDetailFieldView(field: field)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
        }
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
                .background(Color.primary.opacity(0.08), in: RoundedRectangle(cornerRadius: 3))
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
                switch RowDetailEscapeTarget.resolve(
                    cellInspectorPresented: cellInspectorPresented,
                    rowDetailPresented: viewModel.rowDetailRowIndex != nil
                ) {
                case .cellInspector:
                    // Let the presented sheet's cancel action consume this
                    // event. Returning it is important: swallowing it here
                    // would leave the modal open while the panel closes.
                    return event
                case .rowDetail:
                    viewModel.closeRowDetail()
                    return nil
                case .none:
                    return event
                }
            default:
                return event
            }
        }
    }

    private func timestampRenderer(_ cell: ExplorerTableCell, _ column: ExplorerColumn) -> String? {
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
        return TimestampFormatter().render(
            cell: cell,
            columnKind: kind,
            interpretation: interpretation,
            mode: mode
        )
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
        VStack(alignment: .leading, spacing: 4) {
            headerRow
            valueArea
            captionArea
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 8))
        .accessibilityIdentifier("row-detail-field-\(field.id)")
    }

    private var headerRow: some View {
        HStack(spacing: 6) {
            Text(field.columnName)
                .font(.caption.weight(.semibold))
                .lineLimit(1)
                .truncationMode(.middle)
            if field.isPrimaryKey {
                Text("PK")
                    .font(.caption2.weight(.semibold))
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Color.accentColor.opacity(0.14), in: Capsule())
                    .foregroundStyle(Color.accentColor)
            }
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
            CopyButton(accessibilityLabel: "Copy raw canonical value") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(field.copyValue, forType: .string)
            }
        }
    }

    @ViewBuilder
    private var valueArea: some View {
        if field.isJSONTreeEligible, showsTree, let root = field.jsonTreeRoot {
            RowDetailJSONNodeView(key: nil, value: root, path: "$", collapsedPaths: $collapsedPaths)
        } else if let tint = field.tint {
            HStack(spacing: 5) {
                Circle()
                    .fill(tint == .positive ? Color.green : Color.red)
                    .frame(width: 7, height: 7)
                Text(field.renderedText)
                    .font(.caption.weight(.medium).monospaced())
            }
        } else {
            Text(field.renderedText)
                .font(field.usesMonospacedDigits ? .caption.monospaced() : .caption)
                .foregroundStyle(field.isNull ? Color.secondary : Color.primary)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder
    private var captionArea: some View {
        if field.secondaryText != nil || field.caption != nil || field.isTruncatedPreview {
            VStack(alignment: .leading, spacing: 2) {
                if let secondary = field.secondaryText {
                    Text(secondary)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .lineLimit(1)
                        .truncationMode(.middle)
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
                    .fill(isPositive ? Color.green : Color.red)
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
