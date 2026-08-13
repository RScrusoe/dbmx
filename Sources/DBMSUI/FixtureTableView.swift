import AppKit
import SwiftUI

@MainActor
public struct TableGridView: NSViewRepresentable {
    public let snapshot: TableGridSnapshot

    public init(snapshot: TableGridSnapshot) {
        self.snapshot = snapshot
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(snapshot: snapshot)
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

        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.documentView = tableView
        return scrollView
    }

    public func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let tableView = scrollView.documentView as? NSTableView else { return }
        context.coordinator.update(snapshot: snapshot, tableView: tableView)
    }

    @MainActor
    public final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        private var snapshot: TableGridSnapshot

        init(snapshot: TableGridSnapshot) {
            self.snapshot = snapshot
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

        func update(snapshot: TableGridSnapshot, tableView: NSTableView) {
            if self.snapshot.columns != snapshot.columns {
                for column in tableView.tableColumns {
                    tableView.removeTableColumn(column)
                }
                self.snapshot = snapshot
                installColumns(on: tableView)
            } else {
                self.snapshot = snapshot
            }
            tableView.reloadData()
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
