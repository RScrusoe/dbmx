@testable import DBMSUI
import XCTest

/// Pins the single-owner Escape contract: one router, one resolution per
/// press, ordered strictly by visual stacking. These replace the ordering that
/// used to depend on which `NSEvent` monitor registered last.
final class EscapeRoutingTests: XCTestCase {
    private func state(presenting layer: EscapeLayer) -> EscapeLayerState {
        var snapshot = EscapeLayerState()
        snapshot.setPresented(layer, true)
        if layer == .tableSearch { snapshot.tableSearchText = "abc" }
        return snapshot
    }

    /// Argument order follows `EscapeLayer`'s declared stacking order, so a new
    /// layer shows up here as a compile-time reminder rather than a silent
    /// gap in coverage.
    private func state(
        alert: Bool = false,
        write: Bool = false,
        profileEditor: Bool = false,
        databaseChooser: Bool = false,
        palette: Bool = false,
        cellInspector: Bool = false,
        sqlCompletionPresented: Bool = false,
        gridFind: Bool = false,
        scratchpad: Bool = false,
        rowDetail: Bool = false,
        columnFilter: String = "",
        tableSearch: String = "",
        tableSearchFocused: Bool = false
    ) -> EscapeLayerState {
        EscapeLayerState(
            alertPresented: alert,
            writeConfirmationPresented: write,
            profileEditorPresented: profileEditor,
            databaseChooserPresented: databaseChooser,
            commandPalettePresented: palette,
            cellInspectorPresented: cellInspector,
            sqlCompletionPresented: sqlCompletionPresented,
            gridFindPresented: gridFind,
            scratchpadPresented: scratchpad,
            rowDetailPresented: rowDetail,
            rowDetailColumnFilter: columnFilter,
            tableSearchText: tableSearch,
            tableSearchFocused: tableSearchFocused
        )
    }

    // MARK: - The reported bug

    func testModalAbovePanelClosesModalFirstThenPanel() {
        // The regression this router exists for: cell inspector over the row
        // panel. First press must close only the modal.
        XCTAssertEqual(
            EscapeRouter.resolve(state(cellInspector: true, rowDetail: true)),
            .dismissCellInspector
        )
        // Second press, after the modal is gone, closes the panel.
        XCTAssertEqual(
            EscapeRouter.resolve(state(cellInspector: false, rowDetail: true)),
            .closeRowDetail
        )
    }

    func testEveryHandledPressIsConsumedSoItCannotExitFullScreen() {
        // AppKit's window default for an unhandled Escape is "exit full
        // screen". Any layer that can be dismissed must swallow the key.
        let dismissible: [EscapeLayerState] = [
            state(write: true),
            state(profileEditor: true),
            state(databaseChooser: true),
            state(palette: true),
            state(cellInspector: true),
            state(gridFind: true),
            state(scratchpad: true),
            state(rowDetail: true),
            state(tableSearch: "abc", tableSearchFocused: true)
        ]
        for snapshot in dismissible {
            XCTAssertTrue(
                EscapeRouter.resolve(snapshot).isHandled,
                "unconsumed Escape for \(snapshot) would fall through to AppKit"
            )
        }
    }

    func testEscapeIsUntouchedWhenNothingIsPresented() {
        XCTAssertEqual(EscapeRouter.resolve(state()), .none)
        XCTAssertFalse(EscapeRouter.resolve(state()).isHandled)
    }

    // MARK: - Stacking order

    func testEachLayerOutranksEveryLayerBelowIt() {
        // Ordering is the feature: whenever two layers are presented together,
        // the one declared higher wins. Checked against the declared order
        // rather than a hand-written table, so reordering the enum is the only
        // edit needed to change behavior.
        for upper in EscapeLayer.allCases {
            for lower in EscapeLayer.allCases where upper < lower {
                var combined = state()
                combined.setPresented(lower, true)
                combined.setPresented(upper, true)
                XCTAssertEqual(
                    EscapeRouter.resolve(combined),
                    EscapeRouter.resolve(state(presenting: upper)),
                    "\(upper) must outrank \(lower) regardless of \(lower) also being presented"
                )
            }
        }
    }

    func testEveryLayerResolvesToItsOwnDismissal() {
        // Guards the router against a layer that is silently unroutable, which
        // would leave Escape falling through to AppKit's window default.
        let expected: [EscapeLayer: EscapeAction] = [
            .writeConfirmation: .cancelWrite,
            .profileEditor: .dismissProfileEditor,
            .databaseChooser: .dismissDatabaseChooser,
            .commandPalette: .dismissCommandPalette,
            .cellInspector: .dismissCellInspector,
            .sqlCompletion: .dismissSQLCompletion,
            .gridFind: .closeGridFind,
            .scratchpad: .hideScratchpad,
            .rowDetail: .closeRowDetail,
            .tableSearch: .clearTableSearch
        ]
        XCTAssertEqual(Set(expected.keys), Set(EscapeLayer.allCases))
        for layer in EscapeLayer.allCases {
            XCTAssertEqual(
                EscapeRouter.resolve(state(presenting: layer)),
                expected[layer],
                "\(layer) must resolve to its own dismissal"
            )
        }
    }

    // MARK: - SQL suggestion panel

