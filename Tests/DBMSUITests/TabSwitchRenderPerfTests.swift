@testable import DBMSUI
import AppKit
import Combine
import DBMSFFI
import QuartzCore
import SwiftUI
import XCTest

/// Hosts the complete shell with a production-sized catalog and measures the
/// main-thread cost of a tab switch end to end (state swap, SwiftUI graph
/// update, AppKit layout and display). This is the cost the user feels.
private struct RenderPerfClient: ExplorerClient {
    let profile = ExplorerProfile(
        id: "profile-perf", name: "Perf", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    var database: ExplorerDatabase { ExplorerDatabase(profileID: profile.id, name: "tenant_perf") }
    var tables: [ExplorerTable] { (0..<677).map { ExplorerTable(database: database, name: "background_table_\($0)") } }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: tables, hasMore: false)
    }
    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        .init(items: tables, hasMore: false)
    }

    private func snapshot(table: ExplorerTable, request: ExplorerTableBrowseRequest) -> ExplorerTableSnapshot {
        let width = table.name.hasSuffix("1") ? 9 : 12
        let columns = (0..<width).map { index in
            ExplorerColumn(name: "\(table.name)_col_\(index)", type: "VARCHAR(64)", isNullable: true, isPrimaryKey: index == 0, columnKey: index == 0 ? "PRI" : "")
        }
        let rows = (0..<25).map { row in (0..<width).map { "value \(row) \($0) lorem ipsum" } }
        return ExplorerTableSnapshot(table: table, columns: columns, rows: rows, offset: request.offset, hasMore: true, schemaGeneration: 7)
    }

    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }
    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, sessionID: String, refresh: Bool) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }
    func probeTableSession(sessionID: String, table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> UInt64? { 7 }
    func estimateRowCount(table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> ExplorerRowCount {
        ExplorerRowCount(value: 1_000, isExact: false)
    }
    func clearTableSession(sessionID: String) async throws {}
}

@MainActor
final class TabSwitchRenderPerfTests: XCTestCase {
    private func spin(_ seconds: Double) { RunLoop.main.run(until: Date(timeIntervalSinceNow: seconds)) }

    private func pump(_ seconds: Double = 0.05) {
        let until = Date(timeIntervalSinceNow: seconds)
        while Date() < until { spin(0.005) }
    }

    private func settle() async {
        for _ in 0..<10 {
            for _ in 0..<20 { await Task.yield() }
            pump(0.02)
        }
    }

    func testTabSwitchMainThreadCost() async throws {
        let client = RenderPerfClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        let host = NSHostingView(rootView: NativeShellView(viewModel: viewModel))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1400, height: 900), styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = host
        window.isReleasedWhenClosed = false
        window.makeKeyAndOrderFront(nil)
        defer { window.orderOut(nil) }

        viewModel.activeContext.select(profile: client.profile, loadDatabaseCatalog: false)
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.tables[1])
        await settle()
        let first = viewModel.activeContextID
        viewModel.openTable(inNewTab: client.tables[ProcessInfo.processInfo.environment["PERF_SAME"] == nil ? 2 : 1])
        await settle()
        let second = viewModel.activeContextID
        XCTAssertNotEqual(first, second)

        var costs: [Double] = []
        for index in 0..<(ProcessInfo.processInfo.environment["PERF_SWITCHES"].flatMap(Int.init) ?? 10) {
            let target = index.isMultiple(of: 2) ? first : second
            let start = CACurrentMediaTime()
            var publishes = 0
            let sub = viewModel.objectWillChange.sink { publishes += 1 }
            viewModel.activateContext(target)
            // Drain everything the switch schedules: SwiftUI transactions,
            // the async restore task, AppKit layout and display.
            var phases: [String] = []
            func lap(_ name: String, _ since: inout Double) {
                let now = CACurrentMediaTime(); phases.append("\(name)=\(Int((now - since) * 1000))"); since = now
            }
            var t = start
            lap("activate", &t)
            for pass in 0..<6 {
                for _ in 0..<20 { await Task.yield() }
                lap("y\(pass)", &t)
                spin(0.001)
                lap("rl\(pass)", &t)
                host.layoutSubtreeIfNeeded()
                lap("lay\(pass)", &t)
                window.displayIfNeeded()
                lap("disp\(pass)", &t)
            }
            if index == 5 { print("PHASES \(phases.joined(separator: " "))") }
            costs.append((CACurrentMediaTime() - start) * 1000)
            pump(0.03)
            sub.cancel()
            print("SWITCH publishes=\(publishes)")
        }
        var noop: [Double] = []
        for _ in 0..<10 {
            let start = CACurrentMediaTime()
            viewModel.objectWillChange.send()
            for _ in 0..<3 {
                for _ in 0..<20 { await Task.yield() }
                spin(0.001)
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
            }
            noop.append((CACurrentMediaTime() - start) * 1000)
            pump(0.03)
        }
        print("NOOP_PUBLISH_COST ms \(noop.map { String(format: "%.0f", $0) })")
        let sorted = costs.sorted()
        // Generous regression budget: today's switch costs ~340ms; a return
        // to the multi-second stalls this harness was built to catch fails.
        XCTAssertLessThan(sorted[sorted.count / 2], 1500)
        print("TAB_SWITCH_COST ms median=\(String(format: "%.1f", sorted[sorted.count / 2])) max=\(String(format: "%.1f", sorted.last!)) all=\(costs.map { String(format: "%.0f", $0) })")
    }
}
