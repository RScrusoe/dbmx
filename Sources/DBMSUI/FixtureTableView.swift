import AppKit
import DBMSFFI
import SwiftUI

@MainActor
public struct TableGridView: NSViewRepresentable {
    public let snapshot: TableGridSnapshot
    public let sortColumn: String
    public let sortDirection: ExplorerTableSortDirection
    public let sortScope: ExplorerTableSortScope
    /// Builds the per-column header menu (sort scope + display actions).
    /// Returning nil disables the menu. Header clicks never sort directly.
    public let onHeaderMenu: @MainActor (String) -> NSMenu?
    public let onSelectionChange: @MainActor (IndexSet) -> Void
    public let onContextMenu: @MainActor (IndexSet) -> NSMenu?
    /// Opens the complete-value inspector for any cell.
    public let onCellDoubleClick: @MainActor (Int, Int) -> Void
    /// Builds a menu for the exact clicked cell. Returning nil falls back to
    /// `onContextMenu`'s row menu, keeping callers that only need rows working.
    public let onCellContextMenu: @MainActor (Int, Int, IndexSet) -> NSMenu?
    /// SwiftUI-owned selection state is fed back into the AppKit view. This
    /// prevents an update caused by the selection callback itself from
    /// dropping the highlight when the mouse button is released.
    public let selectedRows: IndexSet
    /// Visual-only refresh highlighting. Purely presentational.
    public let diff: SnapshotDiff?
    /// Presentation-only cell text override keyed by column index. Returning
    /// nil keeps the canonical `displayText`. Copy/export paths never consult
    /// this — they read `cells` directly.
    public let displayTextOverride: @MainActor (Int, ExplorerTableCell) -> String?
    /// Owner-controlled counter; any change forces visible cells to reload so
    /// presentation-only text (timestamps) refreshes without a refetch.
    public let displayGeneration: Int
    /// Trimmed in-page find query. Highlight-only: matching substrings in
    /// visible cells get an accent wash. Copy/export paths never consult this.
    public let findText: String
    /// Visible row to reveal, consumed once per generation bump. Used by the
    /// find bar's match navigation; nil means no requested scroll.
    public let scrollToRow: Int?
    public let scrollGeneration: Int
    public let widthStore: GridColumnWidthStore
    /// Shared one-page rendered-text matrix (cell render, width sampling, and
    /// find all read it). Nil keeps direct per-cell rendering.
    public let renderedTextMemo: GridRenderedTextMemo?
    /// Identity of the timestamp plan set behind `displayTextOverride`.
    /// Must change whenever the override's output for identical cells may
    /// change; the memo treats a mismatch as a miss.
    public let renderSignature: String
    /// Header column picks. Drives the header/cell tint and the clipboard scope.
    public let selectedColumns: GridColumnSelection
    /// Nil disables column selection, so header ⌘/⇧-clicks fall through to the
    /// existing header menu. Query results use this to stay unchanged.
    public let onColumnSelectionChange: (@MainActor (GridColumnSelection) -> Void)?

    public init(
        snapshot: TableGridSnapshot,
        sortColumn: String = "",
        sortDirection: ExplorerTableSortDirection = .ascending,
        sortScope: ExplorerTableSortScope = .database,
        onHeaderMenu: @escaping @MainActor (String) -> NSMenu? = { _ in nil },
        onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
        onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
        selectedRows: IndexSet = [],
        onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
        onCellContextMenu: @escaping @MainActor (Int, Int, IndexSet) -> NSMenu? = { _, _, _ in nil },
        diff: SnapshotDiff? = nil,
        displayTextOverride: @escaping @MainActor (Int, ExplorerTableCell) -> String? = { _, _ in nil },
        displayGeneration: Int = 0,
        findText: String = "",
        scrollToRow: Int? = nil,
        scrollGeneration: Int = 0,
        widthStore: GridColumnWidthStore = .shared,
        renderedTextMemo: GridRenderedTextMemo? = nil,
        renderSignature: String = "",
        selectedColumns: GridColumnSelection = GridColumnSelection(),
        onColumnSelectionChange: (@MainActor (GridColumnSelection) -> Void)? = nil
    ) {
        self.snapshot = snapshot
        self.sortColumn = sortColumn
        self.sortDirection = sortDirection
        self.sortScope = sortScope
        self.onHeaderMenu = onHeaderMenu
        self.onSelectionChange = onSelectionChange
        self.onContextMenu = onContextMenu
        self.selectedRows = selectedRows
        self.onCellDoubleClick = onCellDoubleClick
        self.onCellContextMenu = onCellContextMenu
        self.diff = diff
        self.displayTextOverride = displayTextOverride
        self.displayGeneration = displayGeneration
        self.findText = findText
        self.scrollToRow = scrollToRow
        self.scrollGeneration = scrollGeneration
        self.widthStore = widthStore
        self.renderedTextMemo = renderedTextMemo
        self.renderSignature = renderSignature
        self.selectedColumns = selectedColumns
        self.onColumnSelectionChange = onColumnSelectionChange
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(
            snapshot: snapshot,
            sortColumn: sortColumn,
            sortDirection: sortDirection,
            sortScope: sortScope,
            onHeaderMenu: onHeaderMenu,
            onSelectionChange: onSelectionChange,
            onContextMenu: onContextMenu,
            selectedRows: selectedRows,
            onCellDoubleClick: onCellDoubleClick,
            onCellContextMenu: onCellContextMenu,
            diff: diff,
            displayTextOverride: displayTextOverride,
            displayGeneration: displayGeneration,
            widthStore: widthStore,
            renderedTextMemo: renderedTextMemo,
            renderSignature: renderSignature,
            selectedColumns: selectedColumns,
            onColumnSelectionChange: onColumnSelectionChange
        )
    }

