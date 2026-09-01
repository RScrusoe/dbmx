@testable import DBMSUI
import DBMSFFI
import XCTest

final class ConnectionSidebarKeyboardTests: XCTestCase {
    private let profiles = [
        ExplorerProfile(
            id: "p-actions",
            name: "Actions",
            host: "localhost",
            port: 3306,
            username: "tester",
            accessMode: .readOnly,
            tlsMode: .preferred,
            folder: nil
        ),
        ExplorerProfile(
            id: "p-billing",
            name: "Billing",
            host: "localhost",
            port: 3306,
            username: "tester",
            accessMode: .readOnly,
            tlsMode: .preferred,
            folder: "Operations"
        ),
        ExplorerProfile(
            id: "p-catalog",
            name: "Catalog",
            host: "localhost",
            port: 3306,
            username: "tester",
            accessMode: .readOnly,
            tlsMode: .preferred,
            folder: "Operations"
        ),
        ExplorerProfile(
            id: "p-support",
            name: "Support",
            host: "localhost",
            port: 3306,
            username: "tester",
            accessMode: .readOnly,
            tlsMode: .preferred,
            folder: "Support"
        )
    ]

    func testKeyboardOrderMatchesConnectionSidebarSectionsAndSorting() {
        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.orderedProfiles(profiles).map(\.id),
            ["p-actions", "p-billing", "p-catalog", "p-support"]
        )
    }

    func testFirstArrowOnlyReturnsHighlightTarget() {
        let ordered = ConnectionSidebarKeyboardNavigation.orderedProfiles(profiles)

        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: ordered,
                direction: .down
            ),
            ordered.first?.id
        )
        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: ordered,
                direction: .up
            ),
            ordered.last?.id
        )
    }

    func testArrowMovementAdvancesAndClampsWithoutWrapping() {
        let ordered = ConnectionSidebarKeyboardNavigation.orderedProfiles(profiles)

        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: ordered[1].id,
                in: ordered,
                direction: .down
            ),
            ordered[2].id
        )
        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: ordered[0].id,
                in: ordered,
                direction: .up
            ),
            ordered[0].id
        )
        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: ordered[3].id,
                in: ordered,
                direction: .down
            ),
            ordered[3].id
        )
    }

    func testReturnResolvesOnlyTheHighlightedConnection() {
        XCTAssertEqual(
            ConnectionSidebarKeyboardNavigation.profile(withID: "p-catalog", in: profiles),
            profiles[2]
        )
        XCTAssertNil(ConnectionSidebarKeyboardNavigation.profile(withID: nil, in: profiles))
        XCTAssertNil(ConnectionSidebarKeyboardNavigation.profile(withID: "missing", in: profiles))
    }

    func testEmptyListHasNoArrowTargetOrReturnResult() {
        XCTAssertNil(
            ConnectionSidebarKeyboardNavigation.movedSelection(
                currentID: nil,
                in: [],
                direction: .down
            )
        )
        XCTAssertNil(ConnectionSidebarKeyboardNavigation.profile(withID: "missing", in: []))
    }
}
