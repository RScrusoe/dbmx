@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Refresh, loader-strip, Escape, and auto-refresh-hold regressions behind
/// the Cmd-R / Apply / right-panel / auto-reload fix sweep.
@MainActor
final class RefreshFeedbackTests: XCTestCase {
    private final class OpCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0

        func bump() { lock.withLock { count += 1 } }
        var value: Int { lock.withLock { count } }
    }

    private let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
    private let table = ExplorerTable(database: ExplorerDatabase(profileID: "profile-a", name: "tenant_a"), name: "users")

    private let columns = [
        ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
        ExplorerColumn(name: "note", type: "VARCHAR(255)", isNullable: true)
    ]

    private func makeSnapshot() -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: [
                [.signedInteger(7), .text("hello", truncated: false)],
                [.signedInteger(8), .text("world", truncated: false)]
            ],
            offset: 0,
            hasMore: false
        )
    }

    private func makeFixture() async -> (viewModel: ExplorerViewModel, counter: OpCounter) {
        let page = makeSnapshot()
        let counter = OpCounter()
        let table = self.table
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [table], hasMore: false) },
            browse: { _, _, _ in counter.bump(); return page },
            browseInSession: { _, _, _, _ in counter.bump(); return page },
            updateCell: { _, _, _ in counter.bump() },
            readCell: { _, _, _, _ in nil }
        ))
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: table)
        await settle()
        guard case .loaded = viewModel.tableState else {
            fatalError("fixture failed to load its page")
        }
        return (viewModel, counter)
    }

    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }

    private func waitFor(_ condition: @autoclosure () -> Bool, timeout: TimeInterval = 5) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return condition()
    }

    /// An invalid (half-typed) draft must never swallow Cmd-R: the refresh
    /// still fetches with the last applied filters while the draft keeps its
    /// validation message on screen.
    func testRefreshWithInvalidDraftStillFetchesWithAppliedFilters() async {
        let fixture = await makeFixture()
        let baseline = fixture.counter.value
        let draft = try! XCTUnwrap(fixture.viewModel.filterRows.first)
        fixture.viewModel.setFilterRowEnabled(draft.id, enabled: true)

        fixture.viewModel.refreshTable()

        let fetched = await waitFor(fixture.counter.value == baseline + 1)
        XCTAssertTrue(fetched, "refresh must fetch even with an invalid draft row")
        XCTAssertEqual(fixture.viewModel.filterValidationMessage, "Enter a filter value.")
        XCTAssertEqual(fixture.viewModel.filterRows.first?.id, draft.id, "the draft stays on screen untouched")
        XCTAssertTrue(fixture.viewModel.filterRows.first?.isEnabled ?? false)
    }

    /// The strip must be up before the first await point so every Apply/Cmd-R
    /// paints feedback, and it must survive a fast page for its minimum beat.
    func testRefreshStripRaisesSynchronouslyAndPersistsMinimumBeat() async {
        let fixture = await makeFixture()

        fixture.viewModel.refreshTable()

        XCTAssertTrue(
            fixture.viewModel.isTableRefreshInFlight,
            "the strip must raise synchronously, not inside the fetch task"
        )
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertTrue(
            fixture.viewModel.isTableRefreshInFlight,
            "a fast page must not flash the strip for a single runloop"
        )
        let cleared = await waitFor(!fixture.viewModel.isTableRefreshInFlight)
        XCTAssertTrue(cleared, "the strip must clear after its minimum beat")
    }

    /// Apply keeps its validation gate: an invalid draft explains itself and
    /// issues no request.
    func testApplyWithInvalidDraftDoesNotFetchAndExplains() async {
        let fixture = await makeFixture()
        let baseline = fixture.counter.value
        let draft = try! XCTUnwrap(fixture.viewModel.filterRows.first)
        fixture.viewModel.setFilterRowEnabled(draft.id, enabled: true)

        fixture.viewModel.applyFilters()
        await settle()

        XCTAssertEqual(fixture.counter.value, baseline, "invalid drafts must not fetch")
        XCTAssertEqual(fixture.viewModel.filterValidationMessage, "Enter a filter value.")
    }

    /// Typing a complete-but-unapplied value holds auto-refresh with a named
    /// cause; applying releases it.
    func testValidDraftHoldsAutoRefreshUntilApplied() async {
        let fixture = await makeFixture()
        let draft = try! XCTUnwrap(fixture.viewModel.filterRows.first)

        fixture.viewModel.setFilterRowValue(draft.id, value: "7")

        XCTAssertTrue(fixture.viewModel.autoRefresh.hasUnappliedFilterEdits)
        XCTAssertEqual(fixture.viewModel.autoRefresh.pauseReasons(), [.unappliedFilters])

        fixture.viewModel.applyFilters()
        await settle()

        XCTAssertFalse(fixture.viewModel.autoRefresh.hasUnappliedFilterEdits)
        XCTAssertEqual(fixture.viewModel.autoRefresh.pauseReasons(), [])
    }

    /// An invalid draft never holds: refreshes run with applied filters.
    func testInvalidDraftDoesNotHoldAutoRefresh() async {
        let fixture = await makeFixture()
        let draft = try! XCTUnwrap(fixture.viewModel.filterRows.first)
        fixture.viewModel.setFilterRowEnabled(draft.id, enabled: true)

        XCTAssertFalse(fixture.viewModel.autoRefresh.hasUnappliedFilterEdits)
    }
}