    public func makeNSView(context: Context) -> NSScrollView {
        let tableView = CopyingTableView()
        tableView.copyHandler = { [weak coordinator = context.coordinator] selectedRows in
            coordinator?.copySelectedRows(selectedRows)
        }
        tableView.doubleClickHandler = { [weak coordinator = context.coordinator] row, column in
            coordinator?.activateCell(row: row, column: column)
        }
        tableView.contextMenuHandler = { [weak coordinator = context.coordinator] tableView, event in
            coordinator?.contextMenu(for: event, in: tableView)
        }
        let headerView = GridHeaderView()
        headerView.contextMenuHandler = { [weak coordinator = context.coordinator] event, tableView in
            guard let coordinator, let header = tableView.headerView else { return nil }
            // The table's column lookup only covers its body; a point in the
            // header resolves to no column there, so ask the header itself.
            let point = header.convert(event.locationInWindow, from: nil)
            return coordinator.headerContextMenuForColumn(header.column(at: point))
        }
        headerView.dividerDoubleClickHandler = { [weak tableView, weak coordinator = context.coordinator] index in
            guard let tableView, let coordinator else { return }
            coordinator.autofitColumn(index, on: tableView)
        }
        tableView.headerView = headerView
        tableView.setAccessibilityIdentifier("fixture-table")
        tableView.usesAlternatingRowBackgroundColors = true
        tableView.gridStyleMask = .solidVerticalGridLineMask
        tableView.intercellSpacing = NSSize(width: 1, height: 0)
        tableView.gridColor = Theme.nsAdaptive(
            light: NSColor.black.withAlphaComponent(0.07),
            dark: NSColor.white.withAlphaComponent(0.06)
        )
        // Dense data still needs air. 24pt keeps roughly the same rows on
        // screen while giving each value its own band to sit in.
        tableView.rowHeight = 24
        tableView.style = .plain
        tableView.selectionHighlightStyle = .regular
        tableView.backgroundColor = .clear
        tableView.allowsColumnReordering = false
        tableView.allowsMultipleSelection = true
        // A normal click must never turn a valid row selection into an empty
        // selection on mouse-up. Page/table changes still clear selection
        // explicitly in Coordinator.update.
        tableView.allowsEmptySelection = false
        tableView.dataSource = context.coordinator
        tableView.delegate = context.coordinator
        tableView.target = context.coordinator
        tableView.doubleAction = #selector(Coordinator.handleTableDoubleAction(_:))
        context.coordinator.installColumns(on: tableView)
        context.coordinator.updateSortIndicator(on: tableView)

        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.documentView = tableView
        scrollView.drawsBackground = true
        scrollView.backgroundColor = Theme.nsAdaptive(
            light: NSColor(calibratedWhite: 0.99, alpha: 1),
            dark: NSColor(calibratedWhite: 0.125, alpha: 1)
        )
        return scrollView
    }

