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

    public init(
        snapshot: TableGridSnapshot,
        sortColumn: String = "",
        sortDirection: ExplorerTableSortDirection = .ascending,
        onHeaderClick: @escaping @MainActor (String) -> Void = { _ in },
        onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
        onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil }
    ) {
        self.snapshot = snapshot
        self.sortColumn = sortColumn
        self.sortDirection = sortDirection
        self.onHeaderClick = onHeaderClick
        self.onSelectionChange = onSelectionChange
        self.onContextMenu = onContextMenu
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(
            snapshot: snapshot,
            sortColumn: sortColumn,
            sortDirection: sortDirection,
            onHeaderClick: onHeaderClick,
            onSelectionChange: onSelectionChange,
            onContextMenu: onContextMenu
        )
    }

    public func makeNSView(context: Context) -> NSScrollView {
        let tableView = CopyingTableView()
        tableView.setAccessibilityIdentifier("fixture-table")
        tableView.usesAlternatingRowBackgroundColors = true
        tableView.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        tableView.allowsColumnReordering = false
        tableView.allowsMultipleSelection = true
        tableView.allowsEmptySelection = true
        tableView.dataSource = context.coordinator
        tableView.delegate = context.coordinator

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
            tableView: tableView
        )
    }

    @MainActor
    public final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        private var snapshot: TableGridSnapshot
        private var sortColumn: String
        private var sortDirection: ExplorerTableSortDirection
        private var onHeaderClick: @MainActor (String) -> Void
        private var onSelectionChange: @MainActor (IndexSet) -> Void
        private var onContextMenu: @MainActor (IndexSet) -> NSMenu?

        init(
            snapshot: TableGridSnapshot,
            sortColumn: String = "",
            sortDirection: ExplorerTableSortDirection = .ascending,
            onHeaderClick: @escaping @MainActor (String) -> Void = { _ in },
            onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
            onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil }
        ) {
            self.snapshot = snapshot
            self.sortColumn = sortColumn
            self.sortDirection = sortDirection
            self.onHeaderClick = onHeaderClick
            self.onSelectionChange = onSelectionChange
            self.onContextMenu = onContextMenu
        }

        public func numberOfRows(in tableView: NSTableView) -> Int {
            snapshot.rows.count
        }

        public func tableView(
            _ tableView: NSTableView,
            viewFor tableColumn: NSTableColumn?,
            row: Int
        ) -> NSView? {
            guard
                let tableColumn,
                let columnIndex = Int(tableColumn.identifier.rawValue),
                snapshot.rows.indices.contains(row),
                snapshot.rows[row].indices.contains(columnIndex)
            else { return nil }

            let identifier = NSUserInterfaceItemIdentifier("table-grid-text-cell")
            let cell: NSTableCellView
            if let reusable = tableView.makeView(withIdentifier: identifier, owner: nil) as? NSTableCellView {
                cell = reusable
            } else {
                cell = makeCell(identifier: identifier)
            }
            cell.textField?.stringValue = snapshot.rows[row][columnIndex]
            return cell
        }

        func installColumns(on tableView: NSTableView) {
            for (index, columnSnapshot) in snapshot.columns.enumerated() {
                let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(index)))
                column.title = columnSnapshot.name
                column.minWidth = 80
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

        public func tableViewSelectionDidChange(_ notification: Notification) {
            guard let tableView = notification.object as? NSTableView else { return }
            onSelectionChange(tableView.selectedRowIndexes)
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
            updateSortIndicator(on: tableView)
            if snapshotChanged {
                // Row indexes are page-local. Never carry a selection from a
                // previous page/table into export actions for the new page.
                tableView.deselectAll(nil)
                onSelectionChange(IndexSet())
            }
            tableView.reloadData()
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

            let label = NSTextField(labelWithString: "")
            label.lineBreakMode = .byTruncatingTail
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

/// NSTableView's responder-chain copy behavior differs between AppKit versions.
/// This makes the expected database-client behavior explicit: selecting one or
/// more rows and pressing Command-C copies a tab-separated rectangle suitable
/// for Numbers, a spreadsheet, or a text editor.
@MainActor
private final class CopyingTableView: NSTableView {
    @objc func copy(_ sender: Any?) {
        let selectedRows = selectedRowIndexes
        guard !selectedRows.isEmpty, numberOfColumns > 0 else {
            NSSound.beep()
            return
        }

        let copiedRows = selectedRows.compactMap { row -> String? in
            guard row >= 0 else { return nil }
            return tableColumns.indices.map { column in
                cellText(atRow: row, column: column)
            }
            .map { $0.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ") }
            .joined(separator: "\t")
        }
        guard !copiedRows.isEmpty else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(copiedRows.joined(separator: "\n"), forType: .string)
    }

    private func cellText(atRow row: Int, column: Int) -> String {
        guard let cell = view(atColumn: column, row: row, makeIfNecessary: false) as? NSTableCellView else {
            return ""
        }
        return cell.textField?.stringValue ?? ""
    }
}

/// Compatibility alias retained for callers while the fixture is replaced.
public typealias FixtureTableView = TableGridView
