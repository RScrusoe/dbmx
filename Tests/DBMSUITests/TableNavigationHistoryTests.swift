@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private func entry(_ context: UUID, _ tableName: String) -> TableHistoryEntry {
    TableHistoryEntry(
        contextID: context,
        table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: tableName)
    )
}

final class TableNavigationHistoryTests: XCTestCase {
    private let firstTab = UUID()
    private let secondTab = UUID()

    func testEmptyHistoryHasNoStepsAndNeverWraps() {
        var history = TableNavigationHistory()

        XCTAssertFalse(history.canGoBack)
        XCTAssertFalse(history.canGoForward)
        XCTAssertNil(history.stepBack(current: nil) { _ in true })
        XCTAssertNil(history.stepForward(current: nil) { _ in true })
        XCTAssertFalse(history.canGoBack)
        XCTAssertFalse(history.canGoForward)
    }

    func testFirstVisitRecordsNothing() {
        var history = TableNavigationHistory()
        history.recordVisit(entry(firstTab, "users"), comingFrom: nil)

        XCTAssertFalse(history.canGoBack)
        XCTAssertFalse(history.canGoForward)
    }

    func testVisitToDifferentTablePushesPreviousOntoBackStack() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        history.recordVisit(entry(firstTab, "audit_events"), comingFrom: users)

        XCTAssertTrue(history.canGoBack)
        XCTAssertFalse(history.canGoForward)

        let destination = history.stepBack(current: entry(firstTab, "audit_events")) { _ in true }

        XCTAssertEqual(destination, users)
        XCTAssertEqual(history.forwardStack, [entry(firstTab, "audit_events")])
        XCTAssertTrue(history.canGoForward)
    }

    func testStepForwardExchangesCurrentBackOntoBackStack() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        history.recordVisit(audit, comingFrom: users)
        _ = history.stepBack(current: audit) { _ in true }

        let destination = history.stepForward(current: users) { _ in true }

        XCTAssertEqual(destination, audit)
        XCTAssertEqual(history.backStack, [users])
        XCTAssertTrue(history.canGoBack)
        XCTAssertFalse(history.canGoForward)
    }

    func testSameTableRevisitInDifferentTabRecordsNothing() {
        var history = TableNavigationHistory()
        let usersInFirstTab = entry(firstTab, "users")
        history.recordVisit(usersInFirstTab, comingFrom: nil)

        history.recordVisit(entry(secondTab, "users"), comingFrom: usersInFirstTab)

        XCTAssertFalse(history.canGoBack)
        XCTAssertTrue(history.backStack.isEmpty)
    }

    func testNewBranchClearsForwardStack() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        history.recordVisit(audit, comingFrom: users)
        _ = history.stepBack(current: audit) { _ in true }
        XCTAssertTrue(history.canGoForward)

        history.recordVisit(entry(firstTab, "orders"), comingFrom: users)

        XCTAssertFalse(history.canGoForward)
        XCTAssertEqual(history.backStack, [users])
    }

    func testRepeatedSteppingStopsAtBothEndsWithoutWrapping() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        let orders = entry(firstTab, "orders")
        history.recordVisit(audit, comingFrom: users)
        history.recordVisit(orders, comingFrom: audit)

        XCTAssertEqual(history.stepBack(current: orders) { _ in true }, audit)
        XCTAssertEqual(history.stepBack(current: audit) { _ in true }, users)
        XCTAssertNil(history.stepBack(current: users) { _ in true })
        XCTAssertNil(history.stepBack(current: users) { _ in true })
        XCTAssertEqual(history.backStack, [])
        XCTAssertEqual(history.forwardStack, [orders, audit], "forward replays in reverse traversal order")

        XCTAssertEqual(history.stepForward(current: users) { _ in true }, audit)
        XCTAssertEqual(history.stepForward(current: audit) { _ in true }, orders)
        XCTAssertNil(history.stepForward(current: orders) { _ in true })
        XCTAssertNil(history.stepForward(current: orders) { _ in true })
    }

    func testCapacityKeepsMostRecentEntriesOnly() {
        var history = TableNavigationHistory()
        var previous = entry(firstTab, "table_0")
        for index in 1..<(TableNavigationHistory.capacity + 12) {
            let next = entry(firstTab, "table_\(index)")
            history.recordVisit(next, comingFrom: previous)
            previous = next
        }

        XCTAssertEqual(history.backStack.count, TableNavigationHistory.capacity)
        XCTAssertEqual(history.backStack.first, entry(firstTab, "table_11"))
        XCTAssertEqual(history.backStack.last, entry(firstTab, "table_\((TableNavigationHistory.capacity + 12) - 2)"))
    }

    func testPruneContextsRemovesClosedTabEntriesFromBothStacks() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        let otherTabOrders = entry(secondTab, "orders")
        history.recordVisit(audit, comingFrom: users)
        history.recordVisit(otherTabOrders, comingFrom: audit)
        _ = history.stepBack(current: otherTabOrders) { _ in true }
        XCTAssertTrue(history.canGoBack)

        history.pruneContexts(notIn: [secondTab])

        XCTAssertFalse(history.canGoBack)
        XCTAssertTrue(history.canGoForward, "entries owned by live tabs survive pruning")
        XCTAssertEqual(history.forwardStack, [otherTabOrders])

        history.pruneContexts(notIn: [firstTab])
        XCTAssertFalse(history.canGoForward)
    }

    func testStepBackDropsUnreachableEntriesAboveTheDestination() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let staleAudit = entry(firstTab, "audit_events")
        let orders = entry(secondTab, "orders")
        history.recordVisit(staleAudit, comingFrom: users)
        history.recordVisit(orders, comingFrom: staleAudit)

        let destination = history.stepBack(current: orders) { $0 == users }

        XCTAssertEqual(destination, users)
        XCTAssertEqual(history.backStack, [])
        XCTAssertEqual(history.forwardStack, [orders])
    }

    func testStepBackKeepsOlderEntriesBelowADroppedDestination() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        let staleOrders = entry(secondTab, "orders")
        history.recordVisit(audit, comingFrom: users)
        history.recordVisit(staleOrders, comingFrom: audit)

        let destination = history.stepBack(current: staleOrders) { $0 == audit }

        XCTAssertEqual(destination, audit)
        XCTAssertEqual(history.backStack, [users])
        XCTAssertEqual(history.forwardStack, [staleOrders])
    }

    func testStepWithNoReachableEntriesClearsThatStackOnly() {
        var history = TableNavigationHistory()
        let users = entry(firstTab, "users")
        let audit = entry(firstTab, "audit_events")
        history.recordVisit(audit, comingFrom: users)
        history.recordVisit(entry(secondTab, "orders"), comingFrom: audit)

        let current = entry(secondTab, "payments")
        XCTAssertNil(history.stepBack(current: current) { _ in false })

        XCTAssertFalse(history.canGoBack)
        XCTAssertFalse(history.canGoForward, "current must not be pushed when no destination exists")
    }
}