    /// The grid always fills what SwiftUI offers. Answering directly keeps
    /// SwiftUI from asking the scroll view for an Auto Layout fitting size,
    /// which re-solved the table's constraint engine on every shell update.
    public func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSScrollView, context: Context) -> CGSize? {
        CGSize(width: proposal.width ?? 400, height: proposal.height ?? 300)
    }

    public func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let tableView = scrollView.documentView as? NSTableView else { return }
        context.coordinator.update(
            snapshot: snapshot,
            sortColumn: sortColumn,
            sortDirection: sortDirection,
            sortScope: sortScope,
            onHeaderMenu: onHeaderMenu,
            onSelectionChange: onSelectionChange,
            onContextMenu: onContextMenu,
            selectedRows: selectedRows,
            onCellDoubleClick: onCellDoubleClick,
            onCellContextMenu: onCellContextMenu,
            diff: diff,
            displayTextOverride: displayTextOverride,
            displayGeneration: displayGeneration,
            findText: findText,
            scrollToRow: scrollToRow,
            scrollGeneration: scrollGeneration,
            renderedTextMemo: renderedTextMemo,
            renderSignature: renderSignature,
            selectedColumns: selectedColumns,
            onColumnSelectionChange: onColumnSelectionChange,
            tableView: tableView
        )
    }

    @MainActor
    public final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        static let headerHeight: CGFloat = 40
        static var headerNameFont: NSFont { GridHeaderTitles.nameFont }
        static var headerTypeFont: NSFont { GridHeaderTitles.typeFont }
        private static let normalFont = monoDataFont(weight: .regular)
        private static let changedFont = monoDataFont(weight: .bold)
        private static let nullFont = NSFontManager.shared.convert(normalFont, toHaveTrait: .italicFontMask)
        private static let diffBackgroundCGColor = Theme.nsAdaptive(
            light: NSColor(srgbRed: 0.11, green: 0.51, blue: 0.29, alpha: 0.14),
            dark: NSColor(srgbRed: 0.38, green: 0.82, blue: 0.55, alpha: 0.18)
        ).cgColor
        static let changedTextColor = Theme.nsAdaptive(
            light: NSColor(srgbRed: 0.09, green: 0.44, blue: 0.25, alpha: 1),
            dark: NSColor(srgbRed: 0.45, green: 0.87, blue: 0.60, alpha: 1)
        )
        /// NULL is an absence, not a value: it recedes and italicises so the
        /// eye can skip it while scanning a column of real data.
        static let nullTextColor = Theme.nsAdaptive(
            light: NSColor.black.withAlphaComponent(0.32),
            dark: NSColor.white.withAlphaComponent(0.30)
        )
        /// Wash behind in-page find matches. The app accent keeps find hits
        /// visually distinct from the green refresh-diff flash.
        static var findMatchBackground: NSColor {
            Theme.accentNS.withAlphaComponent(0.30)
        }
        private static let ascendingIndicatorImage = NSImage(systemSymbolName: "chevron.up", accessibilityDescription: nil)
        private static let descendingIndicatorImage = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)
        private static let localAscendingIndicatorImage = NSImage(systemSymbolName: "arrow.up", accessibilityDescription: nil)
        private static let localDescendingIndicatorImage = NSImage(systemSymbolName: "arrow.down", accessibilityDescription: nil)

        private static func monoDataFont(weight: NSFont.Weight) -> NSFont {
            let base = NSFont.systemFont(ofSize: NSFont.systemFontSize, weight: weight)
            guard let descriptor = base.fontDescriptor.withDesign(.monospaced) else { return base }
            return NSFont(descriptor: descriptor, size: base.pointSize) ?? base
        }

        private static func fadeInDiffLayer(_ layer: CALayer) {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            layer.removeAnimation(forKey: "opacity")
            layer.opacity = 0
            CATransaction.commit()
            CATransaction.begin()
            CATransaction.setAnimationDuration(Theme.Motion.standardDuration)
            layer.opacity = 1
            CATransaction.commit()
        }

        private var snapshot: TableGridSnapshot
        private var sortColumn: String
        private var sortDirection: ExplorerTableSortDirection
        private var sortScope: ExplorerTableSortScope
        private var onHeaderMenu: @MainActor (String) -> NSMenu?
        private var onSelectionChange: @MainActor (IndexSet) -> Void
        private var onContextMenu: @MainActor (IndexSet) -> NSMenu?
        private var onCellDoubleClick: @MainActor (Int, Int) -> Void
        private var onCellContextMenu: @MainActor (Int, Int, IndexSet) -> NSMenu?
        private var diff: SnapshotDiff?
        private var displayTextOverride: @MainActor (Int, ExplorerTableCell) -> String?
        private var widthStore: GridColumnWidthStore
        private var renderedTextMemo: GridRenderedTextMemo?
        private var renderSignature: String
        private var columnSelection: GridColumnSelection
        private var onColumnSelectionChange: (@MainActor (GridColumnSelection) -> Void)?
        /// Page identity the column widths were last measured for. Returning
        /// to a cached page with the same key and no more rows skips the
        /// NSString re-measure entirely; manual resizes stay in the store.
        private var lastWidthKey: String?
        private var lastWidthRowCount = 0
        private var userSizedColumnIndexes: Set<Int> = []
        private var isApplyingProgrammaticWidths = false
        /// Bumped by the owner whenever rendered text may change without a
        /// snapshot change (e.g. a timestamp display-mode toggle). Closures
        /// cannot be compared for equality.
        var displayGeneration = 0
        private var lastSeenDisplayGeneration = 0
        private var selectionCallbackGeneration = 0
        private var selectionCallbackTask: Task<Void, Never>?
        /// True while the coordinator itself is driving the AppKit selection
        /// (page/table swaps, SwiftUI state restores). Delegate echoes fired
        /// from those programmatic changes are ignored so a transient
        /// AppKit selection can never flash through SwiftUI state and back:
        /// previously that round trip painted one frame of highlight on the
        /// new page and then removed it.
        private var isApplyingProgrammaticSelection = false
        private var selectedRows: IndexSet
        private var findText: String = ""
        private var lastSeenFindText: String = ""
        /// Resolved once per update instead of once per matching cell:
        /// `Theme.accentNS` consults user defaults on every access.
        private var findHighlightColor: NSColor?
        /// Coordinator-local view of the current page's rendered matrix so the
        /// per-cell path never rebuilds a page identity or takes the shared
        /// memo's lock. Valid only for the recorded generation and plan
        /// signature; dropped whenever the rendered page changes.
        private var localMatrix: [[String]]?
        private var localMatrixGeneration = 0
        private var localMatrixSignature = ""
        private(set) var renderedPageIDBuildCount = 0
        private var scrollToRow: Int?
        private var scrollGeneration = 0
        private var lastAppliedScrollGeneration = 0

        init(
            snapshot: TableGridSnapshot,
            sortColumn: String = "",
            sortDirection: ExplorerTableSortDirection = .ascending,
            sortScope: ExplorerTableSortScope = .database,
            onHeaderMenu: @escaping @MainActor (String) -> NSMenu? = { _ in nil },
            onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
            onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
            selectedRows: IndexSet = [],
            onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
            onCellContextMenu: @escaping @MainActor (Int, Int, IndexSet) -> NSMenu? = { _, _, _ in nil },
            diff: SnapshotDiff? = nil,
            displayTextOverride: @escaping @MainActor (Int, ExplorerTableCell) -> String? = { _, _ in nil },
            displayGeneration: Int = 0,
            findText: String = "",
            scrollToRow: Int? = nil,
            scrollGeneration: Int = 0,
            widthStore: GridColumnWidthStore = .shared,
            renderedTextMemo: GridRenderedTextMemo? = nil,
            renderSignature: String = "",
            selectedColumns: GridColumnSelection = GridColumnSelection(),
            onColumnSelectionChange: (@MainActor (GridColumnSelection) -> Void)? = nil
        ) {
            self.snapshot = snapshot
            self.sortColumn = sortColumn
            self.sortDirection = sortDirection
            self.sortScope = sortScope
            self.onHeaderMenu = onHeaderMenu
            self.onSelectionChange = onSelectionChange
            self.onContextMenu = onContextMenu
            self.selectedRows = selectedRows
            self.columnSelection = selectedColumns
            self.onColumnSelectionChange = onColumnSelectionChange
            self.onCellDoubleClick = onCellDoubleClick
            self.onCellContextMenu = onCellContextMenu
            self.diff = diff
            self.displayTextOverride = displayTextOverride
            self.displayGeneration = displayGeneration
            self.lastSeenDisplayGeneration = displayGeneration
            self.findText = findText
            self.lastSeenFindText = findText
            self.findHighlightColor = findText.isEmpty ? nil : Self.findMatchBackground
            self.scrollToRow = scrollToRow
            self.scrollGeneration = scrollGeneration
            self.lastAppliedScrollGeneration = scrollGeneration
            self.widthStore = widthStore
            self.renderedTextMemo = renderedTextMemo
            self.renderSignature = renderSignature
        }

        /// True while columns are being swapped; the grid reports no rows so
        /// AppKit holds no row views during the swap.
        private var isSwappingColumns = false

        public func numberOfRows(in tableView: NSTableView) -> Int {
            isSwappingColumns ? 0 : snapshot.cells.count
        }

        public func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
            let identifier = NSUserInterfaceItemIdentifier("table-grid-row")
            if let reusable = tableView.makeView(withIdentifier: identifier, owner: nil) as? GridRowView {
                return reusable
            }
            let rowView = GridRowView()
            rowView.identifier = identifier
            return rowView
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
            let gridCell: TableGridCellView
            if let reusable = tableView.makeView(withIdentifier: identifier, owner: nil) as? TableGridCellView {
                gridCell = reusable
            } else {
                gridCell = makeCell(identifier: identifier)
            }
            let tableCell = snapshot.cells[row][columnIndex]
            let displayText = renderedDisplayText(row: row, column: columnIndex, cell: tableCell)
            let textField = gridCell.gridTextField
            textField.isEditable = false
            textField.isSelectable = false
            textField.stringValue = displayText
            gridCell.showsColumnSelection = columnSelection.indexes.contains(columnIndex)
            // Refresh highlighting is purely visual. New rows get a green row
            // tint; changed cells highlight only the affected cell. The flag
            // tracks whether this reused view already carries the highlight so
            // the fade-in runs once per insertion instead of per reload.
            let isChangedCell = diff?.changedCellSet.contains(SnapshotDiffCell(row: row, column: columnIndex)) ?? false
            let isHighlightedCell = isChangedCell || (diff?.addedRowIndexes.contains(row) ?? false)
            if isHighlightedCell, let layer = gridCell.layer {
                let isNewHighlight = !gridCell.showsDiffHighlight
                layer.backgroundColor = Self.diffBackgroundCGColor
                layer.cornerRadius = 4
                if isNewHighlight {
                    Self.fadeInDiffLayer(layer)
                }
                gridCell.showsDiffHighlight = true
            } else if gridCell.showsDiffHighlight {
                gridCell.showsDiffHighlight = false
                if let layer = gridCell.layer {
                    CATransaction.begin()
                    CATransaction.setDisableActions(true)
                    layer.removeAnimation(forKey: "opacity")
                    layer.opacity = 1
                    layer.backgroundColor = nil
                    CATransaction.commit()
                }
            }
            // Diff styling outranks null styling so a refresh flash stays
            // legible even on NULL cells; copy paths read `cells` directly and
            // are unaffected by either.
            if isChangedCell {
                textField.textColor = Self.changedTextColor
                textField.font = Self.changedFont
            } else if tableCell.isNull {
                textField.textColor = Self.nullTextColor
                textField.font = Self.nullFont
            } else {
                textField.textColor = .labelColor
                textField.font = Self.normalFont
            }
            // In-page find is highlight-only. Ranges are computed on the same
            // rendered text the cell shows, so timestamp display modes and
            // find highlighting always agree.
            var hasFindHit = false
            if !findText.isEmpty {
                let matchRanges = CellEditorSupport.findMatchNSRanges(in: displayText, query: findText)
                hasFindHit = !matchRanges.isEmpty
                if hasFindHit {
                    let highlighted = NSMutableAttributedString(
                        string: displayText,
                        attributes: [
                            .font: textField.font ?? Self.normalFont,
                            .foregroundColor: textField.textColor ?? NSColor.labelColor,
                        ]
                    )
                    let matchBackground = findHighlightColor ?? Self.findMatchBackground
                    for range in matchRanges {
                        highlighted.addAttribute(.backgroundColor, value: matchBackground, range: range)
                    }
                    textField.attributedStringValue = highlighted
                }
            }
            gridCell.showsFindHit = hasFindHit
            gridCell.onDoubleClick = { [weak self] in
                self?.activateCell(row: row, column: columnIndex)
            }
            return gridCell
        }

        func installColumns(on tableView: NSTableView) {
            // Rebuilt columns carry no indicator images, so the memo below
            // must be dropped to force one reapply.
            lastAppliedSortColumn = nil
            lastAppliedSortDirection = nil
            lastAppliedSortScope = nil
            // Keep the wider default readable instead of letting AppKit
            // redistribute it unpredictably. The enclosing scroll view owns
            // overflow, so wide tables scroll horizontally rather than
            // forcing the window/document view to grow beyond the viewport.
            tableView.columnAutoresizingStyle = .noColumnAutoresizing
            setHeaderHeight(on: tableView)
            let stored = widthStore.load(key: widthStoreKey, count: snapshot.columns.count)
            userSizedColumnIndexes = stored?.userSized ?? []
            isApplyingProgrammaticWidths = true
            defer { isApplyingProgrammaticWidths = false }
            for (index, columnSnapshot) in snapshot.columns.enumerated() {
                let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(index)))
                configureHeaderCell(column, name: columnSnapshot.name, type: columnSnapshot.type)
                if let storedWidth = stored?.widths[index] {
                    column.width = storedWidth
                } else {
                    column.width = neededWidth(for: index, autoFit: false)
                }
                column.minWidth = GridColumnWidthEstimator.minimumWidth
                tableView.addTableColumn(column)
            }
            saveWidths(from: tableView)
            lastWidthKey = widthStoreKey
            lastWidthRowCount = snapshot.cells.count
        }

        private func configureHeaderCell(_ column: NSTableColumn, name: String, type: String) {
            let cell = column.headerCell
            cell.attributedStringValue = GridHeaderTitles.attributedTitle(name: name, type: type)
            cell.alignment = .left
            cell.lineBreakMode = .byTruncatingTail
        }

        private func setHeaderHeight(on tableView: NSTableView) {
            guard let headerView = tableView.headerView,
                  headerView.frame.height != Self.headerHeight
            else { return }
            var frame = headerView.frame
            frame.size.height = Self.headerHeight
            headerView.frame = frame
        }

        private var widthStoreKey: String {
            let table = snapshot.sourceTable.map {
                "\($0.database.profileID)\u{1}\($0.database.name)\u{1}\($0.name)"
            } ?? "fixture"
            let structure = snapshot.columns.map { "\($0.name)\u{1}\($0.type)" }.joined(separator: "\u{2}")
            return table + "\u{3}" + structure
        }

        /// One rendered string per cell, shared by cell display, width
        /// sampling, and (via the injected memo) the background find pass.
        /// Without a memo this is a direct override call; with one, the first
        /// consumer per page builds the matrix and the rest read it.
        private func renderedDisplayText(row: Int, column: Int, cell: ExplorerTableCell) -> String {
            guard let renderedTextMemo else {
                return displayTextOverride(column, cell) ?? cell.displayText
            }
            if let matrix = localMatrix,
               localMatrixGeneration == lastSeenDisplayGeneration,
               localMatrixSignature == renderSignature
            {
                if matrix.indices.contains(row), matrix[row].indices.contains(column) {
                    return matrix[row][column]
                }
                return displayTextOverride(column, cell) ?? cell.displayText
            }
            renderedPageIDBuildCount += 1
            let pageID = GridRenderedPageID(snapshot: snapshot)
            let matrix: [[String]]
            if let cachedMatrix = renderedTextMemo.cached(
                pageID: pageID,
                generation: lastSeenDisplayGeneration,
                plansSignature: renderSignature
            ) {
                matrix = cachedMatrix
            } else {
                // Filtered find lenses render a row subset under a different page
                // identity; those transient views render directly instead of
                // evicting the shared full-page matrix.
                guard pageID.rowCount <= GridRenderedTextMemo.maxRows else {
                    return displayTextOverride(column, cell) ?? cell.displayText
                }
                matrix = renderedTextMemo.texts(
                    pageID: pageID,
                    generation: lastSeenDisplayGeneration,
                    plansSignature: renderSignature
                ) {
                    snapshot.cells.map { cells in
                        cells.enumerated().map { column, cell in
                            displayTextOverride(column, cell) ?? cell.displayText
                        }
                    }
                }
            }
            localMatrix = matrix
            localMatrixGeneration = lastSeenDisplayGeneration
            localMatrixSignature = renderSignature
            guard matrix.indices.contains(row), matrix[row].indices.contains(column) else {
                return displayTextOverride(column, cell) ?? cell.displayText
            }
            return matrix[row][column]
        }

        private func neededWidth(for index: Int, autoFit: Bool) -> CGFloat {
            guard snapshot.columns.indices.contains(index) else { return GridColumnWidthEstimator.minimumWidth }
            let column = snapshot.columns[index]
            let headerTextWidth = max(
                GridColumnWidthEstimator.measure(column.name, font: Self.headerNameFont),
                GridColumnWidthEstimator.measure(column.type, font: Self.headerTypeFont)
            )
            let limit = autoFit
                ? GridColumnWidthEstimator.autoFitValueTextLimit
                : GridColumnWidthEstimator.valueTextLimit
            let attributes: [NSAttributedString.Key: Any] = [.font: Self.normalFont]
            var measuredWidths: [String: CGFloat] = [:]
            let samples = GridColumnWidthEstimator.sampleIndexes(
                rowCount: snapshot.cells.count,
                sampleCount: GridColumnWidthEstimator.sampleRowCount
            ).map { row -> CGFloat in
                let text = String(renderedDisplayText(row: row, column: index, cell: snapshot.cells[row][index]).prefix(limit))
                let textWidth: CGFloat
                if let known = measuredWidths[text] {
                    textWidth = known
                } else {
                    textWidth = (text as NSString).size(withAttributes: attributes).width
                    measuredWidths[text] = textWidth
                }
                return textWidth + GridColumnWidthEstimator.cellPadding
            }
            return GridColumnWidthEstimator.width(
                headerTextWidth: headerTextWidth,
                sampleValueWidths: samples,
                maxAllowedWidth: autoFit
                    ? GridColumnWidthEstimator.autoFitMaximumWidth
                    : GridColumnWidthEstimator.defaultMaximumWidth
            )
        }

        private func saveWidths(from tableView: NSTableView) {
            var widths: [Int: CGFloat] = [:]
            for (index, column) in tableView.tableColumns.enumerated() {
                widths[index] = column.width
            }
            widthStore.save(key: widthStoreKey, widths: widths, userSized: userSizedColumnIndexes)
        }

        private func growWidthsToFitSamples(on tableView: NSTableView) {
            guard tableView.tableColumns.count == snapshot.columns.count else { return }
            isApplyingProgrammaticWidths = true
            defer { isApplyingProgrammaticWidths = false }
            var changed = false
            for index in snapshot.columns.indices where !userSizedColumnIndexes.contains(index) {
                let needed = neededWidth(for: index, autoFit: false)
                if needed > tableView.tableColumns[index].width {
                    tableView.tableColumns[index].width = needed
                    changed = true
                }
            }
            if changed { saveWidths(from: tableView) }
        }

        /// Drives the AppKit selection without letting its delegate echo reach
        /// SwiftUI state. `allowsEmptySelection` stays `false` for user
        /// gestures (clicking empty space never clears), but a programmatic
        /// empty selection must stick instead of being reinterpreted, so the
        /// flag is lifted only for the duration of the call.
        private func applyProgrammaticSelection(
            _ selection: IndexSet,
            on tableView: NSTableView,
            then followUp: () -> Void = {}
        ) {
            isApplyingProgrammaticSelection = true
            defer { isApplyingProgrammaticSelection = false }
            let previousAllowsEmptySelection = tableView.allowsEmptySelection
            tableView.allowsEmptySelection = true
            tableView.selectRowIndexes(selection, byExtendingSelection: false)
            followUp()
            tableView.allowsEmptySelection = previousAllowsEmptySelection
        }

        /// Repaints only the rows AppKit currently shows. Used for
        /// highlight-only changes (find text) where the row set is provably
        /// identical; anything else keeps the full reloadData path. A table
        /// that has never laid out reports no visible rows and falls back to
        /// a full reload so nothing stays stale.
        private func reloadVisibleRows(on tableView: NSTableView) {
            let visible = tableView.rows(in: tableView.visibleRect)
            guard visible.length > 0, !tableView.tableColumns.isEmpty else {
                tableView.reloadData()
                return
            }
            tableView.reloadData(
                forRowIndexes: IndexSet(integersIn: visible.location..<(visible.location + visible.length)),
                columnIndexes: IndexSet(integersIn: 0..<tableView.tableColumns.count)
            )
        }

        func autofitColumn(_ index: Int, on tableView: NSTableView) {
            guard snapshot.columns.indices.contains(index),
                  tableView.tableColumns.indices.contains(index)
            else { return }
            isApplyingProgrammaticWidths = true
            defer { isApplyingProgrammaticWidths = false }
            tableView.tableColumns[index].width = neededWidth(for: index, autoFit: true)
            userSizedColumnIndexes.insert(index)
            saveWidths(from: tableView)
        }

        public func tableViewColumnDidResize(_ notification: Notification) {
            guard !isApplyingProgrammaticWidths,
                  let tableView = notification.object as? NSTableView,
                  let column = notification.userInfo?["NSTableColumn"] as? NSTableColumn,
                  let index = tableView.tableColumns.firstIndex(of: column)
            else { return }
            userSizedColumnIndexes.insert(index)
            saveWidths(from: tableView)
        }

        public func tableView(_ tableView: NSTableView, didClick tableColumn: NSTableColumn) {
            guard
                let index = tableView.tableColumns.firstIndex(of: tableColumn),
                snapshot.columns.indices.contains(index)
            else { return }
            if
                let onColumnSelectionChange,
                let gesture = GridColumnSelection.gesture(for: NSApp.currentEvent?.modifierFlags ?? [])
            {
                onColumnSelectionChange(columnSelection.applying(gesture, to: index))
                return
            }
            guard
                let menu = onHeaderMenu(snapshot.columns[index].name),
                let headerView = tableView.headerView,
                let event = NSApp.currentEvent
            else { return }
            NSMenu.popUpContextMenu(menu, with: event, for: headerView)
        }

        /// Column tint is presentation only. A change repaints the header and
        /// the cells AppKit already shows; no text is re-rendered or refetched.
        /// Cells scrolled in later pick up their state in `viewFor`.
        private func applyColumnSelectionAppearance(on tableView: NSTableView) {
            (tableView.headerView as? GridHeaderView)?.selectedColumnIndexes = columnSelection.indexes
            let visibleRows = tableView.rows(in: tableView.visibleRect)
            for row in visibleRows.location..<NSMaxRange(visibleRows) {
                for column in tableView.tableColumns.indices {
                    let cell = tableView.view(atColumn: column, row: row, makeIfNecessary: false) as? TableGridCellView
                    cell?.showsColumnSelection = columnSelection.indexes.contains(column)
                }
            }
        }

        func activateCell(row: Int, column: Int) {
            guard snapshot.cells.indices.contains(row), snapshot.columns.indices.contains(column) else { return }
            onCellDoubleClick(row, column)
        }

        @objc func handleTableDoubleAction(_ sender: Any?) {
            guard let tableView = sender as? NSTableView else { return }
            activateCell(row: tableView.clickedRow, column: tableView.clickedColumn)
        }

        public func tableViewSelectionDidChange(_ notification: Notification) {
            guard let tableView = notification.object as? NSTableView else { return }
            // Programmatic selection changes below drive AppKit directly and
            // report back explicitly. Their delegate echo carries a transient
            // selection that must never reach SwiftUI state.
            guard !isApplyingProgrammaticSelection else { return }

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

        /// AppKit has no delegate hook for table context menus; the table
        /// subclass routes right-clicks here from its `menu(for:)` override.
        func contextMenu(
            for event: NSEvent,
            in tableView: NSTableView
        ) -> NSMenu? {
            let point = tableView.convert(event.locationInWindow, from: nil)
            let clickedRow = tableView.row(at: point)
            let clickedColumn = tableView.column(at: point)
            guard clickedRow >= 0 else {
                // A right-click on a column header (no rows under the menu
                // event) offers the column's display-mode actions.
                guard
                    clickedColumn >= 0,
                    let headerView = tableView.headerView,
                    headerView.frame.contains(headerView.convert(event.locationInWindow, from: nil))
                else { return nil }
                return headerContextMenu(forColumns: IndexSet(integer: clickedColumn))
            }
            return rowContextMenu(
                tableView: tableView,
                clickedRow: clickedRow,
                clickedColumn: clickedColumn
            )
        }

        func rowContextMenu(
            tableView: NSTableView,
            clickedRow: Int,
            clickedColumn: Int
        ) -> NSMenu? {
            // A right-click on an unselected row should act like database
            // clients users already know: make that row the selection before
            // presenting actions. Right-clicking an already selected row keeps
            // the complete multi-row selection intact.
            if !tableView.selectedRowIndexes.contains(clickedRow) {
                tableView.selectRowIndexes(IndexSet(integer: clickedRow), byExtendingSelection: false)
            }
            if
                let menu = onCellContextMenu(clickedRow, clickedColumn, tableView.selectedRowIndexes),
                snapshot.cells.indices.contains(clickedRow),
                snapshot.columns.indices.contains(clickedColumn)
            {
                return menu
            }
            return onContextMenu(tableView.selectedRowIndexes)
        }

        private func headerContextMenu(forColumns columnIndexes: IndexSet) -> NSMenu? {
            guard
                let index = columnIndexes.first,
                snapshot.columns.indices.contains(index)
            else { return nil }
            return onHeaderMenu(snapshot.columns[index].name)
        }

        func headerContextMenuForColumn(_ columnIndex: Int) -> NSMenu? {
            headerContextMenu(forColumns: IndexSet(integer: columnIndex))
        }

        func update(
            snapshot: TableGridSnapshot,
            sortColumn: String = "",
            sortDirection: ExplorerTableSortDirection = .ascending,
            sortScope: ExplorerTableSortScope = .database,
            onHeaderMenu: @escaping @MainActor (String) -> NSMenu? = { _ in nil },
            onSelectionChange: @escaping @MainActor (IndexSet) -> Void = { _ in },
            onContextMenu: @escaping @MainActor (IndexSet) -> NSMenu? = { _ in nil },
            selectedRows: IndexSet = [],
            onCellDoubleClick: @escaping @MainActor (Int, Int) -> Void = { _, _ in },
            onCellContextMenu: @escaping @MainActor (Int, Int, IndexSet) -> NSMenu? = { _, _, _ in nil },
            diff: SnapshotDiff? = nil,
            displayTextOverride: @escaping @MainActor (Int, ExplorerTableCell) -> String? = { _, _ in nil },
            displayGeneration: Int = 0,
            findText: String = "",
            scrollToRow: Int? = nil,
            scrollGeneration: Int = 0,
            renderedTextMemo: GridRenderedTextMemo? = nil,
            renderSignature: String = "",
            selectedColumns: GridColumnSelection = GridColumnSelection(),
            onColumnSelectionChange: (@MainActor (GridColumnSelection) -> Void)? = nil,
            tableView: NSTableView
        ) {
            let snapshotChanged = !snapshot.isSameRenderedPage(as: self.snapshot)
            let diffChanged = self.diff != diff
            // A redelivered identical page (same fetch identity) needs no
            // column work at all: the columns are provably unchanged, so even
            // the structural comparison and the width re-measure are skipped.
            if !snapshotChanged {
                self.snapshot = snapshot
            } else if self.snapshot.columns != snapshot.columns {
                // AppKit walks every live row view for each added or removed
                // column (~80ms for 25 rows x 15 columns). Emptying the rows
                // first makes the swap cost only the header work; the
                // reloadData below repopulates them once.
                isSwappingColumns = true
                tableView.reloadData()
                for column in tableView.tableColumns {
                    tableView.removeTableColumn(column)
                }
                self.snapshot = snapshot
                localMatrix = nil
                installColumns(on: tableView)
                isSwappingColumns = false
            } else {
                self.snapshot = snapshot
                localMatrix = nil
                // Widths persist per table+column-structure in the width store.
                // A cached page with no more rows than already measured keeps
                // its widths; only genuinely new row volume re-measures, and
                // manually resized columns are never touched.
                let key = widthStoreKey
                if key != lastWidthKey || snapshot.cells.count > lastWidthRowCount {
                    growWidthsToFitSamples(on: tableView)
                    lastWidthKey = key
                    lastWidthRowCount = snapshot.cells.count
                }
            }
            self.sortColumn = sortColumn
            self.sortDirection = sortDirection
            self.sortScope = sortScope
            self.onHeaderMenu = onHeaderMenu
            self.onSelectionChange = onSelectionChange
            self.onContextMenu = onContextMenu
            self.selectedRows = selectedRows
            let columnSelectionChanged = selectedColumns != columnSelection
            columnSelection = selectedColumns
            self.onColumnSelectionChange = onColumnSelectionChange
            if columnSelectionChanged || snapshotChanged {
                applyColumnSelectionAppearance(on: tableView)
            }
            self.onCellDoubleClick = onCellDoubleClick
            self.onCellContextMenu = onCellContextMenu
            self.diff = diff
            self.displayTextOverride = displayTextOverride
            self.renderedTextMemo = renderedTextMemo
            self.renderSignature = renderSignature
            let displayGenerationChanged = displayGeneration != lastSeenDisplayGeneration
            lastSeenDisplayGeneration = displayGeneration
            // The rendered-text memo is keyed per page, so a new snapshot
            // needs no invalidation: its matrix builds once under the new
            // identity while previously seen pages stay cached for tab
            // switches back.
            let findTextChanged = findText != lastSeenFindText
            lastSeenFindText = findText
            self.findText = findText
            self.findHighlightColor = findText.isEmpty ? nil : Self.findMatchBackground
            self.scrollToRow = scrollToRow
            self.scrollGeneration = scrollGeneration
            updateSortIndicator(on: tableView)
            if snapshotChanged || displayGenerationChanged || (diffChanged && !snapshotChanged) {
                selectionCallbackGeneration &+= 1
                selectionCallbackTask?.cancel()
                // Row indexes are page-local. Never carry a selection from a
                // previous page/table into export actions for the new page.
                // The empty selection is applied with the echo suppressed so
                // AppKit's transient selection can never round-trip through
                // SwiftUI state and flash one frame of highlight. The owner
                // is only notified when clamping changed what it passed, so
                // a tab switch restoring an already-empty selection costs no
                // extra body evaluation mid-update.
                // The reload runs under the same lifted empty-selection guard:
                // otherwise AppKit reselects row 0 after the reload, echoes it
                // through SwiftUI, and reopens row detail with one extra full
                // shell update per tab switch.
                applyProgrammaticSelection(IndexSet(), on: tableView) { tableView.reloadData() }
                if selectedRows.count > 0 { onSelectionChange(IndexSet()) }
            } else if findTextChanged {
                // Highlight-only change: the row set is identical, so only
                // the rows AppKit actually shows repaint, with the
                // authoritative selection restored instead of cleared.
                reloadVisibleRows(on: tableView)
                let validRows = IndexSet(selectedRows.filter { $0 < snapshot.cells.count })
                applyProgrammaticSelection(validRows, on: tableView)
            } else if tableView.selectedRowIndexes != selectedRows {
                // A SwiftUI state update can recreate or refresh the
                // representable during the same mouse gesture. Restore the
                // authoritative selection after that update so mouse-up does
                // not visually clear a valid single/range/multi selection.
                let validRows = IndexSet(selectedRows.filter { $0 < snapshot.cells.count })
                applyProgrammaticSelection(validRows, on: tableView)
            }
            if scrollGeneration != lastAppliedScrollGeneration {
                lastAppliedScrollGeneration = scrollGeneration
                if let scrollToRow, snapshot.cells.indices.contains(scrollToRow) {
                    tableView.scrollRowToVisible(scrollToRow)
                }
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
            let csv = TableGridClipboard.csv(
                snapshot: snapshot,
                selectedRows: selectedRows,
                columnIndexes: columnSelection.exportColumnIndexes
            )
            guard !csv.isEmpty else {
                NSSound.beep()
                return
            }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(csv, forType: .string)
        }

        private(set) var sortIndicatorApplicationCount = 0
        private(set) var lastAppliedSortColumn: String?
        private(set) var lastAppliedSortDirection: ExplorerTableSortDirection?
        private(set) var lastAppliedSortScope: ExplorerTableSortScope?

        func updateSortIndicator(on tableView: NSTableView) {
            guard
                lastAppliedSortColumn != sortColumn
                    || lastAppliedSortDirection != sortDirection
                    || lastAppliedSortScope != sortScope
            else { return }
            let databaseSymbol = sortDirection == .ascending ? Self.ascendingIndicatorImage : Self.descendingIndicatorImage
            let localSymbol = sortDirection == .ascending ? Self.localAscendingIndicatorImage : Self.localDescendingIndicatorImage
            let symbol = sortScope == .currentPage ? localSymbol : databaseSymbol
            for (index, column) in tableView.tableColumns.enumerated() {
                let isSorted = snapshot.columns.indices.contains(index) && snapshot.columns[index].name == sortColumn
                tableView.setIndicatorImage(isSorted ? symbol : nil, in: column)
            }
            lastAppliedSortColumn = sortColumn
            lastAppliedSortDirection = sortDirection
            lastAppliedSortScope = sortScope
            sortIndicatorApplicationCount += 1
        }

        private func makeCell(identifier: NSUserInterfaceItemIdentifier) -> TableGridCellView {
            TableGridCellView(identifier: identifier)
        }

    }
}

