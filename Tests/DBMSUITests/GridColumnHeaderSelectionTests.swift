@testable import DBMSUI
import AppKit
import DBMSFFI
import SwiftUI
import XCTest

/// Header ⌘/⇧-clicks and column tint, driven through real mouse events in a
/// live window. Pure selection rules live in GridColumnSelectionTests; these
/// cover the AppKit wiring that those tests cannot reach.
@MainActor
final class GridColumnHeaderSelectionTests: XCTestCase {
    func testCommandClickSelectsOnlyTheClickedHeaderColumn() throws {
        let recorder = GridRecorder()
        let harness = try makeHarness(recorder: recorder)
        defer { harness.close() }

        try harness.click(headerColumn: 1, modifiers: [.command])

        XCTAssertEqual(recorder.selections.map(\.indexes), [IndexSet(integer: 1)])
        XCTAssertEqual(harness.header.selectedColumnIndexes, IndexSet(integer: 1))
        XCTAssertTrue(harness.table.selectedRowIndexes.isEmpty)
        XCTAssertEqual(harness.tintedColumns(), [1])
    }

    /// State checks passed while the rendered tint spread across every column
    /// of each row, so this compares sampled pixels before and after the click.
    func testCommandClickChangesPixelsOnlyInTheClickedColumn() throws {
        let harness = try makeHarness()
        defer { harness.close() }
        let before = try harness.renderedColors()

        try harness.click(headerColumn: 1, modifiers: [.command])
        let after = try harness.renderedColors()

        let changed = Set(before.keys.filter { sample in
            guard let beforeColor = before[sample], let afterColor = after[sample] else { return true }
            return !isSameColor(beforeColor, afterColor)
        })
        XCTAssertEqual(changed, [.header(1), .cell(row: 0, column: 1), .cell(row: 5, column: 1)])
    }

    func testShiftClickExtendsColumnRangeFromTheCommandClickAnchor() throws {
        let recorder = GridRecorder()
        let harness = try makeHarness(recorder: recorder)
        defer { harness.close() }

        try harness.click(headerColumn: 0, modifiers: [.command])
        try harness.click(headerColumn: 2, modifiers: [.shift])

        XCTAssertEqual(recorder.selections.last?.indexes, IndexSet(0...2))
        XCTAssertEqual(harness.header.selectedColumnIndexes, IndexSet(0...2))
        XCTAssertEqual(harness.tintedColumns(), [0, 1, 2])
    }

    func testPlainHeaderClickDoesNotSelectColumns() throws {
        let recorder = GridRecorder()
        let harness = try makeHarness(recorder: recorder)
        defer { harness.close() }

        try harness.click(headerColumn: 1, modifiers: [])

        XCTAssertTrue(recorder.selections.isEmpty)
        XCTAssertTrue(harness.tintedColumns().isEmpty)
    }

    func testCommandClickIsInertWhereColumnSelectionIsDisabled() throws {
        let recorder = GridRecorder()
        let harness = try makeHarness(recorder: recorder, acceptsSelection: false)
        defer { harness.close() }

        try harness.click(headerColumn: 1, modifiers: [.command])

        XCTAssertTrue(recorder.selections.isEmpty)
        XCTAssertTrue(harness.header.selectedColumnIndexes.isEmpty)
    }

    /// The header sits in the scroll view's clip view, so its superview is never
    /// the table. A right-click must still resolve the column it landed on.
    func testRightClickOnHeaderRequestsMenuForThatColumn() throws {
        let recorder = GridRecorder()
        let harness = try makeHarness(recorder: recorder) { name in
            recorder.headerMenuRequests.append(name)
            let menu = NSMenu()
            menu.addItem(NSMenuItem(title: "Select Column", action: nil, keyEquivalent: ""))
            return menu
        }
        defer { harness.close() }

        let event = try harness.mouseEvent(.rightMouseDown, at: harness.headerCenter(column: 1), modifiers: [])
        let menu = try XCTUnwrap(harness.header.menu(for: event))

        XCTAssertEqual(recorder.headerMenuRequests, ["name"])
        XCTAssertEqual(menu.items.map(\.title), ["Select Column"])
    }

    private func makeHarness(
        recorder: GridRecorder = GridRecorder(),
        acceptsSelection: Bool = true,
        headerMenu: @escaping @MainActor (String) -> NSMenu? = { _ in nil }
    ) throws -> GridHarness {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: SelectionHost(
            snapshot: makeSnapshot(),
            recorder: recorder,
            acceptsSelection: acceptsSelection,
            onHeaderMenu: headerMenu
        ))
        return try GridHarness(host: host)
    }

    private func makeSnapshot() -> TableGridSnapshot {
        TableGridSnapshot(
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
                ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: false),
                ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
            ],
            rows: (0..<12).map { ["\($0)", "name\($0)", "note\($0)"] }
        )
    }
}

@MainActor
private final class GridRecorder {
    var selections: [GridColumnSelection] = []
    var headerMenuRequests: [String] = []
}

private enum GridSample: Hashable {
    case header(Int)
    case cell(row: Int, column: Int)
}

