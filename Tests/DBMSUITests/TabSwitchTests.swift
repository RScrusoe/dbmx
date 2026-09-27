@testable import DBMSUI
import Combine
import DBMSFFI
import Foundation
import XCTest

/// Counts estimate calls so tests can assert the footer cache survives tab
/// switches instead of re-running EXPLAIN for an already-seen filtered set.
private final class TabSwitchEstimateCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var calls = 0

    func bump() { lock.withLock { calls += 1 } }
    var value: Int { lock.withLock { calls } }
}

private final class TabSwitchFakeClient: ExplorerClient, @unchecked Sendable {
    static let snapshotGeneration: UInt64 = 9_001

    let profile = ExplorerProfile(
        id: "profile-tabs", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let tenant = ExplorerDatabase(profileID: "profile-tabs", name: "tenant_a")
    var users: ExplorerTable { ExplorerTable(database: tenant, name: "users") }
    var orders: ExplorerTable { ExplorerTable(database: tenant, name: "orders") }

    let estimates = TabSwitchEstimateCounter()

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [tenant], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        database == tenant.name ? tenant : nil
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [users, orders], hasMore: false)
    }

    private func snapshot(table: ExplorerTable, request: ExplorerTableBrowseRequest) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"], ["2"]],
            offset: request.offset,
            hasMore: false,
            schemaGeneration: Self.snapshotGeneration
        )
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }

    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? {
        Self.snapshotGeneration
    }

    func estimateRowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        estimates.bump()
        return ExplorerRowCount(value: 2, isExact: false)
    }

    func clearTableSession(sessionID: String) async throws {}
}

@MainActor
final class TabSwitchTests: XCTestCase {
    private func settle() async {
        for _ in 0..<20 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(20))
    }

    /// Opens users in the first tab and orders in a second tab, settling
    /// both loads. Returns both context IDs with the second tab active.
    private func makeTwoTabs(
        viewModel: ExplorerViewModel,
        client: TabSwitchFakeClient
    ) async -> (first: UUID, second: UUID) {
        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let first = viewModel.activeContextID
        viewModel.openTable(inNewTab: client.orders)
        await settle()
        let second = viewModel.activeContextID
        XCTAssertNotEqual(first, second)
        return (first, second)
    }

    /// Revisiting a tab must restore its cached estimate synchronously
    /// instead of re-running EXPLAIN for an already-seen filtered set.
    func testTabSwitchRestoresCachedRowCountWithoutRefetch() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        let tabs = await makeTwoTabs(viewModel: viewModel, client: client)
        let callsBeforeSwitch = client.estimates.value
        XCTAssertGreaterThan(callsBeforeSwitch, 0)

        viewModel.activateContext(tabs.first)
        await settle()
        XCTAssertEqual(
            client.estimates.value,
            callsBeforeSwitch,
            "revisiting a tab must reuse its cached row count"
        )
        guard case let .available(count) = viewModel.rowCountState else {
            return XCTFail("expected a restored estimate, got \(viewModel.rowCountState)")
        }
        XCTAssertEqual(count.value, 2)
    }

    /// A tab switch installs the retained page directly and never computes a
    /// refresh diff, so no added-row highlighting can flash.
    func testTabSwitchLeavesNoDiffHighlight() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        let tabs = await makeTwoTabs(viewModel: viewModel, client: client)

        viewModel.activateContext(tabs.first)
        await settle()
        viewModel.activateContext(tabs.second)
        await settle()

        XCTAssertNil(viewModel.snapshotDiff)
    }

    /// A tab switch focuses the destination tab's selected filter row so
    /// typing filters immediately after switching tabs.
    func testTabSwitchFocusesDestinationTabSelectedFilterRow() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        let tabs = await makeTwoTabs(viewModel: viewModel, client: client)

        viewModel.activateContext(tabs.first)
        await settle()

        XCTAssertFalse(
            viewModel.filterRows.isEmpty,
            "the destination tab must install its filter row on switch"
        )
        if let selected = viewModel.selectedFilterRowID {
            XCTAssertTrue(
                viewModel.filterRows.contains(where: { $0.id == selected }),
                "the destination selection must still exist after the switch"
            )
            XCTAssertEqual(viewModel.filterRowToFocusOnTabSwitch, selected)
        } else {
            XCTAssertEqual(
                viewModel.filterRowToFocusOnTabSwitch,
                viewModel.filterRows.first?.id
            )
        }
        XCTAssertNotNil(viewModel.filterRowToFocusOnTabSwitch)
    }

    /// A stale selection (the selected ID is no longer among the rows) falls
    /// back to the first row, so focus never lands on a missing editor.
    func testTabSwitchFilterFocusFallsBackToFirstRow() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        _ = await makeTwoTabs(viewModel: viewModel, client: client)

        XCTAssertFalse(viewModel.filterRows.isEmpty)
        viewModel.selectFilterRow(nil)
        XCTAssertNil(viewModel.selectedFilterRowID)
        XCTAssertEqual(
            viewModel.filterRowToFocusOnTabSwitch,
            viewModel.filterRows.first?.id
        )
    }

    /// With several rows the tab-switch focus follows the selected row.
    func testTabSwitchFilterFocusFollowsSelectedRow() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        _ = await makeTwoTabs(viewModel: viewModel, client: client)

        viewModel.addFilterRow()
        viewModel.addFilterRow()
        XCTAssertGreaterThanOrEqual(viewModel.filterRows.count, 3)
        let target = viewModel.filterRows[0].id
        viewModel.selectFilterRow(target)
        XCTAssertEqual(viewModel.selectedFilterRowID, target)
        XCTAssertEqual(viewModel.filterRowToFocusOnTabSwitch, target)

        let last = viewModel.filterRows.last!.id
        viewModel.selectFilterRow(last)
        XCTAssertEqual(viewModel.filterRowToFocusOnTabSwitch, last)
    }

    /// A cached tab revisit must never publish a blank/loading frame between
    /// the two installed pages.
    func testTabSwitchPublishesNoLoadingStates() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        let tabs = await makeTwoTabs(viewModel: viewModel, client: client)

        var events: [ExplorerLoadState<ExplorerTableSnapshot>] = []
        var cancellables = Set<AnyCancellable>()
        viewModel.$tableState.sink { events.append($0) }.store(in: &cancellables)
        let countBeforeSwitch = events.count

        viewModel.activateContext(tabs.first)
        await settle()

        let switchEvents = events.dropFirst(countBeforeSwitch)
        XCTAssertFalse(switchEvents.isEmpty, "expected the retained page install to publish")
        for event in switchEvents {
            switch event {
            case .idle, .loading:
                return XCTFail("tab switch published a blank frame: \(event)")
            case .loaded, .empty, .failed:
                break
            }
        }
    }

    /// A cached tab switch must stay bounded in view-model publishes so a
    /// switch never regresses into per-field publish storms.
    func testTabSwitchPublishCountStaysBounded() async {
        let client = TabSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        let tabs = await makeTwoTabs(viewModel: viewModel, client: client)
        await settle()

        var publishes = 0
        var cancellables = Set<AnyCancellable>()
        viewModel.objectWillChange.sink { publishes += 1 }.store(in: &cancellables)
        viewModel.activateContext(tabs.first)
        await settle()
        cancellables.removeAll()

        print("TAB_SWITCH_PUBLISHES=\(publishes)")
        // Old value was 20 before the publish-guard optimization.
        XCTAssertLessThanOrEqual(publishes, 9)
    }
}
