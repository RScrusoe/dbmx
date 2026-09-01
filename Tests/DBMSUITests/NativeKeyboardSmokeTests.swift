@testable import DBMSUI
import AppKit
import DBMSFFI
import SwiftUI
import XCTest

/// These tests exercise the AppKit event boundary used by the SwiftUI shell.
/// The assertions deliberately observe view-model state: an arrow is allowed
/// to move a visual preview, but only Return (or a mouse gesture) may commit.
@MainActor
final class NativeKeyboardSmokeTests: XCTestCase {
    private let profile = ExplorerProfile(
        id: "profile-keyboard",
        name: "Keyboard test connection",
        host: "db.example.test",
        port: 3306,
        username: "reader",
        accessMode: .readOnly,
        tlsMode: .required
    )

    private lazy var database = ExplorerDatabase(profileID: profile.id, name: "tenant_keyboard")
    private lazy var secondDatabase = ExplorerDatabase(profileID: profile.id, name: "tenant_other")
    private lazy var table = ExplorerTable(database: database, name: "events")
    private lazy var secondTable = ExplorerTable(database: database, name: "users")

    func testDatabaseSearchDownThenReturnPreviewsBeforeCommitting() async throws {
        let client = NativeKeyboardSmokeClient(
            profiles: [profile],
            databases: [database, secondDatabase],
            tables: [table, secondTable]
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.activeContext.select(profile: profile, loadDatabaseCatalog: false)
        viewModel.startDatabaseSearch(refresh: false)

        var isPresented = true
        let chooser = DatabaseChooserView(
            viewModel: viewModel,
            isPresented: Binding(
                get: { isPresented },
                set: { isPresented = $0 }
            )
        )
        let (window, host) = makeWindow(chooser)
        defer { window.orderOut(nil) }
        try focus(accessibilityID: "database-search", in: host, window: window)

        try sendKey(.down, to: window)
        XCTAssertNil(viewModel.selectedDatabase, "Down should preview a database, not connect it")

        try sendKey(.return, to: window)
        XCTAssertEqual(viewModel.selectedDatabase, database)
        XCTAssertFalse(isPresented, "Return should commit and dismiss the chooser")
    }

    func testTableSearchDownThenReturnPreviewsBeforeOpening() async throws {
        let viewModel = try await makeTableViewModel()
        let (window, host) = makeWindow(NativeShellView(viewModel: viewModel))
        defer { window.orderOut(nil) }
        try focus(accessibilityID: "table-search", in: host, window: window)

        try sendKey(.down, to: window)
        XCTAssertNil(viewModel.selectedTable, "Down should preview a table, not open it")

        try sendKey(.return, to: window)
        XCTAssertEqual(viewModel.selectedTable, table)
    }

    func testConnectionListDownThenReturnPreviewsBeforeActivating() async throws {
        let client = NativeKeyboardSmokeClient(
            profiles: [profile],
            databases: [database],
            tables: [table]
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        let (window, host) = makeWindow(NativeShellView(viewModel: viewModel))
        defer { window.orderOut(nil) }
        try focus(accessibilityID: "connection-list", in: host, window: window)

        try sendKey(.down, to: window)
        XCTAssertNil(viewModel.selectedProfileID, "Down should preview a connection, not activate it")

        try sendKey(.return, to: window)
        XCTAssertEqual(viewModel.selectedProfileID, profile.id)
    }

    func testDatabasePrimaryActivationTargetConnectsImmediately() async throws {
        let client = NativeKeyboardSmokeClient(
            profiles: [profile],
            databases: [database, secondDatabase],
            tables: [table, secondTable]
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.activeContext.select(profile: profile, loadDatabaseCatalog: false)

        // Both Return and the full-row Button converge on this operation.
        viewModel.select(database: database)
        XCTAssertEqual(viewModel.selectedDatabase, database)
    }

    func testTablePrimaryActivationTargetOpensImmediately() async throws {
        let viewModel = try await makeTableViewModel()

        // Both Return and the full-row Button converge on this operation.
        viewModel.select(table: table)
        XCTAssertEqual(viewModel.selectedTable, table)
    }

    private func makeTableViewModel() async throws -> ExplorerViewModel {
        let client = NativeKeyboardSmokeClient(
            profiles: [profile],
            databases: [database],
            tables: [table, secondTable]
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.activeContext.select(profile: profile, loadDatabaseCatalog: false)
        viewModel.select(database: database)
        for _ in 0..<40 {
            if case .loaded = viewModel.tablesState { return viewModel }
            await Task.yield()
        }
        XCTFail("table catalog did not load for keyboard smoke test")
        return viewModel
    }

    private enum SmokeKey {
        case up
        case down
        case `return`

        var keyCode: UInt16 {
            switch self {
            case .up: 126
            case .down: 125
            case .return: 36
            }
        }

        var characters: String {
            switch self {
            case .up: "\u{F700}"
            case .down: "\u{F701}"
            case .return: "\r"
            }
        }
    }

    private func sendKey(_ key: SmokeKey, to window: NSWindow) throws {
        let event = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: window.windowNumber,
            context: nil,
            characters: key.characters,
            charactersIgnoringModifiers: key.characters,
            isARepeat: false,
            keyCode: key.keyCode
        ))
        window.sendEvent(event)
        pumpRunLoop()
    }

    private func makeWindow<Content: View>(_ rootView: Content) -> (NSWindow, NSHostingView<Content>) {
        let host = NSHostingView(rootView: rootView)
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
        host.autoresizingMask = [.width, .height]
        host.layoutSubtreeIfNeeded()
        pumpRunLoop()
        return (window, host)
    }

    private func focus(accessibilityID: String, in host: NSView, window: NSWindow) throws {
        guard let view = descendant(of: host, accessibilityID: accessibilityID)
            ?? semanticTarget(for: accessibilityID, in: host)
        else {
            print("Missing \(accessibilityID) in AppKit hierarchy:\n\(describe(host))")
            throw NSError(domain: "NativeKeyboardSmokeTests", code: 1)
        }
        let target = preferredFirstResponder(in: view)
        XCTAssertTrue(window.makeFirstResponder(target), "could not focus \(accessibilityID)")
        pumpRunLoop()
    }

    private func preferredFirstResponder(in view: NSView) -> NSView {
        if view is NSTextField || view is NSTableView { return view }
        for child in view.subviews.reversed() {
            let target = preferredFirstResponder(in: child)
            if target !== child || child is NSTextField || child is NSTableView {
                return target
            }
        }
        return view
    }

    private func descendant(of view: NSView, accessibilityID: String) -> NSView? {
        if view.accessibilityIdentifier() == accessibilityID { return view }
        for child in view.subviews {
            if let match = descendant(of: child, accessibilityID: accessibilityID) { return match }
        }
        return nil
    }

    private func semanticTarget(for accessibilityID: String, in view: NSView) -> NSView? {
        if accessibilityID == "connection-list", view is NSTableView { return view }
        if accessibilityID == "database-search",
           let field = view as? NSTextField,
           field.placeholderString == "Search databases" {
            return field
        }
        if accessibilityID == "table-search",
           let field = view as? NSTextField,
           field.placeholderString == "Filter tables" {
            return field
        }
        for child in view.subviews {
            if let match = semanticTarget(for: accessibilityID, in: child) { return match }
        }
        return nil
    }

    private func describe(_ view: NSView, depth: Int = 0) -> String {
        let prefix = String(repeating: " ", count: depth * 2)
        let role = view.accessibilityRole().map { " role=\($0)" } ?? ""
        let value = (view as? NSControl)?.stringValue ?? ""
        let placeholder = (view as? NSTextField)?.placeholderString ?? ""
        let editable = (view as? NSTextField)?.isEditable == true ? " editable" : ""
        let details = [
            value.isEmpty ? nil : "value=\(value)",
            placeholder.isEmpty ? nil : "placeholder=\(placeholder)",
            editable.isEmpty ? nil : editable
        ].compactMap { $0 }.joined(separator: " ")
        let detail = details.isEmpty ? "" : " \(details)"
        let line = "\(prefix)\(type(of: view))\(role)\(detail)"
        let children = view.subviews.map { describe($0, depth: depth + 1) }
        return ([line] + children).joined(separator: "\n")
    }

    private func pumpRunLoop() {
        for _ in 0..<4 {
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.01))
        }
    }
}

private struct NativeKeyboardSmokeClient: ExplorerClient {
    let profilesFixture: [ExplorerProfile]
    let databasesFixture: [ExplorerDatabase]
    let tablesFixture: [ExplorerTable]

    init(profiles: [ExplorerProfile], databases: [ExplorerDatabase], tables: [ExplorerTable]) {
        profilesFixture = profiles
        databasesFixture = databases
        tablesFixture = tables
    }

    func profiles() async throws -> [ExplorerProfile] { profilesFixture }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { profilesFixture[0] }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}

    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: databasesFixture.filter { $0.profileID == profileID }, hasMore: false)
    }

    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        .init(items: databasesFixture.filter { $0.profileID == profileID }, hasMore: false)
    }

    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        .init(items: tablesFixture.filter { $0.database == database }, hasMore: false)
    }

    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        databasesFixture.first { $0.profileID == profileID && $0.name == database }
    }

    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: tablesFixture.filter { $0.database == database }, hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }
}