private struct SelectionHost: View {
    let snapshot: TableGridSnapshot
    let recorder: GridRecorder
    let acceptsSelection: Bool
    let onHeaderMenu: @MainActor (String) -> NSMenu?
    @State private var selection = GridColumnSelection()

    var body: some View {
        TableGridView(
            snapshot: snapshot,
            onHeaderMenu: onHeaderMenu,
            selectedColumns: selection,
            onColumnSelectionChange: callback
        )
    }

    private var callback: (@MainActor (GridColumnSelection) -> Void)? {
        guard acceptsSelection else { return nil }
        let recorder = recorder
        return { newValue in
            recorder.selections.append(newValue)
            selection = newValue
        }
    }
}

@MainActor
private struct GridHarness {
    let window: NSWindow
    let host: NSView
    let table: NSTableView
    let header: GridHeaderView

    init(host: NSView) throws {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 820, height: 680),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.contentView = host
        window.isReleasedWhenClosed = false
        window.makeKeyAndOrderFront(nil)
        host.frame = window.contentView?.bounds ?? .zero
        Self.pumpRunLoop()

        let table = try XCTUnwrap(Self.firstTableView(in: host))
        self.window = window
        self.host = host
        self.table = table
        self.header = try XCTUnwrap(table.headerView as? GridHeaderView)
    }

    func close() {
        window.orderOut(nil)
    }

    /// The mouse-down goes straight to the header: NSWindow drops synthetic
    /// shift-modified mouse-downs in tests (body rows too), so routing through
    /// the window would exercise the harness instead of the header. AppKit's
    /// tracking loop reads the queued mouse-up, and that event's modifiers are
    /// what the header reports to `didClick`.
    func click(headerColumn column: Int, modifiers: NSEvent.ModifierFlags) throws {
        let location = headerCenter(column: column)
        NSApp.postEvent(try mouseEvent(.leftMouseUp, at: location, modifiers: modifiers), atStart: false)
        header.mouseDown(with: try mouseEvent(.leftMouseDown, at: location, modifiers: modifiers))
        Self.pumpRunLoop()
        while NSApp.nextEvent(matching: .any, until: Date(), inMode: .default, dequeue: true) != nil {}
    }

    func mouseEvent(_ type: NSEvent.EventType, at location: NSPoint, modifiers: NSEvent.ModifierFlags) throws -> NSEvent {
        try XCTUnwrap(NSEvent.mouseEvent(
            with: type,
            location: location,
            modifierFlags: modifiers,
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: window.windowNumber,
            context: nil,
            eventNumber: 0,
            clickCount: 1,
            pressure: 1
        ))
    }

    func headerCenter(column: Int) -> NSPoint {
        let rect = header.headerRect(ofColumn: column)
        return header.convert(NSPoint(x: rect.midX, y: rect.midY), to: nil)
    }

    func tintedColumns() -> Set<Int> {
        var columns = Set<Int>()
        for row in 0..<table.numberOfRows {
            for column in table.tableColumns.indices {
                let cell = table.view(atColumn: column, row: row, makeIfNecessary: false) as? TableGridCellView
                if cell?.showsColumnSelection == true { columns.insert(column) }
            }
        }
        return columns
    }

    func renderedColors() throws -> [GridSample: [CGFloat]] {
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: bitmap)

        var colors: [GridSample: [CGFloat]] = [:]
        for column in table.tableColumns.indices {
            colors[.header(column)] = try color(in: bitmap, at: header.headerRect(ofColumn: column), of: header)
        }
        for row in [0, 5] {
            let rowRect = table.rect(ofRow: row)
            for column in table.tableColumns.indices {
                let cellRect = table.frameOfCell(atColumn: column, row: row)
                let sampleRect = NSRect(x: cellRect.minX + 4, y: rowRect.minY + 2, width: 4, height: rowRect.height - 4)
                colors[.cell(row: row, column: column)] = try color(in: bitmap, at: sampleRect, of: table)
            }
        }
        return colors
    }

    private func color(in bitmap: NSBitmapImageRep, at rect: NSRect, of view: NSView) throws -> [CGFloat] {
        let inHost = view.convert(NSPoint(x: rect.midX, y: rect.midY), to: host)
        let scale = CGFloat(bitmap.pixelsWide) / host.bounds.width
        let bitmapY = host.isFlipped ? inHost.y : host.bounds.height - inHost.y
        let pixel = try XCTUnwrap(bitmap.colorAt(x: Int(inHost.x * scale), y: Int(bitmapY * scale)))
        let rgb = try XCTUnwrap(pixel.usingColorSpace(.deviceRGB))
        return [rgb.redComponent, rgb.greenComponent, rgb.blueComponent]
    }

    private static func firstTableView(in view: NSView) -> NSTableView? {
        if let table = view as? NSTableView { return table }
        for subview in view.subviews {
            if let found = firstTableView(in: subview) { return found }
        }
        return nil
    }

    private static func pumpRunLoop() {
        RunLoop.main.run(until: Date().addingTimeInterval(0.15))
    }
}

private func isSameColor(_ lhs: [CGFloat], _ rhs: [CGFloat]) -> Bool {
    zip(lhs, rhs).allSatisfy { abs($0 - $1) < 0.01 }
}