    func testEscapeDismissesSuggestionsInsteadOfAnInvisibleBrowsePanel() {
        // The reported bug: an open row panel from Browse mode survives a
        // switch into Query mode, so it outranked the suggestions and Escape
        // closed a panel the user could not see while the popup stayed put.
        var snapshot = state(rowDetail: true)
        snapshot.setPresented(.sqlCompletion, true)
        XCTAssertEqual(EscapeRouter.resolve(snapshot), .dismissSQLCompletion)

        // Once the suggestions are gone, the same Escape reaches the row panel.
        XCTAssertEqual(EscapeRouter.resolve(state(rowDetail: true)), .closeRowDetail)
    }

    func testSuggestionPanelOutranksTheScratchpadToo() {
        // The scratchpad is also a browse-mode overlay that stays presented
        // across a mode switch.
        var snapshot = state(scratchpad: true)
        snapshot.setPresented(.sqlCompletion, true)
        XCTAssertEqual(EscapeRouter.resolve(snapshot), .dismissSQLCompletion)
    }

    func testSuggestionsStillYieldToRealModals() {
        XCTAssertEqual(
            EscapeRouter.resolve(state(palette: true, sqlCompletionPresented: true)),
            .dismissCommandPalette
        )
        XCTAssertEqual(
            EscapeRouter.resolve(state(cellInspector: true, sqlCompletionPresented: true)),
            .dismissCellInspector
        )
    }

    func testSuggestionPanelDoesNotOwnArrows() {
        // Its own table view navigates the list; the router must not also
        // hand the arrows to the row panel underneath.
        var snapshot = state(rowDetail: true)
        snapshot.setPresented(.sqlCompletion, true)
        XCTAssertEqual(ArrowKeyRouter.resolve(snapshot), .none)
    }

    func testTopmostLayerIsIndependentOfDeclarationOrderInTheSnapshot() {
        // Guards against a future refactor reintroducing "whichever field is
        // checked first" behavior.
        XCTAssertEqual(EscapeRouter.topmostLayer(in: state(palette: true, rowDetail: true)), .commandPalette)
        XCTAssertEqual(EscapeRouter.topmostLayer(in: state(cellInspector: true, rowDetail: true)), .cellInspector)
        XCTAssertEqual(EscapeRouter.topmostLayer(in: state(gridFind: true, rowDetail: true)), .gridFind)
        XCTAssertNil(EscapeRouter.topmostLayer(in: state()))
    }

    func testWriteConfirmationOutranksCellInspectorThatRaisedIt() {
        XCTAssertEqual(
            EscapeRouter.resolve(state(write: true, cellInspector: true)),
            .cancelWrite
        )
    }

    // MARK: - Alerts stand down

    func testSystemDialogOwnsEscapeOverEverythingBehindIt() {
        // An NSAlert runs its own modal loop. Resolving here would close a
        // layer behind the alert and strand the alert.
        XCTAssertEqual(
            EscapeRouter.resolve(state(alert: true, cellInspector: true, rowDetail: true)),
            .none
        )
        XCTAssertEqual(
            EscapeRouter.resolve(state(alert: true, palette: true)),
            .none
        )
    }

    // MARK: - Per-layer two-stage rules

    func testRowPanelClearsColumnFilterBeforeClosing() {
        XCTAssertEqual(
            EscapeRouter.resolve(state(rowDetail: true, columnFilter: "email")),
            .clearRowDetailColumnFilter
        )
        XCTAssertEqual(
            EscapeRouter.resolve(state(rowDetail: true, columnFilter: "")),
            .closeRowDetail
        )
    }

    func testColumnFilterTextNeverStealsEscapeFromAModalAboveThePanel() {
        XCTAssertEqual(
            EscapeRouter.resolve(state(cellInspector: true, rowDetail: true, columnFilter: "email")),
            .dismissCellInspector
        )
    }

    func testTableSearchClearsTextBeforeHighlight() {
        XCTAssertEqual(
            EscapeRouter.resolve(state(tableSearch: "user", tableSearchFocused: true)),
            .clearTableSearch
        )
        XCTAssertEqual(
            EscapeRouter.resolve(state(tableSearch: "", tableSearchFocused: true)),
            .clearTableHighlight
        )
    }

    func testTableSearchIsInertWhileTheSidebarIsNotFocused() {
        // Text left over in the sidebar must not swallow Escape from the grid.
        XCTAssertEqual(EscapeRouter.resolve(state(tableSearch: "user")), .none)
    }

    // MARK: - Arrow ownership

    func testArrowsBelongToTheTopmostInteractiveLayerOnly() {
        XCTAssertEqual(ArrowKeyRouter.resolve(state(rowDetail: true)), .rowDetail)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(palette: true)), .commandPalette)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(palette: true, rowDetail: true)), .commandPalette)
    }

    func testPanelDoesNotStealArrowsFromAModalAboveIt() {
        // The cell editor's text view needs real arrow keys for caret
        // movement; the panel must not eat them.
        XCTAssertEqual(ArrowKeyRouter.resolve(state(cellInspector: true, rowDetail: true)), .none)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(profileEditor: true, rowDetail: true)), .none)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(write: true, rowDetail: true)), .none)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(alert: true, rowDetail: true)), .none)
    }

    func testArrowsAreNotOwnedByLayersThatNeedThemForTextEditing() {
        XCTAssertEqual(ArrowKeyRouter.resolve(state(gridFind: true, rowDetail: true)), .none)
        XCTAssertEqual(ArrowKeyRouter.resolve(state(rowDetail: true, tableSearchFocused: true)), .none)
    }

    func testNoPanelNoArrowOwnership() {
        XCTAssertEqual(ArrowKeyRouter.resolve(state()), .none)
    }
}
