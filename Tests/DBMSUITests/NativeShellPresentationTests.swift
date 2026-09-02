@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

@MainActor
final class NativeShellPresentationTests: XCTestCase {
    func testCloseCommandTargetsTabOnlyWhenMultipleTabsExist() {
        XCTAssertEqual(
            ExplorerCloseCommandAction.resolve(tabCount: 2),
            .closeTab
        )
        XCTAssertEqual(
            ExplorerCloseCommandAction.resolve(tabCount: 8),
            .closeTab
        )
        XCTAssertEqual(
            ExplorerCloseCommandAction.resolve(tabCount: 1),
            .terminateApplication
        )
        XCTAssertEqual(
            ExplorerCloseCommandAction.resolve(tabCount: 0),
            .terminateApplication
        )
    }

    func testTableCatalogRowsExcludeRecentTablesToKeepOneSelectionRow() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let recent = ExplorerTable(database: database, name: "archived_activity")
        let other = ExplorerTable(database: database, name: "actions")

        let catalogRows = NativeShellView.catalogRowsExcludingRecent(
            allTables: [recent, other],
            recentTables: [recent]
        )

        XCTAssertEqual(catalogRows, [other])
        XCTAssertEqual(
            Set([recent] + catalogRows).count,
            2,
            "the same table must have one canonical selectable row"
        )
    }

    func testTableCatalogRowsPreserveCatalogWhenThereAreNoRecentTables() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let tables = [
            ExplorerTable(database: database, name: "actions"),
            ExplorerTable(database: database, name: "users")
        ]

        XCTAssertEqual(
            NativeShellView.catalogRowsExcludingRecent(allTables: tables, recentTables: []),
            tables
        )
    }

    func testTableCatalogRowsDeduplicateByStableTableIdentity() {
        let database = ExplorerDatabase(profileID: "profile", name: "database")
        let firstInstance = ExplorerTable(database: database, name: "actions")
        let secondInstance = ExplorerTable(database: database, name: "actions")
        let other = ExplorerTable(database: database, name: "users")

        XCTAssertEqual(
            NativeShellView.catalogRowsExcludingRecent(
                allTables: [firstInstance, other],
                recentTables: [secondInstance]
            ),
            [other]
        )
    }

    func testSelectedTableRemainsActiveAfterKeyboardHighlightIsCleared() {
        XCTAssertTrue(
            NativeShellView.isTableRowActive(
                tableID: "events",
                selectedTableID: "events",
                highlightedTableID: nil
            )
        )
        XCTAssertFalse(
            NativeShellView.isTableRowActive(
                tableID: "users",
                selectedTableID: "events",
                highlightedTableID: nil
            )
        )
    }

    func testPendingTableHighlightAlsoMarksRowActiveBeforeCommit() {
        XCTAssertTrue(
            NativeShellView.isTableRowActive(
                tableID: "events",
                selectedTableID: nil,
                highlightedTableID: "events"
            )
        )
    }

    func testContextDropPayloadAcceptsFirstValidUUIDAndRejectsInvalidValues() {
        let expected = UUID()
        XCTAssertEqual(
            NativeShellView.contextID(fromDropValues: ["not-a-uuid", expected.uuidString]),
            expected
        )
        XCTAssertNil(NativeShellView.contextID(fromDropValues: ["not-a-uuid", "still-invalid"]))
        XCTAssertNil(NativeShellView.contextID(fromDropValues: []))
    }

    func testAutoReloadMenuPresentationLabelsEveryIntervalAndSelectsExactlyOneOption() {
        let states: [(AutoRefreshInterval?, String)] = [
            (nil, "Auto-reload · Off"),
            (.fiveSeconds, "Auto-reload · 5s"),
            (.tenSeconds, "Auto-reload · 10s"),
            (.thirtySeconds, "Auto-reload · 30s")
        ]

        for (interval, expectedLabel) in states {
            let presentation = AutoReloadMenuPresentation(interval: interval)

            XCTAssertEqual(presentation.label, expectedLabel)
            XCTAssertEqual(
                presentation.options.map(\.title),
                ["Off", "5s", "10s", "30s"]
            )
            XCTAssertEqual(
                presentation.options.filter(\.isSelected).count,
                1,
                "exactly one menu option must be selected for \(String(describing: interval))"
            )
            XCTAssertEqual(presentation.options.first(where: \.isSelected)?.interval, interval)
        }
    }

    func testReloadFeedbackInFlightTakesPrecedenceOverRecentCompletion() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = ReloadFeedbackPresentation.resolve(
            interval: .tenSeconds,
            isInFlight: true,
            loadedAt: now.addingTimeInterval(-1),
            now: now
        )

        XCTAssertEqual(presentation.title, "Reloading…")
        XCTAssertEqual(presentation.symbol, "arrow.clockwise")
        XCTAssertEqual(presentation.accessibilityValue, "Reload in progress")
        XCTAssertTrue(presentation.isInFlight)
        XCTAssertFalse(presentation.justReloaded)
    }

    func testReloadFeedbackShowsCompletionBeforeThreeSeconds() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = ReloadFeedbackPresentation.resolve(
            interval: .fiveSeconds,
            isInFlight: false,
            loadedAt: now.addingTimeInterval(-2),
            now: now
        )

        XCTAssertEqual(presentation.title, "Reloaded just now")
        XCTAssertEqual(presentation.symbol, "checkmark.circle.fill")
        XCTAssertEqual(presentation.accessibilityValue, "Reload completed")
        XCTAssertFalse(presentation.isInFlight)
        XCTAssertTrue(presentation.justReloaded)
    }

    func testReloadFeedbackReturnsToIntervalLabelAtExactlyThreeSeconds() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = ReloadFeedbackPresentation.resolve(
            interval: .thirtySeconds,
            isInFlight: false,
            loadedAt: now.addingTimeInterval(-3),
            now: now
        )

        XCTAssertEqual(presentation.title, "Auto-reload · 30s")
        XCTAssertEqual(presentation.symbol, "arrow.triangle.2.circlepath")
        XCTAssertEqual(presentation.accessibilityValue, "Every 30s")
        XCTAssertFalse(presentation.isInFlight)
        XCTAssertFalse(presentation.justReloaded)
    }

    func testReloadFeedbackWithNoLoadedSnapshotUsesIntervalLabelForEveryChoice() {
        for interval in AutoRefreshInterval.allCases {
            let presentation = ReloadFeedbackPresentation.resolve(
                interval: interval,
                isInFlight: false,
                loadedAt: nil,
                now: Date(timeIntervalSinceReferenceDate: 10_000)
            )

            XCTAssertEqual(presentation.title, "Auto-reload · \(interval.displayName)")
            XCTAssertEqual(presentation.symbol, "arrow.triangle.2.circlepath")
            XCTAssertEqual(presentation.accessibilityValue, "Every \(interval.displayName)")
            XCTAssertFalse(presentation.isInFlight)
            XCTAssertFalse(presentation.justReloaded)
        }
    }

    func testReloadFeedbackShowsCountdownProgressBetweenReloads() {
        let start = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = ReloadFeedbackPresentation.resolve(
            interval: .tenSeconds,
            isInFlight: false,
            loadedAt: start.addingTimeInterval(-4),
            now: start.addingTimeInterval(4),
            cycleStartedAt: start
        )

        XCTAssertEqual(presentation.title, "Next reload in 6s")
        XCTAssertEqual(presentation.progress ?? -1, 0.4, accuracy: 0.0001)
        XCTAssertEqual(presentation.accessibilityValue, "Next reload in 6 seconds")
    }

    func testReloadFeedbackExplainsSuspendedAutoReload() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = ReloadFeedbackPresentation.resolve(
            interval: .fiveSeconds,
            isInFlight: false,
            loadedAt: now,
            now: now,
            cycleStartedAt: now,
            isSuspended: true
        )

        XCTAssertEqual(presentation.title, "Auto-reload paused")
        XCTAssertNil(presentation.progress)
        XCTAssertEqual(presentation.accessibilityValue, "Auto-reload paused; every 5s")
    }
}