@MainActor
final class TableGridCellView: NSTableCellView {
    let gridTextField = NSTextField(labelWithString: "")
    var onDoubleClick: (() -> Void)?
    var showsDiffHighlight = false
    /// Painted here rather than on the layer: the layer background already
    /// carries the refresh-diff wash, and the two must stack, not overwrite.
    var showsColumnSelection = false {
        didSet {
            guard showsColumnSelection != oldValue else { return }
            needsDisplay = true
        }
    }
    /// Whole-cell wash for a find hit. Drawn here so it stays visible on a
    /// selected row, where the navigated match's row is always selected.
    var showsFindHit = false {
        didSet {
            guard showsFindHit != oldValue else { return }
            needsDisplay = true
        }
    }
    private static let findHitFill = NSColor.systemYellow.withAlphaComponent(0.35)
    private static let columnSelectionFill = Theme.nsAdaptive(
        light: NSColor(srgbRed: 0.05, green: 0.47, blue: 0.55, alpha: 0.10),
        dark: NSColor(srgbRed: 0.29, green: 0.79, blue: 0.86, alpha: 0.12)
    )

    init(identifier: NSUserInterfaceItemIdentifier) {
        super.init(frame: .zero)
        self.identifier = identifier

        gridTextField.lineBreakMode = .byTruncatingTail
        gridTextField.isEditable = false
        gridTextField.isSelectable = false
        textField = gridTextField
        wantsLayer = true
        addSubview(gridTextField)
    }

