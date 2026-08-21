import AppKit
import DBMSFFI
import SwiftUI

@MainActor
public struct TableGridView: NSViewRepresentable {
    public let snapshot: TableGridSnapshot
    public let sortColumn: String
    public let sortDirection: ExplorerTableSortDirection
    public let onHeaderClick: @MainActor (String) -> Void
    public let onSelectionChange: @MainActor (IndexSet) -> Void
    public let onContextMenu: @MainActor (IndexSet) -> NSMenu?
    /// Opens the full-value inspector for values that are too large or
    /// structured for a one-line editor (and for read-only connections).
    public let onCellDoubleClick: @MainActor (Int, Int) -> Void
    /// Commits a short value edited directly in the grid.
    public let onCellCommit: @MainActor (Int, Int, String) -> Void
    public let allowsCellEditing: Bool
    /// SwiftUI-owned selection state is fed back into the AppKit view. This
    /// prevents an update caused by the selection callback itself from
    /// dropping the highlight when the mouse button is released.
    public let selectedRows: IndexSet

    public init(
        snapshot: TableGridSnapshot,
        sortColumn: String = "",
        sortDirection: ExplorerTableSortDirection = .ascending,
        onHeaderClick: @escaping @MainActor (String) -> Void = { _ in },
        onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
        onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
        selectedRows: IndexSet = [],
        allowsCellEditing: Bool = false,
        onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
        onCellCommit: @escaping @MainActor (Int, Int, String) -> Void = { _, _, _ in }
    ) {
        self.snapshot = snapshot
        self.sortColumn = sortColumn
        self.sortDirection = sortDirection
        self.onHeaderClick = onHeaderClick
        self.onSelectionChange = onSelectionChange
        self.onContextMenu = onContextMenu
        self.selectedRows = selectedRows
        self.allowsCellEditing = allowsCellEditing
        self.onCellDoubleClick = onCellDoubleClick
        self.onCellCommit = onCellCommit
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(
            snapshot: snapshot,
            sortColumn: sortColumn,
            sortDirection: sortDirection,
            onHeaderClick: onHeaderClick,
            onSelectionChange: onSelectionChange,
            onContextMenu: onContextMenu,
            selectedRows: selectedRows,
            allowsCellEditing: allowsCellEditing,
            onCellDoubleClick: onCellDoubleClick,
            onCellCommit: onCellCommit
        )
    }

    public func makeNSView(context: Context) -> NSScrollView {
        let tableView = CopyingTableView()
        tableView.copyHandler = { [weak coordinator = context.coordinator] selectedRows in
            coordinator?.copySelectedRows(selectedRows)
        }
        tableView.setAccessibilityIdentifier("fixture-table")
        tableView.usesAlternatingRowBackgroundColors = true
        tableView.allowsColumnReordering = false
        tableView.allowsMultipleSelection = true
        // A normal click must never turn a valid row selection into an empty
        // selection on mouse-up. Page/table changes still clear selection
        // explicitly in Coordinator.update.
        tableView.allowsEmptySelection = false
        tableView.dataSource = context.coordinator
        tableView.delegate = context.coordinator
        tableView.target = context.coordinator
        tableView.doubleAction = #selector(Coordinator.handleDoubleClick(_:))

        context.coordinator.installColumns(on: tableView)
        context.coordinator.updateSortIndicator(on: tableView)

        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.documentView = tableView
        return scrollView
    }

