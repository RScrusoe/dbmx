@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

@MainActor
final class NativeShellPresentationTests: XCTestCase {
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

    func testPillShowsStaticLabelWithCountdownRingBetweenReloads() {
        let start = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = AutoReloadPillPresentation.resolve(
            interval: .tenSeconds,
            isInFlight: false,
            pauseReasons: [],
            now: start.addingTimeInterval(4),
            cycleStartedAt: start
        )

        // The words stay put while the ring advances: no rotating countdown.
        XCTAssertEqual(presentation.intervalLabel, "Every 10s")
        guard case let .scheduled(progress) = presentation.state else {
            return XCTFail("expected a scheduled state, got \(presentation.state)")
        }
        XCTAssertEqual(progress, 0.4, accuracy: 0.0001)
    }

    func testPillInFlightTakesPrecedenceOverPause() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = AutoReloadPillPresentation.resolve(
            interval: .tenSeconds,
            isInFlight: true,
            pauseReasons: [.appHidden],
            now: now
        )

        XCTAssertEqual(presentation.state, .reloading)
        XCTAssertEqual(presentation.intervalLabel, "Every 10s")
        XCTAssertEqual(presentation.accessibilityValue, "Reload in progress, every 10s")
    }

    func testPillWithoutCycleStartShowsEmptyRing() {
        let presentation = AutoReloadPillPresentation.resolve(
            interval: .fiveSeconds,
            isInFlight: false,
            pauseReasons: [],
            now: Date(timeIntervalSinceReferenceDate: 10_000)
        )

        XCTAssertEqual(presentation.state, .scheduled(progress: 0))
        XCTAssertEqual(presentation.accessibilityValue, "Every 5s, auto-reload on")
    }

    func testPillNamesFirstPauseReason() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = AutoReloadPillPresentation.resolve(
            interval: .fiveSeconds,
            isInFlight: false,
            pauseReasons: [.queryRunning, .appHidden],
            now: now,
            cycleStartedAt: now
        )

        XCTAssertEqual(presentation.state, .paused(reason: "query running"))
        XCTAssertEqual(presentation.accessibilityValue, "Auto-reload paused, query running")
    }

    func testPillExplainsDraftHold() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let presentation = AutoReloadPillPresentation.resolve(
            interval: .fiveSeconds,
            isInFlight: false,
            pauseReasons: [.unappliedFilters],
            now: now,
            cycleStartedAt: now
        )

        XCTAssertEqual(presentation.state, .paused(reason: "unapplied filter edits"))
    }

    func testPauseReasonsOrderActionableFirst() {
        let refresh = TableAutoRefresh(
            interval: .fiveSeconds,
            isCellEditorOpen: true,
            isQueryRunning: true,
            hasUnappliedFilterEdits: true,
            isWindowVisible: false
        )

        XCTAssertEqual(
            refresh.pauseReasons(),
            [.unappliedFilters, .queryRunning, .cellEditorOpen, .appHidden]
        )
        XCTAssertTrue(refresh.isSuspended)
    }

    func testBackgroundGraceHoldsThenPauses() {
        let now = Date(timeIntervalSinceReferenceDate: 10_000)
        let justBackgrounded = TableAutoRefresh(
            interval: .fiveSeconds,
            isWindowVisible: false,
            backgroundedSince: now
        )
        XCTAssertFalse(justBackgrounded.isBackgroundHeld(now: now))
        XCTAssertEqual(justBackgrounded.pauseReasons(now: now), [])
        XCTAssertFalse(justBackgrounded.isSuspended(now: now))

        let graceExpiredAt = now.addingTimeInterval(TableAutoRefresh.backgroundGraceInterval)
        XCTAssertTrue(justBackgrounded.isBackgroundHeld(now: graceExpiredAt))
        XCTAssertEqual(justBackgrounded.pauseReasons(now: graceExpiredAt), [.appHidden])
        XCTAssertTrue(justBackgrounded.isSuspended(now: graceExpiredAt))

        let unstamped = TableAutoRefresh(interval: .fiveSeconds, isWindowVisible: false)
        XCTAssertTrue(unstamped.isBackgroundHeld(now: now))
        XCTAssertTrue(unstamped.isSuspended)
    }
}