    // Manual frame layout: constraint-based cells made every page install
    // solve an Auto Layout engine across hundreds of cells.
    override func layout() {
        super.layout()
        let height = ceil(gridTextField.intrinsicContentSize.height)
        gridTextField.frame = NSRect(
            x: Self.horizontalInset,
            y: floor((bounds.height - height) / 2),
            width: max(0, bounds.width - Self.horizontalInset * 2),
            height: height
        )
    }

    private static let horizontalInset: CGFloat = 9

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        // The fills are confined to this cell; a dirty rect that spans the row
        // would otherwise tint every column the row shows.
        let cellRect = dirtyRect.intersection(bounds)
        if showsFindHit {
            Self.findHitFill.setFill()
            cellRect.fill()
        }
        guard showsColumnSelection else { return }
        Self.columnSelectionFill.setFill()
        cellRect.fill()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard bounds.contains(point) else { return nil }
        // The cell view receives all display clicks. This prevents the
        // non-editable label from consuming a double-click as word selection.
        return self
    }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 {
            onDoubleClick?()
            return
        }
        guard let tableView = enclosingTableView else {
            super.mouseDown(with: event)
            return
        }
        // Forward ordinary clicks to NSTableView so row selection keeps its
        // standard native behavior.
        tableView.mouseDown(with: event)
    }

    private var enclosingTableView: NSTableView? {
        var ancestor = superview
        while let view = ancestor {
            if let tableView = view as? NSTableView { return tableView }
            ancestor = view.superview
        }
        return nil
    }
}