    public func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let tableView = scrollView.documentView as? NSTableView else { return }
        context.coordinator.update(
            snapshot: snapshot,
            sortColumn: sortColumn,
            sortDirection: sortDirection,
            onHeaderClick: onHeaderClick,
            onSelectionChange: onSelectionChange,
            onContextMenu: onContextMenu,
            selectedRows: selectedRows,
            allowsCellEditing: allowsCellEditing,
            onCellDoubleClick: onCellDoubleClick,
            onCellCommit: onCellCommit,
            tableView: tableView
        )
    }

    @MainActor
    public final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate {
        static let defaultColumnWidth: CGFloat = 140
        static let minimumColumnWidth: CGFloat = 80

        private var snapshot: TableGridSnapshot
        private var sortColumn: String
        private var sortDirection: ExplorerTableSortDirection
        private var onHeaderClick: @MainActor (String) -> Void
        private var onSelectionChange: @MainActor (IndexSet) -> Void
        private var onContextMenu: @MainActor (IndexSet) -> NSMenu?
        private var onCellDoubleClick: @MainActor (Int, Int) -> Void
        private var onCellCommit: @MainActor (Int, Int, String) -> Void
        private var allowsCellEditing: Bool
        private var selectionCallbackGeneration = 0
        private var selectionCallbackTask: Task<Void, Never>?
        private var selectedRows: IndexSet
        private var inlineEditingCell: GridCellTextField?

        init(
            snapshot: TableGridSnapshot,
            sortColumn: String = "",
            sortDirection: ExplorerTableSortDirection = .ascending,
            onHeaderClick: @escaping @MainActor (String) -> Void = { _ in },
            onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
            onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
            selectedRows: IndexSet = [],
            allowsCellEditing: Bool = false,
            onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
            onCellCommit: @escaping @MainActor (Int, Int, String) -> Void = { _, _, _ in }
        ) {
            self.snapshot = snapshot
            self.sortColumn = sortColumn
            self.sortDirection = sortDirection
            self.onHeaderClick = onHeaderClick
            self.onSelectionChange = onSelectionChange
            self.onContextMenu = onContextMenu
            self.selectedRows = selectedRows
            self.allowsCellEditing = allowsCellEditing
            self.onCellDoubleClick = onCellDoubleClick
            self.onCellCommit = onCellCommit
        }

        public func numberOfRows(in tableView: NSTableView) -> Int {
            snapshot.cells.count
        }

        public func tableView(
            _ tableView: NSTableView,
            viewFor tableColumn: NSTableColumn?,
            row: Int
        ) -> NSView? {
            guard
                let tableColumn,
                let columnIndex = Int(tableColumn.identifier.rawValue),
                snapshot.cells.indices.contains(row),
                snapshot.cells[row].indices.contains(columnIndex)
            else { return nil }

            let identifier = NSUserInterfaceItemIdentifier("table-grid-text-cell")
            let cell: NSTableCellView
            if let reusable = tableView.makeView(withIdentifier: identifier, owner: nil) as? NSTableCellView {
                cell = reusable
            } else {
                cell = makeCell(identifier: identifier)
            }
            let displayText = snapshot.cells[row][columnIndex].displayText
            if let textField = cell.textField as? GridCellTextField {
                textField.gridRow = row
                textField.gridColumn = columnIndex
                textField.originalValue = displayText
                textField.isEditable = false
                textField.isSelectable = true
                textField.delegate = self
            }
            cell.textField?.stringValue = displayText
            return cell
        }

        func installColumns(on tableView: NSTableView) {
            // Keep the wider default readable instead of letting AppKit
            // redistribute it unpredictably. The enclosing scroll view owns
            // overflow, so wide tables scroll horizontally rather than
            // forcing the window/document view to grow beyond the viewport.
            tableView.columnAutoresizingStyle = .noColumnAutoresizing
            for (index, columnSnapshot) in snapshot.columns.enumerated() {
                let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(index)))
                column.title = columnSnapshot.name
                column.width = Self.defaultColumnWidth
                column.minWidth = Self.minimumColumnWidth
                tableView.addTableColumn(column)
            }
        }

        public func tableView(_ tableView: NSTableView, didClick tableColumn: NSTableColumn) {
            guard
                let index = tableView.tableColumns.firstIndex(of: tableColumn),
                snapshot.columns.indices.contains(index)
            else { return }
            onHeaderClick(snapshot.columns[index].name)
        }

        @objc func handleDoubleClick(_ sender: Any?) {
            guard let tableView = sender as? NSTableView else { return }
            let row = tableView.clickedRow
            let column = tableView.clickedColumn
            guard snapshot.cells.indices.contains(row), snapshot.columns.indices.contains(column) else { return }

            let value = snapshot.cells[row][column].displayText
            guard allowsCellEditing,
                  CellEditorSupport.presentation(
                      for: value,
                      columnType: snapshot.columns[column].type
                  ) == .inline
            else {
                onCellDoubleClick(row, column)
                return
            }
            beginInlineEditing(on: tableView, row: row, column: column)
        }

        private func beginInlineEditing(on tableView: NSTableView, row: Int, column: Int) {
            guard let cell = tableView.view(atColumn: column, row: row, makeIfNecessary: true) as? NSTableCellView,
                  let textField = cell.textField as? GridCellTextField
            else {
                onCellDoubleClick(row, column)
                return
            }
            inlineEditingCell = textField
            textField.isEditable = true
            textField.originalValue = textField.stringValue
            tableView.editColumn(column, row: row, with: nil, select: true)
            DispatchQueue.main.async {
                textField.selectText(nil)
            }
        }

        public func controlTextDidEndEditing(_ notification: Notification) {
            guard let textField = notification.object as? GridCellTextField,
                  textField === inlineEditingCell
            else { return }
            inlineEditingCell = nil
            textField.isEditable = false
            let value = textField.stringValue
            guard value != textField.originalValue else { return }
            onCellCommit(textField.gridRow, textField.gridColumn, value)
        }

        public func control(
            _ control: NSControl,
            textView: NSTextView,
            doCommandBy commandSelector: Selector
        ) -> Bool {
            guard let textField = control as? GridCellTextField, textField === inlineEditingCell else { return false }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                textField.stringValue = textField.originalValue
                textField.abortEditing()
                inlineEditingCell = nil
                textField.isEditable = false
                return true
            }
            return false
        }

        public func tableViewSelectionDidChange(_ notification: Notification) {
            guard let tableView = notification.object as? NSTableView else { return }

            // Do not mutate SwiftUI state synchronously while AppKit is still
            // processing mouseDown/mouseUp. That re-entrant update can cause
            // SwiftUI to update the representable while NSTableView is
            // committing its selection, making the selection disappear on
            // mouse-up. Coalesce notifications and read the final selection
            // on the next main-actor turn instead.
            let selection = tableView.selectedRowIndexes
            selectionCallbackGeneration &+= 1
            let generation = selectionCallbackGeneration
            selectionCallbackTask?.cancel()
            selectionCallbackTask = Task { @MainActor [weak self] in
                await Task.yield()
                guard
                    !Task.isCancelled,
                    let self,
                    self.selectionCallbackGeneration == generation
                else { return }
                // The captured value belongs to this AppKit notification. It
                // is important not to reread the table after SwiftUI/AppKit
                // has had a chance to reconcile the view hierarchy.
                self.onSelectionChange(selection)
            }
        }

        public func tableView(
            _ tableView: NSTableView,
            menuForRows rowIndexes: IndexSet,
            withColumns columnIndexes: IndexSet
        ) -> NSMenu? {
            guard !rowIndexes.isEmpty else { return nil }

            // A right-click on an unselected row should act like database
            // clients users already know: make that row the selection before
            // presenting actions. Right-clicking an already selected row keeps
            // the complete multi-row selection intact.
            if rowIndexes.contains(where: { !tableView.selectedRowIndexes.contains($0) }) {
                tableView.selectRowIndexes(rowIndexes, byExtendingSelection: false)
            }
            return onContextMenu(tableView.selectedRowIndexes)
        }

        func update(
            snapshot: TableGridSnapshot,
            sortColumn: String = "",
            sortDirection: ExplorerTableSortDirection = .ascending,
            onHeaderClick: @escaping @MainActor (String) -> Void = { _ in },
            onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
            onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
            selectedRows: IndexSet = [],
            allowsCellEditing: Bool = false,
            onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
            onCellCommit: @escaping @MainActor (Int, Int, String) -> Void = { _, _, _ in },
            tableView: NSTableView
        ) {
            let snapshotChanged = self.snapshot != snapshot
            if self.snapshot.columns != snapshot.columns {
                for column in tableView.tableColumns {
                    tableView.removeTableColumn(column)
                }
                self.snapshot = snapshot
                installColumns(on: tableView)
            } else {
                self.snapshot = snapshot
            }
            self.sortColumn = sortColumn
            self.sortDirection = sortDirection
            self.onHeaderClick = onHeaderClick
            self.onSelectionChange = onSelectionChange
            self.onContextMenu = onContextMenu
            self.selectedRows = selectedRows
            self.allowsCellEditing = allowsCellEditing
            self.onCellDoubleClick = onCellDoubleClick
            self.onCellCommit = onCellCommit
            updateSortIndicator(on: tableView)
            if snapshotChanged {
                selectionCallbackGeneration &+= 1
                selectionCallbackTask?.cancel()
                // Row indexes are page-local. Never carry a selection from a
                // previous page/table into export actions for the new page.
                tableView.deselectAll(nil)
                onSelectionChange(IndexSet())
                tableView.reloadData()
            } else if tableView.selectedRowIndexes != selectedRows {
                // A SwiftUI state update can recreate or refresh the
                // representable during the same mouse gesture. Restore the
                // authoritative selection after that update so mouse-up does
                // not visually clear a valid single/range/multi selection.
                let validRows = IndexSet(selectedRows.filter { $0 < snapshot.cells.count })
                tableView.selectRowIndexes(validRows, byExtendingSelection: false)
            }
        }

        /// Implements the native Command-C path using the same bounded
        /// snapshot that powers the grid. This avoids reading virtualized
        /// cell views and guarantees that the CSV always starts with the
        /// column-header row.
        func copySelectedRows(_ selectedRows: IndexSet) {
            guard !selectedRows.isEmpty else {
                NSSound.beep()
                return
            }
            let csv = TableGridClipboard.csv(snapshot: snapshot, selectedRows: selectedRows)
            guard !csv.isEmpty else {
                NSSound.beep()
                return
            }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(csv, forType: .string)
        }

        func updateSortIndicator(on tableView: NSTableView) {
            for (index, column) in tableView.tableColumns.enumerated() {
                let isSorted = snapshot.columns.indices.contains(index) && snapshot.columns[index].name == sortColumn
                let symbol = sortDirection == .ascending ? "chevron.up" : "chevron.down"
                let image = isSorted ? NSImage(systemSymbolName: symbol, accessibilityDescription: nil) : nil
                tableView.setIndicatorImage(image, in: column)
            }
        }

        private func makeCell(identifier: NSUserInterfaceItemIdentifier) -> NSTableCellView {
            let cell = NSTableCellView()
            cell.identifier = identifier

            let label = GridCellTextField(labelWithString: "")
            label.lineBreakMode = .byTruncatingTail
            label.isEditable = false
            label.isSelectable = true
            label.translatesAutoresizingMaskIntoConstraints = false
            cell.textField = label
            cell.addSubview(label)
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 6),
                label.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -6),
                label.centerYAnchor.constraint(equalTo: cell.centerYAnchor)
            ])
            return cell
        }

    }
}

