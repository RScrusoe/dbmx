@testable import DBMSUI
import AppKit
import DBMSFFI
import SwiftUI
import XCTest

@MainActor
final class QuickConnectViewTests: XCTestCase {
    func testLandingPageRendersTilesInNativeHostingView() {
        let profile = ExplorerProfile(
            id: "cluster-a", name: "Production", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required, folder: "prod"
        )
        let destination = RecentQuickConnect(
            profileID: profile.id,
            databaseName: "tenant_a",
            tableName: "events"
        )
        let view = QuickConnectLandingView(
            destinations: [destination],
            profiles: [profile],
            isOpening: false,
            failureMessage: nil,
            onOpen: { _ in },
            onChooseDatabase: {},
            onAddConnection: {}
        )
        let hostingView = NSHostingView(rootView: view)
        hostingView.frame = NSRect(x: 0, y: 0, width: 760, height: 620)
        hostingView.layoutSubtreeIfNeeded()

        XCTAssertGreaterThan(hostingView.fittingSize.width, 0)
        XCTAssertGreaterThan(hostingView.fittingSize.height, 0)
    }

    func testTileHostingDoesNotOpenBeforeInteraction() {
        let profile = ExplorerProfile(
            id: "cluster-a", name: "Production", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let destination = RecentQuickConnect(
            profileID: profile.id,
            databaseName: "tenant_a",
            tableName: "events"
        )
        var openCount = 0
        let tile = QuickConnectTile(
            destination: destination,
            profile: profile,
            isDisabled: false,
            onOpen: { openCount += 1 }
        )
        let hostingView = NSHostingView(rootView: tile)
        hostingView.frame = NSRect(x: 0, y: 0, width: 320, height: 220)
        hostingView.layoutSubtreeIfNeeded()

        XCTAssertGreaterThan(hostingView.fittingSize.width, 0)
        XCTAssertGreaterThan(hostingView.fittingSize.height, 0)
        XCTAssertEqual(openCount, 0, "a tile must not open on first render; opening is a double-click/accessibility action")
    }

    func testTileInteractionHintDescribesOneCardAction() {
        XCTAssertEqual(
            QuickConnectTile.interactionHint,
            "Double-click anywhere on this card to open a fresh table view"
        )
    }
}