/// NSTableView's responder-chain copy behavior differs between AppKit versions.
/// Keep the database-client default explicit: selecting one or more rows and
/// pressing Command-C copies CSV with a header row.
@MainActor
final class CopyingTableView: NSTableView {
    var copyHandler: (@MainActor (IndexSet) -> Void)?
    var doubleClickHandler: (@MainActor (Int, Int) -> Void)?
    var contextMenuHandler: (@MainActor (NSTableView, NSEvent) -> NSMenu?)?

    @objc func copy(_ sender: Any?) {
        copyHandler?(selectedRowIndexes)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        contextMenuHandler?(self, event) ?? super.menu(for: event)
    }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 {
            let point = convert(event.locationInWindow, from: nil)
            let row = self.row(at: point)
            let column = self.column(at: point)
            if row >= 0, column >= 0 {
                doubleClickHandler?(row, column)
                return
            }
        }
        super.mouseDown(with: event)
    }
}

/// Two-line column header titles: semibold name over a smaller type line.
public enum GridHeaderTitles {
    nonisolated(unsafe) static let nameFont = NSFont.systemFont(ofSize: NSFont.systemFontSize, weight: .semibold)
    nonisolated(unsafe) static let typeFont = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)

    public static func attributedTitle(name: String, type: String) -> NSAttributedString {
        let nameAttributes: [NSAttributedString.Key: Any] = [
            .font: nameFont,
            .foregroundColor: NSColor.labelColor,
        ]
        let typeAttributes: [NSAttributedString.Key: Any] = [
            .font: typeFont,
            .foregroundColor: Theme.accentNS,
        ]
        let title = NSMutableAttributedString(string: name, attributes: nameAttributes)
        if !type.isEmpty {
            title.append(NSAttributedString(string: "\n"))
            title.append(NSAttributedString(string: type, attributes: typeAttributes))
        }
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .left
        paragraph.lineBreakMode = .byTruncatingTail
        title.addAttribute(.paragraphStyle, value: paragraph, range: NSRange(location: 0, length: title.length))
        return title
    }
}