@MainActor
private final class GridCellTextField: NSTextField {
    var gridRow = -1
    var gridColumn = -1
    var originalValue = ""
}

/// NSTableView's responder-chain copy behavior differs between AppKit versions.
/// Keep the database-client default explicit: selecting one or more rows and
/// pressing Command-C copies CSV with a header row.
@MainActor
private final class CopyingTableView: NSTableView {
    var copyHandler: (@MainActor (IndexSet) -> Void)?

    @objc func copy(_ sender: Any?) {
        copyHandler?(selectedRowIndexes)
    }
}

/// Pure, bounded formatting for the grid's native Command-C path.
///
/// The grid receives an immutable page, so copying never performs another
/// database request and never depends on which cell views AppKit virtualized.
enum TableGridClipboard {
    static func csv(snapshot: TableGridSnapshot, selectedRows: IndexSet) -> String {
        let validRows = selectedRows.compactMap { index -> [ExplorerTableCell]? in
            guard snapshot.cells.indices.contains(index) else { return nil }
            return snapshot.cells[index]
        }
        guard !validRows.isEmpty, !snapshot.columns.isEmpty else { return "" }

        var lines = [snapshot.columns.map { csvField($0.name) }.joined(separator: ",")]
        lines.append(contentsOf: validRows.map { row in
            snapshot.columns.indices.map { index in
                csvField(cell: row[index])
            }
            .joined(separator: ",")
        })
        return lines.joined(separator: "\r\n") + "\r\n"
    }

    private static func csvField(cell: ExplorerTableCell) -> String {
        guard !cell.isNull else { return "" }
        return csvField(cell.displayText)
    }

    private static func csvField(_ value: String) -> String {
        let escaped = value.replacingOccurrences(of: "\"", with: "\"\"")
        guard value.contains(where: { $0 == "," || $0 == "\"" || $0 == "\n" || $0 == "\r" }) else {
            return value
        }
        return "\"\(escaped)\""
    }
}

/// Compatibility alias retained for callers while the fixture is replaced.
public typealias FixtureTableView = TableGridView