/// The header view is a sibling branch of the responder chain, so it needs its
/// own `menu(for:)` override to offer column display actions.
@MainActor
final class GridHeaderView: NSTableHeaderView {
    var contextMenuHandler: (@MainActor (NSEvent, NSTableView) -> NSMenu?)?
    var dividerDoubleClickHandler: (@MainActor (Int) -> Void)?
    var selectedColumnIndexes = IndexSet() {
        didSet {
            guard selectedColumnIndexes != oldValue else { return }
            needsDisplay = true
        }
    }
    private static let selectedColumnFill = Theme.nsAdaptive(
        light: NSColor(srgbRed: 0.05, green: 0.47, blue: 0.55, alpha: 0.22),
        dark: NSColor(srgbRed: 0.29, green: 0.79, blue: 0.86, alpha: 0.24)
    )

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        // The header lives in the scroll view's header clip view, so its
        // superview is never the table; `tableView` is the owning table.
        guard !selectedColumnIndexes.isEmpty, let tableView else { return }
        Self.selectedColumnFill.setFill()
        for index in selectedColumnIndexes where tableView.tableColumns.indices.contains(index) {
            let rect = headerRect(ofColumn: index)
            if rect.intersects(dirtyRect) {
                rect.fill()
            }
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        if let handler = contextMenuHandler, let tableView {
            if let menu = handler(event, tableView) {
                return menu
            }
        }
        return super.menu(for: event)
    }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2, let tableView = superview as? NSTableView {
            let point = convert(event.locationInWindow, from: nil)
            for index in tableView.tableColumns.indices {
                if abs(point.x - headerRect(ofColumn: index).maxX) <= 4 {
                    dividerDoubleClickHandler?(index)
                    return
                }
            }
        }
        super.mouseDown(with: event)
    }
}

/// Pure, bounded formatting for the grid's native Command-C path.
///
/// The grid receives an immutable page, so copying never performs another
/// database request and never depends on which cell views AppKit virtualized.
enum TableGridClipboard {
    /// Nil copies every column; a set limits both the header and the rows to
    /// those snapshot columns, in table order.
    static func csv(snapshot: TableGridSnapshot, selectedRows: IndexSet, columnIndexes: IndexSet? = nil) -> String {
        let validRows = selectedRows.compactMap { index -> [ExplorerTableCell]? in
            guard snapshot.cells.indices.contains(index) else { return nil }
            return snapshot.cells[index]
        }
        let columns = snapshot.columns.indices.filter { columnIndexes?.contains($0) ?? true }
        guard !validRows.isEmpty, !columns.isEmpty else { return "" }

        var lines = [columns.map { csvField(snapshot.columns[$0].name) }.joined(separator: ",")]
        lines.append(contentsOf: validRows.map { row in
            columns.map { index in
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
        guard value.contains(where: { $0 == "," || $0 == "\"" || $0 == "\n" || $0 == "\r" }) else {
            return value
        }
        return "\"\(value.replacingOccurrences(of: "\"", with: "\"\""))\""
    }
}

/// Compatibility alias retained for callers while the fixture is replaced.
public typealias FixtureTableView = TableGridView


/// Selection in the grid uses the app's signal accent rather than the system
/// highlight, so a selected data row reads the same as a selected sidebar row.
final class GridRowView: NSTableRowView {
    private static let selectionFill = Theme.nsAdaptive(
        light: NSColor(srgbRed: 0.05, green: 0.47, blue: 0.55, alpha: 0.20),
        dark: NSColor(srgbRed: 0.29, green: 0.79, blue: 0.86, alpha: 0.22)
    )
    private static let selectionRail = Theme.accentNS

    override var isEmphasized: Bool {
        get { true }
        set { _ = newValue }
    }

    override func drawSelection(in dirtyRect: NSRect) {
        guard selectionHighlightStyle != .none else { return }
        Self.selectionFill.setFill()
        bounds.fill()
        Self.selectionRail.setFill()
        NSRect(x: 0, y: 0, width: 2, height: bounds.height).fill()
    }
}
