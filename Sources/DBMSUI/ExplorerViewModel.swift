import Combine
import AppKit
import DBMSDomain
import DBMSFFI
import Foundation
import OSLog

public enum ExplorerLoadState<Value: Equatable>: Equatable {
    case idle
    case loading
    case loaded(Value)
    case empty
    case failed(String)
}

/// A previewed grid write awaiting explicit confirmation. Each statement is
/// expected to affect exactly one row; the engine rolls back otherwise.
public struct PendingWriteConfirmation: Identifiable, Equatable {
    public enum Action: Equatable {
        case cellUpdate(row: Int, column: Int, newValue: String?)
        case rowDelete(IndexSet)
    }

    public let id = UUID()
    public let title: String
    public let table: ExplorerTable
    public let contextID: UUID
    public let statements: [String]
    public let action: Action

    public var expectedRowsSummary: String {
        switch action {
        case .cellUpdate:
            "Targets exactly 1 row by its primary key."
        case .rowDelete:
            "Runs in one transaction; each statement must delete exactly 1 row or everything is rolled back."
        }
    }
}

public enum ExplorerActionState: Equatable {
    case idle
    case working
    case needsConfirmation(estimatedRowCount: UInt64)
    case succeeded(String)
    case failed(String)
}

public enum ExplorerQuickConnectState: Equatable {
    case idle
    case opening
    case failed(String)
}

public enum ExplorerConnectionStatus: String, Equatable, Sendable {
    case connected
    case disconnected
}

/// One process-lifetime investigation context. Contexts deliberately share an
/// ExplorerClient, while the Rust engine keys retained table snapshots by this
/// context's ID so each tab owns independent browse state.
@MainActor
public final class ExplorerContextViewModel: ObservableObject, Identifiable {
    public let id: UUID
    @Published public private(set) var selectedProfileID: String?
    @Published public var databaseSearchText = ""
    @Published public var tableSearchText = "" {
        didSet { filteredTablesCache = nil }
    }
    @Published public private(set) var databasesState: ExplorerLoadState<[ExplorerDatabase]> = .idle
    @Published public private(set) var databaseCatalogHasMore = false
    @Published public private(set) var recentDatabases: [ExplorerDatabase] = []
    @Published public private(set) var selectedDatabase: ExplorerDatabase?
    @Published public private(set) var tablesState: ExplorerLoadState<[ExplorerTable]> = .idle {
        didSet { filteredTablesCache = nil }
    }
    @Published public private(set) var tableCatalogHasMore = false
    @Published public private(set) var selectedTable: ExplorerTable?
    @Published public private(set) var connectionStatus: ExplorerConnectionStatus = .disconnected

    private let client: any ExplorerClient
    private var profiles: [ExplorerProfile] = []
    private var databaseSearchTask: Task<Void, Never>?
    private var tableListTask: Task<Void, Never>?
    /// Identity of the un-forced load `tableListTask` is running, so duplicate
    /// requests from row/chooser/sheet paths join it instead of restarting it.
    private var tableListInFlightDatabase: ExplorerDatabase?
    private var databaseSearchInFlight: DatabaseSearchKey?
    private var recentDatabasesTask: Task<Void, Never>?
    private var autoSelectDefaultDatabase = true

    init(id: UUID = UUID(), client: any ExplorerClient) {
        self.id = id
        self.client = client
    }

    deinit {
        databaseSearchTask?.cancel()
        tableListTask?.cancel()
        recentDatabasesTask?.cancel()
    }

    func updateProfiles(_ profiles: [ExplorerProfile]) {
        self.profiles = profiles
    }

    func cancelAllTasks() {
        databaseSearchTask?.cancel()
        tableListTask?.cancel()
        recentDatabasesTask?.cancel()
    }

    /// Seeds a new tab from the current connection/database without copying a
    /// selected table, page, filter, or sort investigation.
    func cloneContext(profileID: String?, database: ExplorerDatabase?) {
        resetSelection()
        autoSelectDefaultDatabase = true
        selectedProfileID = profileID
        guard let database, database.profileID == profileID else {
            if profileID != nil { startDatabaseSearch(refresh: false) }
            return
        }
        selectedDatabase = database
        databasesState = .loaded([database])
        loadTables(in: database, refresh: false)
    }

    /// Prepares a genuinely blank tab. Connection and database selection are
    /// separate, explicit navigation steps.
    func prepareBlankContext() {
        resetSelection()
        autoSelectDefaultDatabase = false
    }

    func select(
        profile: ExplorerProfile,
        force: Bool = false,
        loadDatabaseCatalog: Bool = true
    ) {
        guard force || selectedProfileID != profile.id else { return }
        cancelAllTasks()
        selectedProfileID = profile.id
        connectionStatus = .disconnected
        autoSelectDefaultDatabase = false
        databaseSearchText = ""
        tableSearchText = ""
        selectedDatabase = nil
        selectedTable = nil
        databasesState = .idle
        tablesState = .idle
        databaseCatalogHasMore = false
        tableCatalogHasMore = false
        recentDatabases = []
        loadRecentDatabases(profileID: profile.id)
        if loadDatabaseCatalog {
            startDatabaseSearch(refresh: false)
        }
    }

    func resetSelection() {
        cancelAllTasks()
        selectedProfileID = nil
        connectionStatus = .disconnected
        databaseSearchText = ""
        tableSearchText = ""
        selectedDatabase = nil
        selectedTable = nil
        databasesState = .idle
        databaseCatalogHasMore = false
        recentDatabases = []
        tablesState = .idle
        tableCatalogHasMore = false
    }

    private struct DatabaseSearchKey: Equatable {
        let profileID: String
        let query: String
    }

    public func startDatabaseSearch(refresh: Bool, debounce: Bool = false) {
        if !refresh,
           !debounce,
           let inFlight = databaseSearchInFlight,
           inFlight == DatabaseSearchKey(profileID: selectedProfileID ?? "", query: databaseSearchText),
           let task = databaseSearchTask,
           !task.isCancelled,
           databasesState == .loading
        {
            return
        }
        databaseSearchTask?.cancel()
        databaseSearchInFlight = nil
        guard let profileID = selectedProfileID else {
            databasesState = .idle
            databaseCatalogHasMore = false
            return
        }
        let query = databaseSearchText
        // A warm catalog is already a complete bounded snapshot in process
        // memory. Apply its local filter synchronously so opening the chooser
        // never flashes a loading state or waits for Task scheduling merely to
        // redisplay data we already own. Refresh deliberately bypasses this.
        if !refresh, let cached = client.cachedDatabases(profileID: profileID, query: query) {
            databaseCatalogHasMore = cached.hasMore
            databasesState = cached.items.isEmpty ? .empty : .loaded(cached.items)
            return
        }
        // Publish loading before creating the task. The profile row, chooser
        // presentation, and sheet appearance can all request the initial
        // catalog in the same main-actor turn; this state prevents those
        // paths from starting duplicate network calls.
        databasesState = .loading
        let searchKey = DatabaseSearchKey(profileID: profileID, query: query)
        databaseSearchInFlight = searchKey
        databaseSearchTask = Task { [weak self, client] in
            defer {
                if let self, self.databaseSearchInFlight == searchKey { self.databaseSearchInFlight = nil }
            }
            if debounce {
                do { try await Task.sleep(nanoseconds: 180_000_000) } catch { return }
            }
            guard let self else { return }
            do {
                let catalog = try await client.searchDatabases(profileID: profileID, query: query, refresh: refresh)
                guard !Task.isCancelled, self.selectedProfileID == profileID, self.databaseSearchText == query else { return }
                self.connectionStatus = .connected
                var databases = catalog.items
                self.databaseCatalogHasMore = catalog.hasMore
                if
                    query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                    self.selectedDatabase == nil,
                    let defaultDatabase = self.profiles.first(where: { $0.id == profileID })?.defaultDatabase,
                    !databases.contains(where: { $0.name == defaultDatabase }),
                    let resolved = try await client.resolveDatabase(profileID: profileID, database: defaultDatabase)
                {
                    guard !Task.isCancelled, self.selectedProfileID == profileID, self.databaseSearchText == query else { return }
                    databases.insert(resolved, at: 0)
                }
                self.databasesState = databases.isEmpty ? .empty : .loaded(databases)
                if
                    query.isEmpty,
                    self.autoSelectDefaultDatabase,
                    self.selectedDatabase == nil,
                    let defaultDatabase = self.profiles.first(where: { $0.id == profileID })?.defaultDatabase,
                    let matchingDatabase = databases.first(where: { $0.name == defaultDatabase })
                {
                    self.select(database: matchingDatabase)
                }
            } catch {
                guard !Task.isCancelled, self.selectedProfileID == profileID, self.databaseSearchText == query else { return }
                self.databaseCatalogHasMore = false
                self.connectionStatus = .disconnected
                self.databasesState = .failed(self.message(for: error))
            }
        }
    }

    public func select(database: ExplorerDatabase) {
        guard selectedDatabase != database else { return }
        tableListTask?.cancel()
        selectedDatabase = database
        selectedTable = nil
        autoSelectDefaultDatabase = true
        tableSearchText = ""
        tablesState = .idle
        tableCatalogHasMore = false
        loadTables(in: database, refresh: false)
        recordRecentSelection(database)
    }

    func recordRecentSelection(_ database: ExplorerDatabase) {
        promoteRecentDatabase(database)
        Task { [client] in
            try? await client.recordRecentDatabase(profileID: database.profileID, database: database.name)
        }
    }

    private func loadRecentDatabases(profileID: String) {
        recentDatabasesTask?.cancel()
        recentDatabasesTask = Task { [weak self, client] in
            let names = (try? await client.recentDatabases(profileID: profileID)) ?? []
            guard let self, !Task.isCancelled, self.selectedProfileID == profileID else { return }
            self.recentDatabases = Array(names.prefix(5)).map { ExplorerDatabase(profileID: profileID, name: $0) }
        }
    }

    private func promoteRecentDatabase(_ database: ExplorerDatabase) {
        recentDatabases.removeAll { $0 == database }
        recentDatabases.insert(database, at: 0)
        if recentDatabases.count > 5 { recentDatabases.removeLast(recentDatabases.count - 5) }
    }

    public func loadTables(in database: ExplorerDatabase, refresh: Bool) {
        if !refresh,
           tableListInFlightDatabase == database,
           let task = tableListTask,
           !task.isCancelled
        {
            return
        }
        tableListTask?.cancel()
        tableListInFlightDatabase = refresh ? nil : database
        tableListTask = Task { [weak self, client] in
            guard let self else { return }
            defer {
                if self.tableListInFlightDatabase == database { self.tableListInFlightDatabase = nil }
            }
            if self.tablesState != .loading { self.tablesState = .loading }
            do {
                let catalog = try await client.tables(in: database, refresh: refresh)
                guard !Task.isCancelled, self.selectedDatabase == database else { return }
                if refresh { self.connectionStatus = .connected }
                self.tableCatalogHasMore = catalog.hasMore
                self.tablesState = catalog.items.isEmpty ? .empty : .loaded(catalog.items)
            } catch {
                guard !Task.isCancelled, self.selectedDatabase == database else { return }
                self.tableCatalogHasMore = false
                self.connectionStatus = .disconnected
                self.tablesState = .failed(self.message(for: error))
            }
        }
    }

    public func retryCurrentLoad() {
        if let database = selectedDatabase {
            loadTables(in: database, refresh: false)
        } else {
            startDatabaseSearch(refresh: false)
        }
    }

    func rememberSelectedTable(_ table: ExplorerTable?) {
        selectedTable = table
    }

    /// Waits for the in-flight database catalog load, if any. Used by session
    /// restoration after it has already kicked off the load.
    func waitForDatabaseCatalog() async {
        await databaseSearchTask?.value
    }

    /// Waits for the in-flight table catalog load, if any.
    func waitForTableCatalog() async {
        await tableListTask?.value
    }

    /// Selects a restored database by name once its catalog has loaded.
    /// Returns false when the database no longer exists on the server.
    func selectDatabase(named name: String) -> Bool {
        guard case let .loaded(databases) = databasesState,
              let database = databases.first(where: { $0.name == name })
        else { return false }
        select(database: database)
        return true
    }

    /// Looks up a table by name in the loaded catalog without selecting it.
    func loadedTable(named name: String) -> ExplorerTable? {
        guard case let .loaded(tables) = tablesState else { return nil }
        return tables.first(where: { $0.name == name })
    }

    /// Remembers a restored table by name once its catalog has loaded.
    func selectTable(named name: String) -> ExplorerTable? {
        guard let table = loadedTable(named: name) else { return nil }
        rememberSelectedTable(table)
        return table
    }

    func markConnected() {
        connectionStatus = .connected
    }

    func markDisconnected() {
        connectionStatus = .disconnected
    }

    /// Cached result of `CatalogSearch.filter` over the loaded catalog. The
    /// shell reads this property several times per body evaluation, so it is
    /// recomputed only when the catalog or the search text actually changes.
    private var filteredTablesCache: [ExplorerTable]?

    public var filteredTables: [ExplorerTable] {
        if let filteredTablesCache { return filteredTablesCache }
        let filtered: [ExplorerTable]
        if case let .loaded(tables) = tablesState {
            filtered = CatalogSearch.filter(tables, name: \.name, query: tableSearchText)
        } else {
            filtered = []
        }
        filteredTablesCache = filtered
        return filtered
    }

    public func title(profiles: [ExplorerProfile]) -> String {
        let profile = selectedProfileID.flatMap { id in profiles.first(where: { $0.id == id }) }
        if let database = selectedDatabase, let profile {
            if let table = selectedTable {
                return "\(profile.name) · \(database.name) › \(table.name)"
            }
            return "\(profile.name) · \(database.name)"
        }
        if let database = selectedDatabase { return database.name }
        if let profile { return "\(profile.name) · Choose database" }
        return "New Tab"
    }

    private func message(for error: Error) -> String {
        guard let error = error as? ExplorerClientError else { return "The operation could not be completed." }
        return error.errorDescription ?? "The operation could not be completed."
    }
}

/// Global profile/editor state plus a bounded set of independent process-only
/// investigation contexts. Tab navigation identity is persisted as one
/// bounded JSON setting behind a debounce (see `SavedSession`); row pages,
/// filters, and sort stay process-only.
public struct ExplorerFilterRow: Identifiable, Sendable, Equatable {
    public let id: UUID
    public var isEnabled: Bool
    public var column: String
    public var `operator`: ExplorerTableFilterOperator
    public var value: String
    public var secondValue: String

    /// Row identity ignoring the focus/selection UUID, so reinstalls of
    /// identical rows can keep the existing editors (and keyboard focus).
    struct ContentKey: Equatable {
        let isEnabled: Bool
        let column: String
        let `operator`: ExplorerTableFilterOperator
        let value: String
        let secondValue: String
    }

    var contentKey: ContentKey {
        ContentKey(
            isEnabled: isEnabled,
            column: column,
            operator: self.operator,
            value: value,
            secondValue: secondValue
        )
    }

    public init(
        id: UUID = UUID(),
        isEnabled: Bool = false,
        column: String = "",
        operator: ExplorerTableFilterOperator = .contains,
        value: String = "",
        secondValue: String = ""
    ) {
        self.id = id
        self.isEnabled = isEnabled
        self.column = column
        self.`operator` = `operator`
        self.value = value
        self.secondValue = secondValue
    }
}

@MainActor
public final class ExplorerViewModel: ObservableObject {
    public static let defaultPageSize: ExplorerBrowsePageSize = .twentyFive
    public nonisolated static let maximumContextCount = 8

    @Published public private(set) var profiles: [ExplorerProfile] = []
    @Published public private(set) var profilesState: ExplorerLoadState<[ExplorerProfile]> = .idle
    @Published public private(set) var contexts: [ExplorerContextViewModel]
    @Published public private(set) var activeContextID: UUID
    @Published public private(set) var selectedTable: ExplorerTable?
    @Published public private(set) var tableState: ExplorerLoadState<ExplorerTableSnapshot> = .idle {
        didSet {
            guard case let .loaded(snapshot) = tableState else {
                loadedColumnTypes = [:]
                return
            }
            loadedColumnTypes = Dictionary(
                snapshot.columns.map { ($0.name, $0.type) },
                uniquingKeysWith: { first, _ in first }
            )
        }
    }
    @Published public private(set) var rowCountState: ExplorerRowCountState = .unavailable
    @Published public private(set) var tableOverviewState: ExplorerLoadState<ExplorerTableOverview> = .idle
    @Published public private(set) var browsePageSize: ExplorerBrowsePageSize = defaultPageSize
    @Published public private(set) var sortColumn = ""
    @Published public private(set) var sortDirection: ExplorerTableSortDirection = .ascending
    @Published public private(set) var sortScope: ExplorerTableSortScope = .database
    /// Server-order cells of the installed page while a current-page sort is
    /// active. Restores the original order on Clear without a refetch.
    private var localSortOriginalCells: [[ExplorerTableCell]]?
    public var isLocalSortActive: Bool { sortScope == .currentPage && !sortColumn.isEmpty }
    @Published public private(set) var filterRows: [ExplorerFilterRow] = []
    /// The row the user most recently interacted with. The filter bar uses
    /// this as both its visual selection and the focus target for its value
    /// editor, so adding or editing a row never leaves the user guessing
    /// which filter is active.
    @Published public private(set) var selectedFilterRowID: UUID?
    @Published public private(set) var filterValidationMessage: String?
    /// True while a refresh/filter/sort/paging request re-reads a table whose
    /// page is already displayed. The shell keeps the old grid visible and
    /// overlays progress instead of blanking the workspace.
    @Published public private(set) var isTableRefreshInFlight = false
    /// Start of the current full-pane table load, if one is running. The shell
    /// uses it to show elapsed time and the slow-load escape past the delay in
    /// `slowLoadEscapeDelay`. Nil while a refresh keeps the old page visible.
    @Published public private(set) var tableLoadStartedAt: Date?
    /// Failure message from a load that targeted an already-displayed page.
    /// The retained data stays installed; the shell shows a dismissible banner.
    @Published public private(set) var retainedDataError: String?
    @Published public var isProfileEditorPresented = false
    @Published public var profileDraft = ExplorerProfileDraft()
    @Published public private(set) var profileActionState: ExplorerActionState = .idle
    @Published public private(set) var completeTableExportState: ExplorerActionState = .idle
    @Published public private(set) var cellEditState: ExplorerActionState = .idle
    /// Exact SQL awaiting the user's Confirm/Cancel before any grid write.
    @Published public private(set) var pendingWriteConfirmation: PendingWriteConfirmation?
    @Published public private(set) var scratchpad = InvestigationScratchpad()
    @Published public var isScratchpadPresented = false
    /// Visual-only diff between the previous and current page when the last
    /// swap reused the identical browse request. Nil means "no highlighting".
    @Published public private(set) var snapshotDiff: SnapshotDiff?
    @Published public private(set) var autoRefresh = TableAutoRefresh() {
        didSet {
            // Suspension flags (window visibility, editor/query state, draft
            // filters) only gate a tick. They must not tear down and recreate
            // the repeating timer; changing cadence is the only event that
            // needs a new schedule.
            guard oldValue.interval != autoRefresh.interval else { return }
            syncAutoRefreshTimer()
        }
    }
    /// Increments only when an automatic tick actually starts an explicit
    /// refresh. The shell uses this as a lightweight animation trigger so a
    /// suspended tick is never presented as a completed reload.
    @Published public private(set) var autoRefreshReloadCount = 0
    /// Start of the current interval countdown. This is presentation state,
    /// not a second timer: the scheduler remains the source of truth for when
    /// a refresh starts, while the shell's timeline renders the remaining time.
    @Published public private(set) var autoRefreshCycleStartedAt: Date?
    @Published public var isWindowVisible = true {
        didSet {
            // Backgrounding stamps the grace window (ticks keep firing for 5
            // minutes); foregrounding clears it. Redundant assignments publish
            // via @Published but must not churn autoRefresh.
            if isWindowVisible {
                guard !autoRefresh.isWindowVisible || autoRefresh.backgroundedSince != nil else { return }
                setAutoRefresh {
                    $0.isWindowVisible = true
                    $0.backgroundedSince = nil
                }
            } else {
                guard autoRefresh.isWindowVisible else { return }
                setAutoRefresh {
                    $0.isWindowVisible = false
                    $0.backgroundedSince = .now
                }
                requestUsageCleanupIfIdle()
            }
        }
    }
    @Published public var isCellEditorPresentedForAutoRefresh = false {
        didSet {
            guard autoRefresh.isCellEditorOpen != isCellEditorPresentedForAutoRefresh else { return }
            setAutoRefresh { $0.isCellEditorOpen = self.isCellEditorPresentedForAutoRefresh }
        }
    }

    private let client: any ExplorerClient
    private static let logger = Logger(subsystem: "dev.mydbms.prototype", category: "navigation")
    private var activeContextSubscription: AnyCancellable?
    private var pageTask: Task<Void, Never>?
    /// Guards the refresh strip's minimum visible duration. Every explicit
    /// refresh raises the strip synchronously and bumps this; the delayed
    /// clear below only lands when its generation is still current, so a
    /// superseding refresh keeps the strip up instead of flickering it.
    private var refreshStripGeneration = 0
    private var refreshStripShownAt: Date?
    /// Minimum time the strip stays visible so fast pages still animate
    /// feedback instead of flashing for a single runloop.
    static let refreshStripMinimumDuration: TimeInterval = 0.35
    private var overviewTask: Task<Void, Never>?
    /// Pending same-named table reopen after a database switch. Any other browse
    /// change cancels it so a stale reopen never overrides a newer choice.
    private var tableReopenTask: Task<Void, Never>?
    private var overviewInFlightTable: ExplorerTable?
    private var preferenceWriteTask: Task<Void, Never>?
    /// Armed by explicit Apply/Clear/sort actions. Lands only when the kicked-off
    /// load installs successfully within `durablePreferenceSaveThreshold`.
    /// Cancelled, failed, timed-out, slower, and cache-hit loads never write,
    /// so one bad Apply cannot poison every future open.
    private var pendingPreferenceSave = false
    /// Slow loads at or above this duration never overwrite the saved
    /// preference. Internal test seam; production value is F-075's 5 seconds.
    var durablePreferenceSaveThreshold: TimeInterval = 5
    /// Slow-load escape appears in the loading pane past this delay.
    static let slowLoadEscapeDelay: TimeInterval = 3
    /// Kickoff time of the latest page load, for gating the pending save.
    private var lastBrowseStartedAt: Date?
    /// One-shot true-copy request for ⌘D duplicate; bypasses the preference
    /// read once, then clears. A stale entry for another table is dropped.
    private var pendingDuplicateRequest: (table: ExplorerTable, request: ExplorerTableBrowseRequest)?
    /// One-shot bypass for "Open without saved filters". Skips the retained
    /// probe, the session restore, and the preference read for one fresh load.
    private var pendingBypassPreferenceTable: ExplorerTable?
    /// Deferred durable visit recording (recents, quick/visited tables). Set
    /// when a table becomes visible; consumed when its page installs so no
    /// quality-of-life write shares the query's time.
    private var pendingDurableVisit: ExplorerTable?
    private var queryTask: Task<Void, Never>?
    private var completeTableExportTask: Task<Void, Never>?
    private var pendingLargeTableExport: PendingCompleteTableExport?
    private var cellUpdateGeneration = 0
    private var activeFilters: [ExplorerTableFilter] = []
    private var lastBrowseAttempt: BrowseAttempt?
    /// Name → type for the installed snapshot's columns, so per-column
    /// timestamp resolution avoids rescanning the column list every body eval.
    private var loadedColumnTypes: [String: String] = [:]
    /// Same registry for the latest executed query. Consulted only when the
    /// browse page knows no such column, so query results get timestamp
    /// plans without ever disturbing browse resolution.
    private var queryColumnTypes: [String: String] = [:]
    private var previousPageForDiff: (table: ExplorerTable, request: ExplorerTableBrowseRequest, snapshot: ExplorerTableSnapshot)?
    /// Bumped whenever a new page installs or highlighting is discarded. A
    /// detached diff task checks it at apply time because `Task.isCancelled`
    /// is never true inside `Task.detached`; without this, a slow diff from
    /// an older page could repaint the newer one.
    private var snapshotDiffGeneration = 0
    /// Recently displayed pages keyed by tab and table, so a revisit can reuse
    /// the UI's own snapshot when the engine probe confirms it is current.
    /// Bounded by an LRU cap: entries whose Rust counterpart was evicted can
    /// never hit again, so the least recently used are dropped first.
    private struct RetainedSnapshotKey: Hashable {
        let contextID: UUID
        let table: ExplorerTable
    }

    private var retainedSnapshots: [RetainedSnapshotKey: (request: ExplorerTableBrowseRequest, snapshot: ExplorerTableSnapshot)] = [:]
    private var retainedSnapshotRecency: [RetainedSnapshotKey] = []
    static let maximumRetainedSnapshots = 32

    private func retainSnapshot(table: ExplorerTable, request: ExplorerTableBrowseRequest, snapshot: ExplorerTableSnapshot) {
        let key = RetainedSnapshotKey(contextID: activeContextID, table: table)
        retainedSnapshots[key] = (request, snapshot)
        touchRetainedSnapshot(table)
    }

    private func touchRetainedSnapshot(_ table: ExplorerTable) {
        let key = RetainedSnapshotKey(contextID: activeContextID, table: table)
        retainedSnapshotRecency.removeAll { $0 == key }
        retainedSnapshotRecency.insert(key, at: 0)
        while retainedSnapshotRecency.count > Self.maximumRetainedSnapshots {
            let evicted = retainedSnapshotRecency.removeLast()
            retainedSnapshots.removeValue(forKey: evicted)
        }
    }

    private func dropRetainedSnapshots(where isDead: (ExplorerTable) -> Bool) {
        let deadKeys = retainedSnapshots.keys.filter { isDead($0.table) }
        guard !deadKeys.isEmpty else { return }
        for key in deadKeys {
            retainedSnapshots.removeValue(forKey: key)
        }
        retainedSnapshotRecency.removeAll { deadKeys.contains($0) }
    }
    private let autoRefreshScheduler: any AutoRefreshScheduler
    private var autoRefreshTimer: AutoRefreshTimerHandle?
    /// Auto-refresh interval per table, holding only the tables that actually
    /// had one armed. A table revisits with the cadence the user set on it
    /// instead of inheriting whichever table was displayed last.
    private var autoRefreshIntervals: [ExplorerTable: AutoRefreshInterval] = [:]
    /// Identity of the table whose auto-refresh interval is in force. Only the
    /// table it belongs to may change the cadence; switching tables restores
    /// that table's own interval instead of inheriting the previous one.
    private var autoRefreshIntervalTable: ExplorerTable?
    /// Invalidates a callback that was already queued when an interval was
    /// replaced or switched off. Task cancellation alone cannot prevent such
    /// a callback from reaching the main actor.
    private var autoRefreshGeneration = 0
    @Published public private(set) var tableNavigationHistory = TableNavigationHistory()
    @Published public private(set) var quickConnects: [RecentQuickConnect] = []
    @Published public private(set) var quickConnectState: ExplorerQuickConnectState = .idle
    /// Global durable LRU of visited tables (profile/database/table triples,
    /// newest first) behind the palette's Recent Tables route.
    @Published public private(set) var recentVisitedTables: [RecentVisitedTable] = []
    /// Per-profile, per-database MRU of table names. Names resolve against the
    /// loaded catalog for display; stale names simply disappear until pruned.
    @Published public private(set) var recentTableNames: [RecentTablesKey: [String]] = [:]
    private var recentTablesSaveTask: Task<Void, Never>?
    private var quickConnectSaveTask: Task<Void, Never>?
    private var recentVisitedSaveTask: Task<Void, Never>?
    private var lastTableLocation: TableHistoryEntry?
    private var isNavigatingTableHistory = false
    private var sessionSaveTask: Task<Void, Never>?
    private var lastPersistedSession: SavedSession?
    private var lastPersistedRecentTables: RecentTablesSnapshot?
    private var isRestoringSession = false
    static let sessionSaveDebounceNanoseconds: UInt64 = 400_000_000
    /// Once-per-launch coordinator for the idle-only usage-retention pass.
    private let usageCleanup = UsageCleanupCoordinator()

    private struct BrowseAttempt: Equatable {
        let table: ExplorerTable
        let request: ExplorerTableBrowseRequest
        let refresh: Bool
    }

    private struct PendingCompleteTableExport {
        let table: ExplorerTable
        let format: CompleteTableExportFormat
        let destination: URL
    }

    public init(client: any ExplorerClient) {
        self.autoRefreshScheduler = TaskAutoRefreshScheduler()
        self.client = client
        let context = ExplorerContextViewModel(client: client)
        contexts = [context]
        activeContextID = context.id
        selectedTable = nil
        observeActiveContext()
        startUsageCleanup()
    }

    /// Test seam for driving timer ticks without wall-clock sleeps. The
    /// production initializer above always uses the real scheduler.
    init(
        client: any ExplorerClient,
        autoRefreshScheduler: any AutoRefreshScheduler
    ) {
        self.autoRefreshScheduler = autoRefreshScheduler
        self.client = client
        let context = ExplorerContextViewModel(client: client)
        contexts = [context]
        activeContextID = context.id
        selectedTable = nil
        observeActiveContext()
        startUsageCleanup()
    }

    deinit {
        pageTask?.cancel()
        overviewTask?.cancel()
        queryTask?.cancel()
        completeTableExportTask?.cancel()
        recentTablesSaveTask?.cancel()
        quickConnectSaveTask?.cancel()
        recentVisitedSaveTask?.cancel()
        autoRefreshTimer?.cancel()
        rowDetailResolutionTask?.cancel()
        let coordinator = usageCleanup
        Task { await coordinator.invalidate() }
    }

    /// True while no page fetch, refresh strip, or query is running. Gates
    /// the idle-only usage cleanup so it never contends with user-visible work.
    private func isUsageCleanupIdle() -> Bool {
        !isTableLoadInFlight && !autoRefresh.isQueryRunning
    }

    /// Arms the once-per-launch idle cleanup: 30 s after launch when idle,
    /// or on the next backgrounding while idle. Spawns only a sleeping task;
    /// nothing here touches disk or the network.
    private func startUsageCleanup() {
        let coordinator = usageCleanup
        Task { [client] in
            await coordinator.scheduleIdleCleanup(
                isIdle: { [weak self] in await self?.isUsageCleanupIdle() ?? false },
                cleanup: { [client] in
                    guard let result = try? await client.cleanupUsageEvents() else { return }
                    logUsageCleanup(result)
                }
            )
        }
    }

    /// Offers the idle cleanup an early trigger when the app backgrounds.
    /// The coordinator still enforces once-per-launch and idle gating.
    private func requestUsageCleanupIfIdle() {
        let coordinator = usageCleanup
        Task { [client] in
            await coordinator.requestCleanupIfIdle(
                isIdle: { [weak self] in await self?.isUsageCleanupIdle() ?? false },
                cleanup: { [client] in
                    guard let result = try? await client.cleanupUsageEvents() else { return }
                    logUsageCleanup(result)
                }
            )
        }
    }

    public var activeContext: ExplorerContextViewModel {
        contexts.first(where: { $0.id == activeContextID }) ?? contexts[0]
    }

    public var canAddContext: Bool { contexts.count < Self.maximumContextCount }

    /// Quick-connect tiles are global across tabs and profiles, but a deleted
    /// profile is never shown as an actionable destination.
    public var availableQuickConnects: [RecentQuickConnect] {
        let profileIDs = Set(profiles.map(\.id))
        return quickConnects.filter { profileIDs.contains($0.profileID) }
    }

    public var quickConnectFailureMessage: String? {
        guard case let .failed(message) = quickConnectState else { return nil }
        return message
    }

    public var existingFolderNames: [String] {
        Set(profiles.compactMap { profile in
            let value = profile.folder?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return value.isEmpty ? nil : value
        }).sorted { $0.localizedStandardCompare($1) == .orderedAscending }
    }

    public func addContext() {
        guard canAddContext else { return }
        let context = ExplorerContextViewModel(client: client)
        context.updateProfiles(profiles)
        context.prepareBlankContext()
        contexts.append(context)
        activeContextID = context.id
        resetActiveBrowse()
        observeActiveContext()
        Self.logger.notice("tab_create count=\(self.contexts.count, privacy: .public)")
    }

    /// Opens a recent destination in the active blank context. The route uses
    /// the same profile/database selection semantics as the sidebar, resolves
    /// names outside the bounded catalog when needed, and intentionally starts
    /// a fresh table browse with default filters and sort.
    public func openQuickConnect(_ destination: RecentQuickConnect) async {
        quickConnectState = .opening
        guard let profile = profiles.first(where: { $0.id == destination.profileID }) else {
            quickConnectState = .failed("That connection is no longer available.")
            return
        }

        resetActiveBrowse()
        activeContext.rememberSelectedTable(nil)

        if selectedProfileID != profile.id {
            select(profile: profile)
            await activeContext.waitForDatabaseCatalog()
        }

        let database: ExplorerDatabase?
        if case let .loaded(databases) = activeContext.databasesState,
           let catalogMatch = databases.first(where: { $0.name == destination.databaseName }) {
            database = catalogMatch
        } else {
            database = try? await client.resolveDatabase(
                profileID: destination.profileID,
                database: destination.databaseName
            )
        }

        guard let database else {
            quickConnectState = .failed("The database \(destination.databaseName) could not be found.")
            return
        }

        select(database: database)
        let destinationContext = activeContext
        resetActiveBrowse()
        destinationContext.rememberSelectedTable(nil)
        destinationContext.loadTables(in: database, refresh: false)
        await destinationContext.waitForTableCatalog()

        var table = destinationContext.selectTable(named: destination.tableName)
        if table == nil {
            destinationContext.loadTables(in: database, refresh: true)
            await destinationContext.waitForTableCatalog()
            table = destinationContext.selectTable(named: destination.tableName)
        }

        guard let table else {
            quickConnectState = .failed("The table \(destination.tableName) could not be found in \(destination.databaseName).")
            return
        }

        select(table: table)
        quickConnectState = .idle
    }

    public func dismissQuickConnectError() {
        if case .failed = quickConnectState { quickConnectState = .idle }
    }

    public var canDuplicateContext: Bool {
        canAddContext && selectedProfileID != nil && selectedDatabase != nil
    }

    public func closeActiveTab() {
        closeContext(activeContextID)
    }

    /// Duplicates only the visible navigation target. Browse controls, page,
    /// filter, sort, and scroll state are intentionally reset; the new tab has
    /// a distinct Rust session-cache namespace.
    public func duplicateActiveContext() {
        guard
            canDuplicateContext,
            let profileID = selectedProfileID,
            let database = selectedDatabase
        else { return }
        let table = selectedTable
        // F-075 true copy: the duplicate carries the source tab's exact
        // applied request (filters, database sort, page size) into the new
        // session namespace — even when slow. The escape UI stays available.
        let sourceRequest = browseRequest(offset: 0)
        let context = ExplorerContextViewModel(client: client)
        context.updateProfiles(profiles)
        context.cloneContext(profileID: profileID, database: database)
        context.rememberSelectedTable(table)
        contexts.append(context)
        activeContextID = context.id
        resetActiveBrowse()
        observeActiveContext()
        if let table {
            pendingDuplicateRequest = (table, sourceRequest)
            // The copied view is wanted state: remember it when it loads fast.
            pendingPreferenceSave = true
        }
        context.recordRecentSelection(database)
        restoreActiveTable()
        Self.logger.notice("tab_duplicate count=\(self.contexts.count, privacy: .public) has_table=\(table != nil, privacy: .public)")
    }

    /// Opens one table in a fresh tab scoped to its own profile and database,
    /// leaving every existing tab's investigation untouched. When the workspace
    /// is already at the bounded tab count this falls back to an ordinary
    /// in-place selection so ⌘-click never silently does nothing.
    public func openTable(inNewTab table: ExplorerTable) {
        guard canAddContext else {
            select(table: table)
            return
        }
        let database = table.database
        let context = ExplorerContextViewModel(client: client)
        context.updateProfiles(profiles)
        context.cloneContext(profileID: database.profileID, database: database)
        context.rememberSelectedTable(table)
        contexts.append(context)
        activeContextID = context.id
        resetActiveBrowse()
        observeActiveContext()
        context.recordRecentSelection(database)
        restoreActiveTable()
        Self.logger.notice("tab_open_table count=\(self.contexts.count, privacy: .public) has_table=true")
    }

    public func activateContext(_ id: UUID) {
        guard id != activeContextID, contexts.contains(where: { $0.id == id }) else { return }
        // Fast tab switch: the destination tab's retained page, browse
        // controls, and row count are all restored synchronously from the
        // UI-owned caches, so the grid paints the right table in the same
        // runloop without passing through `.idle`/`.loading`. The old path
        // went through `resetActiveBrowse` (which published `selectedTable =
        // nil` plus a full browse-controls reset) and then re-published the
        // destination values, doubling every body evaluation and flashing
        // stale selection through the new tab's grid for one frame.
        pageTask?.cancel()
        overviewTask?.cancel()
        cellUpdateGeneration &+= 1
        if cellEditState != .idle { cellEditState = .idle }
        refreshStripGeneration &+= 1
        refreshStripShownAt = nil
        if isTableRefreshInFlight { isTableRefreshInFlight = false }
        if retainedDataError != nil { retainedDataError = nil }
        clearTableLoadTimer()
        resetRowDetailState()
        if tableOverviewState != .idle { tableOverviewState = .idle }
        lastBrowseAttempt = nil
        activeContextID = id
        observeActiveContext()
        guard let table = activeContext.selectedTable, table.database == activeContext.selectedDatabase else {
            if selectedTable != nil {
                selectedTable = nil
                disarmAutoRefreshInterval()
            }
            if tableState != .idle { tableState = .idle }
            invalidateRowCount()
            return
        }
        if selectedTable != table {
            restoreAutoRefreshInterval(for: table)
            selectedTable = table
        }
        noteVisibleTableChange(to: table)
        loadTableSession(table: table)
    }

    /// Activates a tab by its visible left-to-right position. Keyboard
    /// commands use this stable snapshot of tab order rather than trying to
    /// synthesize a tab identifier in the app command layer.
    public func activateContext(at index: Int) {
        guard contexts.indices.contains(index) else { return }
        activateContext(contexts[index].id)
    }

    public var canCycleContexts: Bool { contexts.count > 1 }

    public func activateNextContext() {
        guard canCycleContexts, let index = contexts.firstIndex(where: { $0.id == activeContextID }) else { return }
        activateContext(contexts[(index + 1) % contexts.count].id)
    }

    public func activatePreviousContext() {
        guard canCycleContexts, let index = contexts.firstIndex(where: { $0.id == activeContextID }) else { return }
        activateContext(contexts[(index - 1 + contexts.count) % contexts.count].id)
    }

    /// Moves one tab relative to another without changing the active tab or
    /// any context-owned investigation state. A tab dragged from the left is
    /// placed after its destination; a tab dragged from the right is placed
    /// before it, matching the natural left-to-right movement of the strip.
    @discardableResult
    public func moveContext(sourceID: UUID, relativeTo destinationID: UUID) -> Bool {
        guard
            sourceID != destinationID,
            let sourceIndex = contexts.firstIndex(where: { $0.id == sourceID }),
            let destinationIndex = contexts.firstIndex(where: { $0.id == destinationID })
        else { return false }

        let insertionOffset = sourceIndex < destinationIndex
            ? destinationIndex + 1
            : destinationIndex
        contexts.move(fromOffsets: IndexSet(integer: sourceIndex), toOffset: insertionOffset)
        scheduleSessionSave()
        Self.logger.notice("tab_reorder count=\(self.contexts.count, privacy: .public)")
        return true
    }

    // MARK: Back/forward table navigation

    public var canGoToPreviousTable: Bool { tableNavigationHistory.canGoBack }
    public var canGoToNextTable: Bool { tableNavigationHistory.canGoForward }

    /// Moves one step back through visited table views. Restores the
    /// destination's retained session snapshot; never re-applies filters or
    /// re-runs a query. No-op at the oldest entry.
    public func goToPreviousTable() {
        navigateTableHistory(direction: .backward)
    }

    /// Mirror of `goToPreviousTable` one step forward. No-op at the newest
    /// entry.
    public func goToNextTable() {
        navigateTableHistory(direction: .forward)
    }

    private enum TableHistoryDirection {
        case backward
        case forward
    }

    private func navigateTableHistory(direction: TableHistoryDirection) {
        guard !isNavigatingTableHistory else { return }
        let current = lastTableLocation
        let destination: TableHistoryEntry?
        if direction == .backward {
            destination = tableNavigationHistory.stepBack(current: current) {
                self.isReachableTableHistoryDestination($0)
            }
        } else {
            destination = tableNavigationHistory.stepForward(current: current) {
                self.isReachableTableHistoryDestination($0)
            }
        }
        guard let destination else { return }
        performTableHistoryJump(to: destination)
    }

    private func isReachableTableHistoryDestination(_ entry: TableHistoryEntry) -> Bool {
        guard let context = contexts.first(where: { $0.id == entry.contextID }) else { return false }
        return context.selectedDatabase == entry.table.database
    }

    private func performTableHistoryJump(to destination: TableHistoryEntry) {
        isNavigatingTableHistory = true
        defer { isNavigatingTableHistory = false }
        if destination.contextID != activeContextID {
            activateContext(destination.contextID)
        }
        if activeContext.selectedTable != destination.table {
            select(table: destination.table)
        }
    }

    /// Single choke point for "a table became the visible browse view". Records
    /// history transitions between different tables and keeps the last-viewed
    /// location fresh for whichever tab showed it.
    private func noteVisibleTableChange(to table: ExplorerTable) {
        if !isRestoringSession {
            // Durable visit recording waits for the page install (see
            // `consumePendingDurableVisit`) so no quality-of-life write shares
            // the query's time. History stays synchronous for back/forward.
            pendingDurableVisit = table
        }
        let entry = TableHistoryEntry(contextID: activeContextID, table: table)
        if !isNavigatingTableHistory {
            tableNavigationHistory.recordVisit(entry, comingFrom: lastTableLocation)
        }
        lastTableLocation = entry
    }

    public func closeContext(_ id: UUID) {
        guard let index = contexts.firstIndex(where: { $0.id == id }) else { return }
        let wasActive = activeContextID == id
        let closedProfileID = contexts[index].selectedProfileID
        contexts[index].cancelAllTasks()
        let sessionID = id.uuidString
        Task { [client] in
            try? await client.clearTableSession(sessionID: sessionID)
        }
        contexts.remove(at: index)
        if let closedProfileID {
            // The closed tab's Rust session is gone; its retained UI pages can
            // never probe current again.
            dropRetainedSnapshots { $0.database.profileID == closedProfileID }
        }
        if contexts.isEmpty {
            let replacement = ExplorerContextViewModel(client: client)
            replacement.updateProfiles(profiles)
            contexts = [replacement]
            activeContextID = replacement.id
        } else if wasActive {
            activeContextID = contexts[min(index, contexts.count - 1)].id
        }
        if wasActive { resetActiveBrowse() }
        observeActiveContext()
        tableNavigationHistory.pruneContexts(notIn: Set(contexts.map(\.id)))
        if wasActive { restoreActiveTable() }
        scheduleSessionSave()
        Self.logger.notice("tab_close count=\(self.contexts.count, privacy: .public)")
    }

    public func loadProfiles() async {
        profilesState = .loading
        do {
            let loaded = try await client.profiles().sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
            profiles = loaded
            profilesState = loaded.isEmpty ? .empty : .loaded(loaded)
            for context in contexts {
                context.updateProfiles(loaded)
                if let profileID = context.selectedProfileID, !loaded.contains(where: { $0.id == profileID }) {
                    if context.id == activeContextID { resetActiveBrowse() }
                    context.resetSelection()
                }
            }
        } catch {
            profilesState = .failed(message(for: error))
        }
    }

    public func startNewProfile() { profileDraft = ExplorerProfileDraft(); profileActionState = .idle; isProfileEditorPresented = true }
    public func edit(profile: ExplorerProfile) { profileDraft = ExplorerProfileDraft(profile: profile); profileActionState = .idle; isProfileEditorPresented = true }

    public func importSequelAce(from url: URL) async {
        profileActionState = .working
        do {
            let drafts = try SequelAceImporter.drafts(from: url)
            for draft in drafts {
                _ = try await client.save(profile: draft)
            }
            await loadProfiles()
            profileActionState = .succeeded("Imported \(drafts.count) connections.")
        } catch {
            profileActionState = .failed(message(for: error))
        }
    }

    public func saveProfile() async {
        guard let validationMessage = profileDraft.validationMessage else {
            profileActionState = .working
            let editedProfileID = profileDraft.id
            do {
                let profile = try await client.save(profile: profileDraft)
                profileActionState = .succeeded("Saved \(profile.name).")
                isProfileEditorPresented = false
                await loadProfiles()
                if let editedProfileID {
                    if activeContext.selectedProfileID == editedProfileID { resetActiveBrowse() }
                    for context in contexts where context.selectedProfileID == editedProfileID {
                        context.select(profile: profile, force: true)
                    }
                } else {
                    activeContext.select(profile: profile, force: true)
                }
            } catch { profileActionState = .failed(message(for: error)) }
            return
        }
        profileActionState = .failed(validationMessage)
    }

    public func testProfile() async {
        guard let validationMessage = profileDraft.validationMessage else {
            profileActionState = .working
            do { try await client.test(profile: profileDraft); profileActionState = .succeeded("Connection succeeded.") }
            catch { profileActionState = .failed(message(for: error)) }
            return
        }
        profileActionState = .failed(validationMessage)
    }

    public func delete(profile: ExplorerProfile) async {
        profileActionState = .working
        do {
            try await client.delete(profileID: profile.id)
            if activeContext.selectedProfileID == profile.id { resetActiveBrowse() }
            dropRetainedSnapshots { $0.database.profileID == profile.id }
            for context in contexts where context.selectedProfileID == profile.id { context.resetSelection() }
            recentTableNames = recentTableNames.filter { $0.key.profileID != profile.id }
            scheduleRecentTablesSave()
            quickConnects.removeAll { $0.profileID == profile.id }
            recentVisitedTables.removeAll { $0.profileID == profile.id }
            await loadProfiles()
            profileActionState = .succeeded("Deleted \(profile.name).")
        } catch { profileActionState = .failed(message(for: error)) }
    }

    // Active-context compatibility surface used by the existing native shell.
    public var selectedProfileID: String? { activeContext.selectedProfileID }
    public var isCellEditingAllowed: Bool {
        profiles.first(where: { $0.id == selectedProfileID })?.accessMode == .readWrite
    }
    public var databaseSearchText: String {
        get { activeContext.databaseSearchText }
        set { activeContext.databaseSearchText = newValue }
    }
    public var tableSearchText: String {
        get { activeContext.tableSearchText }
        set { activeContext.tableSearchText = newValue }
    }
    public var databasesState: ExplorerLoadState<[ExplorerDatabase]> { activeContext.databasesState }
    public var databaseCatalogHasMore: Bool { activeContext.databaseCatalogHasMore }
    public var recentDatabases: [ExplorerDatabase] { activeContext.recentDatabases }
    public var selectedDatabase: ExplorerDatabase? { activeContext.selectedDatabase }
    public var connectionStatus: ExplorerConnectionStatus { activeContext.connectionStatus }
    public var tablesState: ExplorerLoadState<[ExplorerTable]> { activeContext.tablesState }
    public var tableCatalogHasMore: Bool { activeContext.tableCatalogHasMore }
    public var loadedSnapshot: ExplorerTableSnapshot? {
        guard case let .loaded(snapshot) = tableState else { return nil }
        return snapshot
    }
    public var filteredTables: [ExplorerTable] { activeContext.filteredTables }
    public var activeBrowseRequest: ExplorerTableBrowseRequest { browseRequest(offset: loadedSnapshot?.offset ?? 0) }
    public var currentViewBrowseRequest: ExplorerTableBrowseRequest? {
        guard let snapshot = loadedSnapshot else { return nil }
        guard let displayed = previousPageForDiff,
              displayed.table == snapshot.table,
              displayed.snapshot.offset == snapshot.offset else {
            return activeBrowseRequest
        }
        return displayed.request
    }
    public var filterColumn: String { filterRows.first?.column ?? "" }
    public var filterOperator: ExplorerTableFilterOperator { filterRows.first?.operator ?? .contains }
    public var filterValue: String { filterRows.first?.value ?? "" }

    public func select(profile: ExplorerProfile) {
        let previousProfileID = activeContext.selectedProfileID
        resetActiveBrowse()
        activeContext.select(profile: profile)
        if let previousProfileID, previousProfileID != profile.id {
            dropRetainedSnapshots { $0.database.profileID == previousProfileID }
        }
        scheduleSessionSave()
    }
    public func clearActiveContextSelection() {
        let previousProfileID = activeContext.selectedProfileID
        resetActiveBrowse()
        activeContext.resetSelection()
        if let previousProfileID {
            dropRetainedSnapshots { $0.database.profileID == previousProfileID }
        }
        scheduleSessionSave()
    }
    public func startDatabaseSearch(refresh: Bool, debounce: Bool = false) { activeContext.startDatabaseSearch(refresh: refresh, debounce: debounce) }
    public func reloadDatabases() {
        Self.logger.notice("database_catalog_refresh")
        activeContext.startDatabaseSearch(refresh: true)
    }
    public func select(database: ExplorerDatabase) {
        // Every tab is an independent context: selecting a database always
        // loads it in the current tab, even when another tab already shows
        // the same database. A second view of the same cluster/database is a
        // normal debugging need (diff two tables side by side, keep a stable
        // reference while drilling elsewhere); use ⌘D to duplicate instead
        // when the table and session should carry over.
        let outgoingTableName = selectedTable?.name
        resetActiveBrowse()
        let previousDatabase = activeContext.selectedDatabase
        activeContext.select(database: database)
        if let previousDatabase, previousDatabase != database {
            dropRetainedSnapshots { $0.database == previousDatabase }
        }
        scheduleSessionSave()
        Self.logger.notice("context_stage database_selected")
        if let outgoingTableName,
           let previousDatabase,
           previousDatabase != database,
           previousDatabase.profileID == database.profileID
        {
            reopenTable(named: outgoingTableName, in: database)
        }
    }

    /// Reopens the outgoing table in a sibling database of the same cluster when
    /// that database has a table with the same name. The new catalog may still be
    /// loading, so the lookup waits for it. `select(table:)` is the normal open
    /// path, so the table opens as if it were picked from the sidebar, with no
    /// outgoing filters or sort carried over.
    private func reopenTable(named tableName: String, in database: ExplorerDatabase) {
        let context = activeContext
        tableReopenTask?.cancel()
        tableReopenTask = Task { [weak self] in
            await context.waitForTableCatalog()
            guard let self,
                  !Task.isCancelled,
                  self.activeContextID == context.id,
                  context.selectedDatabase == database,
                  let table = context.loadedTable(named: tableName)
            else { return }
            self.select(table: table)
        }
    }
    public func loadTables(in database: ExplorerDatabase, refresh: Bool) {
        if refresh { Self.logger.notice("table_catalog_refresh") }
        activeContext.loadTables(in: database, refresh: refresh)
    }
    public func select(table: ExplorerTable) {
        guard selectedDatabase == nil || table.database == selectedDatabase else { return }
        // An explicit pick wins over a reopen still waiting on its catalog.
        tableReopenTask?.cancel()
        if selectedTable != table {
            resetBrowseControls()
            // Before the assignment, so the outgoing table's cadence is dropped
            // rather than inherited, and the incoming table's own is installed.
            restoreAutoRefreshInterval(for: table)
        }
        selectedTable = table
        tableOverviewState = .idle
        activeContext.rememberSelectedTable(table)
        noteVisibleTableChange(to: table)
        scheduleSessionSave()
        loadTableSession(table: table)
    }

    // MARK: Recent tables

    public static let maximumRecentTablesPerDatabase = 3

    /// The active database's recent tables resolved against the loaded
    /// catalog, most recent first. Names missing from the catalog are skipped.
    public var recentTables: [ExplorerTable] {
        guard
            let profileID = selectedProfileID,
            let database = selectedDatabase,
            case let .loaded(tables) = tablesState,
            let names = recentTableNames[RecentTablesKey(profileID: profileID, databaseName: database.name)]
        else { return [] }
        return names.compactMap { name in tables.first(where: { $0.name == name }) }
    }

    private func recordRecentTable(_ table: ExplorerTable) {
        guard let profileID = selectedProfileID else { return }
        let key = RecentTablesKey(profileID: profileID, databaseName: table.database.name)
        var names = recentTableNames[key] ?? []
        if case let .loaded(tables) = tablesState {
            names = names.filter { name in tables.contains(where: { $0.name == name }) }
        }
        names.removeAll { $0 == table.name }
        names.insert(table.name, at: 0)
        if names.count > Self.maximumRecentTablesPerDatabase {
            names.removeLast(names.count - Self.maximumRecentTablesPerDatabase)
        }
        // Deferred callers run on every install; skip the publish and the
        // debounced write when nothing changed.
        guard recentTableNames[key] != names else { return }
        recentTableNames[key] = names
        scheduleRecentTablesSave()
    }

    public func loadRecentTables() async {
        guard let json = try? await client.readAppSetting(key: AppSettingKey.recentTables),
              let stored = RecentTablesSnapshot.decode(json)
        else { return }
        recentTableNames = Dictionary(
            uniqueKeysWithValues: stored.entries.map { entry in
                (RecentTablesKey(profileID: entry.profileID, databaseName: entry.databaseName), entry.tableNames)
            }
        )
    }

    /// Loads the global, bounded quick-connect MRU from the Rust-owned state
    /// store. The list is deliberately independent of the active tab.
    public func loadQuickConnects() async {
        guard let stored = try? await client.recentQuickConnects() else { return }
        let loaded = stored.map {
            RecentQuickConnect(
                profileID: $0.profileID,
                databaseName: $0.databaseName,
                tableName: $0.tableName
            )
        }
        let snapshot = RecentQuickConnectSnapshot(entries: loaded)
        quickConnects = snapshot.entries
    }

    private func recordRecentQuickConnect(_ table: ExplorerTable) {
        let destination = RecentQuickConnect(
            profileID: table.database.profileID,
            databaseName: table.database.name,
            tableName: table.name
        )
        var snapshot = RecentQuickConnectSnapshot(entries: quickConnects)
        snapshot.promote(destination)
        guard snapshot.entries != quickConnects else { return }
        quickConnects = snapshot.entries
        let previous = quickConnectSaveTask
        quickConnectSaveTask = Task { [client] in
            _ = await previous?.result
            try? await client.recordRecentQuickConnect(
                profileID: destination.profileID,
                database: destination.databaseName,
                table: destination.tableName
            )
        }
    }

    /// Loads the global, bounded visited-table LRU from the Rust-owned state
    /// store. The list is deliberately independent of the active tab.
    public func loadRecentVisitedTables() async {
        guard let stored = try? await client.recentVisitedTables() else { return }
        recentVisitedTables = RecentVisitedTableSnapshot(entries: stored.map(RecentVisitedTable.init)).entries
    }

    /// Entries whose connection profile no longer exists are never shown as
    /// actionable destinations.
    public var availableRecentVisitedTables: [RecentVisitedTable] {
        let profileIDs = Set(profiles.map(\.id))
        return recentVisitedTables.filter { profileIDs.contains($0.profileID) }
    }

    /// Records a visited table off the table-open path: the in-memory LRU
    /// updates synchronously while the durable write chains behind earlier
    /// writes in a fire-and-forget task, so recording can never slow down
    /// opening the table. A lost write is acceptable by design.
    private func recordRecentVisitedTable(_ table: ExplorerTable) {
        let destination = RecentVisitedTable(
            profileID: table.database.profileID,
            databaseName: table.database.name,
            tableName: table.name
        )
        var snapshot = RecentVisitedTableSnapshot(entries: recentVisitedTables)
        snapshot.promote(destination)
        guard snapshot.entries != recentVisitedTables else { return }
        recentVisitedTables = snapshot.entries
        let previous = recentVisitedSaveTask
        recentVisitedSaveTask = Task { [client] in
            _ = await previous?.result
            try? await client.recordRecentVisitedTable(
                profileID: destination.profileID,
                database: destination.databaseName,
                table: destination.tableName
            )
        }
    }

    private func scheduleRecentTablesSave() {
        recentTablesSaveTask?.cancel()
        recentTablesSaveTask = Task { [weak self, client] in
            try? await Task.sleep(nanoseconds: 400_000_000)
            guard !Task.isCancelled, let self else { return }
            let snapshot = RecentTablesSnapshot(
                entries: self.recentTableNames.map { key, names in
                    RecentTablesEntry(profileID: key.profileID, databaseName: key.databaseName, tableNames: names)
                }
            )
            guard snapshot != self.lastPersistedRecentTables else { return }
            self.lastPersistedRecentTables = snapshot
            guard let json = snapshot.encodedJSON() else { return }
            try? await client.writeAppSetting(key: AppSettingKey.recentTables, value: json)
        }
    }

    /// Loads bounded table metadata separately from the paginated row page.
    /// The overview never changes the active browse filters, sort, page, or
    /// row selection.
    public func loadTableOverview(force: Bool = true) {
        guard let table = selectedTable else {
            tableOverviewState = .idle
            return
        }
        if !force,
           overviewInFlightTable == table,
           let task = overviewTask,
           !task.isCancelled,
           tableOverviewState == .loading
        {
            return
        }
        overviewTask?.cancel()
        overviewInFlightTable = table
        if tableOverviewState != .loading { tableOverviewState = .loading }
        overviewTask = Task { [weak self, client] in
            guard let self else { return }
            defer {
                if self.overviewInFlightTable == table { self.overviewInFlightTable = nil }
            }
            do {
                let overview = try await client.overview(table: table)
                guard !Task.isCancelled, self.selectedTable == table else { return }
                self.tableOverviewState = .loaded(overview)
            } catch {
                guard !Task.isCancelled, self.selectedTable == table else { return }
                self.tableOverviewState = .failed(self.message(for: error))
            }
        }
    }

    /// Loads the server's exact bounded CREATE TABLE/VIEW definition for a
    /// context-menu action without changing the active browse workspace.
    public func createTableSQL(for table: ExplorerTable) async throws -> String {
        try await client.createTableSQL(table: table)
    }

    public func currentViewSQL() async throws -> String? {
        guard let snapshot = loadedSnapshot, let request = currentViewBrowseRequest else { return nil }
        return try await client.browseSQL(table: snapshot.table, request: request, columns: snapshot.columns)
    }

    // MARK: Query tab

    /// The last SQL text submitted for execution. The editor owns the live
    /// text; the view model keeps only what it needs to supersede stale runs.
    @Published public private(set) var runningQuerySQL: String?
    @Published public private(set) var queryState: ExplorerLoadState<ExplorerTableSnapshot> = .idle {
        didSet {
            // Mirror the browse page's column-type registry so timestamp
            // plans, header menus, and the inspector resolve query columns
            // the same way they resolve browse columns.
            guard case let .loaded(snapshot) = queryState else {
                queryColumnTypes = [:]
                return
            }
            queryColumnTypes = Dictionary(
                snapshot.columns.map { ($0.name, $0.type) },
                uniquingKeysWith: { first, _ in first }
            )
        }
    }

    private var queryGeneration = 0

    public var canRunQuery: Bool { selectedProfileID != nil && selectedDatabase != nil }

    /// Executes one bounded read query against the active database. A newer
    /// run supersedes an older in-flight one; browse state is untouched.
    public func runQuery(sql: String, rowLimit: Int) {
        runQueryStatements([sql], displaySQL: sql, rowLimit: rowLimit)
    }

    /// Executes every non-empty, semicolon-delimited read statement in order.
    /// The existing bounded query boundary is reused for each statement; the
    /// final statement's result is what the single result grid displays.
    public func runQueryFile(sql: String, rowLimit: Int) {
        let statements = SQLStatementSplitter.statements(in: sql).map(\.text)
        guard !statements.isEmpty else { return }
        runQueryStatements(statements, displaySQL: sql, rowLimit: rowLimit)
    }

    private func runQueryStatements(_ statements: [String], displaySQL: String, rowLimit: Int) {
        guard let database = selectedDatabase, canRunQuery else { return }
        queryTask?.cancel()
        queryGeneration &+= 1
        let generation = queryGeneration
        runningQuerySQL = displaySQL
        queryState = .loading
        let profileID = selectedProfileID ?? ""
        setAutoRefresh { $0.isQueryRunning = true }
        queryTask = Task { [weak self, client] in
            guard let self else { return }
            do {
                var snapshot: ExplorerTableSnapshot?
                for statement in statements {
                    guard !Task.isCancelled else { return }
                    snapshot = try await client.executeQuery(
                        profileID: profileID,
                        database: database.name,
                        sql: statement,
                        rowLimit: rowLimit
                    )
                }
                guard !Task.isCancelled, generation == self.queryGeneration else { return }
                self.setAutoRefresh { $0.isQueryRunning = false }
                guard let snapshot else {
                    self.queryState = .empty
                    return
                }
                self.queryState = snapshot.cells.isEmpty ? .empty : .loaded(snapshot)
            } catch {
                guard !Task.isCancelled, generation == self.queryGeneration else { return }
                self.setAutoRefresh { $0.isQueryRunning = false }
                self.queryState = .failed(self.queryFailureMessage(for: error, profileID: profileID))
            }
        }
    }

    /// Fetches schema-aware suggestions for the editor. Thin passthrough so
    /// fixture clients and tests can intercept it.
    public func completions(
        profileID: String,
        database: String,
        sql: String,
        caretUTF8Offset: Int,
        activeTable: String? = nil
    ) async throws -> [ExplorerSQLCompletion] {
        try await client.completeSQL(
            profileID: profileID,
            database: database,
            sql: sql,
            caret: caretUTF8Offset,
            activeTable: activeTable
        )
    }

    public func cancelQuery() {
        queryTask?.cancel()
        setAutoRefresh { $0.isQueryRunning = false }
        if case .loading = queryState { queryState = .idle }
    }

    /// Validation failures from the query path are always statement-shape
    /// rejections, so they get access-mode-specific guidance instead of the
    /// generic FFI text. Everything else maps through the shared helper.
    private func queryFailureMessage(for error: Error, profileID: String) -> String {
        if case .validation = error as? ExplorerClientError {
            let readOnly = profiles.first(where: { $0.id == profileID })?.accessMode != .readWrite
            if readOnly {
                return "This connection is read-only. Only one read statement (SELECT, WITH, SHOW, DESCRIBE, or EXPLAIN — including EXPLAIN ANALYZE) can run here."
            }
            return "Only one statement can run at a time, and USE is not allowed here — the database comes from the active tab."
        }
        return message(for: error)
    }

    /// True while a browse page is being fetched, either as the initial
    /// full-pane load or as a refresh keeping the previous page visible.
    public var isTableLoadInFlight: Bool {
        if case .loading = tableState { return true }
        return isTableRefreshInFlight
    }

    /// Abandons the in-flight browse fetch. A refresh keeps the displayed
    /// page; an initial load with nothing to show lands on a retryable
    /// cancelled state. A late response is dropped by the existing
    /// `Task.isCancelled` guards, so it can never overwrite this.
    public func cancelTableLoad() {
        pageTask?.cancel()
        pageTask = nil
        rowCountTask?.cancel()
        cancelExactRowCount()
        refreshStripGeneration &+= 1
        refreshStripShownAt = nil
        isTableRefreshInFlight = false
        clearTableLoadTimer()
        // A cancelled load never earns its armed preference save, and a table
        // that never displayed drops its deferred visit recording.
        pendingPreferenceSave = false
        if pendingDurableVisit == selectedTable { pendingDurableVisit = nil }
        if case .loading = tableState {
            tableState = .failed("Query cancelled.")
        }
    }

    /// Abandons the in-flight overview fetch. An initial load returns to
    /// idle so the Overview pane offers its explicit load action again.
    public func cancelTableOverview() {
        overviewTask?.cancel()
        overviewTask = nil
        if case .loading = tableOverviewState {
            tableOverviewState = .idle
        }
    }

    /// Exports every row using bounded pages and a temporary destination file.
    /// The current browse page, filters, sort, and selection remain untouched.
    /// Tables whose estimated row count exceeds the warning threshold wait for
    /// an explicit confirmation; an unavailable estimate never blocks.
    public func exportCompleteTable(
        table: ExplorerTable,
        format: CompleteTableExportFormat,
        destination: URL
    ) {
        completeTableExportTask?.cancel()
        pendingLargeTableExport = nil
        let client = self.client
        completeTableExportTask = Task { [weak self] in
            guard let self else { return }
            let estimatedRowCount = try? await client.overview(table: table).stats.estimatedRows
            guard !Task.isCancelled else { return }
            if let estimatedRowCount, estimatedRowCount > CompleteTableExporter.largeTableWarningThreshold {
                self.pendingLargeTableExport = PendingCompleteTableExport(
                    table: table,
                    format: format,
                    destination: destination
                )
                self.completeTableExportState = .needsConfirmation(estimatedRowCount: estimatedRowCount)
                return
            }
            self.startCompleteTableExport(table: table, format: format, destination: destination)
        }
    }

    /// Resumes the pending large-table export captured when the confirmation
    /// was presented. Clearing the request first makes duplicate or stale
    /// confirms inert.
    public func confirmLargeTableExport() {
        guard let request = pendingLargeTableExport else { return }
        pendingLargeTableExport = nil
        startCompleteTableExport(
            table: request.table,
            format: request.format,
            destination: request.destination
        )
    }

    public func cancelLargeTableExport() {
        guard pendingLargeTableExport != nil else { return }
        pendingLargeTableExport = nil
        if case .needsConfirmation = completeTableExportState {
            completeTableExportState = .idle
        }
    }

    private func startCompleteTableExport(
        table: ExplorerTable,
        format: CompleteTableExportFormat,
        destination: URL
    ) {
        completeTableExportState = .working
        let client = self.client
        completeTableExportTask = Task { [weak self, client] in
            do {
                let rowCount = try await CompleteTableExporter.export(
                    table: table,
                    format: format,
                    destination: destination,
                    loadPage: { request in
                        // A dedicated whole-value, keyset-paged export query.
                        // The browse page would truncate every value over 1 KB
                        // and page by row offset.
                        try await client.exportPage(table: table, request: request)
                    }
                )
                guard let self, !Task.isCancelled else { return }
                self.completeTableExportState = .succeeded(
                    "Exported \(rowCount.formatted()) rows to \(destination.lastPathComponent)."
                )
            } catch is CancellationError {
                // A new export replaces the previous one. The temporary file
                // is cleaned up by CompleteTableExporter.
            } catch {
                guard let self, !Task.isCancelled else { return }
                self.completeTableExportState = .failed(self.message(for: error))
            }
        }
    }

    /// Writes one cell using the immutable page currently on screen as the
    /// row identity source. Primary-key targeting prevents an edit from
    /// accidentally applying to multiple rows, including when filters or
    /// sorting change the visible order.
    public func updateCell(row: Int, column: Int, newValue: String?) async -> Bool {
        guard let snapshot = loadedSnapshot,
              snapshot.cells.indices.contains(row),
              snapshot.columns.indices.contains(column)
        else {
            cellEditState = .failed("The selected cell is no longer available. Refresh the table and try again.")
            return false
        }

        let primaryKeyColumns = snapshot.columns.enumerated().filter { $0.element.isPrimaryKey }
        guard !primaryKeyColumns.isEmpty else {
            cellEditState = .failed("This table has no primary key, so MyDBMS cannot safely target one row for editing.")
            return false
        }

        let primaryKeyValues = primaryKeyColumns.map { index, column in
            ExplorerPrimaryKeyValue(
                column: column.name,
                value: snapshot.cells[row][index].displayText
            )
        }
        let command = ExplorerCellUpdate(
            targetColumn: snapshot.columns[column].name,
            primaryKeyValues: primaryKeyValues,
            newValue: newValue
        )
        let table = snapshot.table
        let sessionID = activeContext.id.uuidString
        // The inspector now survives tab switches, so a Save tap can race a
        // tab change mid-flight. The database write above is already targeted
        // at the captured table and session; this guards the page patch below
        // so it can never land on another tab's snapshot.
        let originatingContextID = activeContextID
        cellUpdateGeneration &+= 1
        let updateGeneration = cellUpdateGeneration
        cellEditState = .working
        do {
            try await client.updateCell(table: table, sessionID: sessionID, command: command)
            guard !Task.isCancelled, updateGeneration == cellUpdateGeneration, activeContextID == originatingContextID, selectedTable == table else { return false }
            cellEditState = .succeeded("Updated \(command.targetColumn).")
            // Keep the current page visible and update only the edited cell.
            // The connector has already invalidated the retained server page;
            // an explicit refresh or a later revisit will fetch server truth
            // without making Save look like a full-table reload.
            discardLocalSortOriginal()
            tableState = .loaded(snapshot.replacingCell(row: row, column: column, with: newValue))
            return true
        } catch is CancellationError {
            return false
        } catch {
            cellEditState = .failed(message(for: error))
            return false
        }
    }

    /// Reads the complete value for a focused cell. The grid only carries a
    /// bounded preview, so this query is intentionally separate from page
    /// loading and is targeted by the row's complete primary-key identity.
    public func readFullCellValue(row: Int, column: Int) async throws -> String {
        guard let snapshot = loadedSnapshot,
              snapshot.cells.indices.contains(row),
              snapshot.columns.indices.contains(column)
        else {
            throw ExplorerClientError.validation(message: "The selected cell is no longer available. Refresh the table and try again.")
        }

        let primaryKeyColumns = snapshot.columns.enumerated().filter { $0.element.isPrimaryKey }
        guard !primaryKeyColumns.isEmpty else {
            throw ExplorerClientError.validation(message: "This table has no primary key, so MyDBMS cannot safely load the complete cell value.")
        }

        let primaryKeyValues = primaryKeyColumns.map { index, primaryKeyColumn in
            ExplorerPrimaryKeyValue(
                column: primaryKeyColumn.name,
                value: snapshot.cells[row][index].displayText
            )
        }
        let value = try await client.readCell(
            table: snapshot.table,
            sessionID: activeContext.id.uuidString,
            targetColumn: snapshot.columns[column].name,
            primaryKeyValues: primaryKeyValues
        )
        return value ?? "NULL"
    }

    /// Deletes the given rows using the immutable page currently on screen as
    /// the row identity source. Primary-key targeting prevents a delete from
    /// accidentally applying to the wrong rows, including when filters or
    /// sorting change the visible order.
    public func deleteRows(_ rows: IndexSet) async -> Bool {
        guard let snapshot = loadedSnapshot else {
            cellEditState = .failed("The table is no longer available. Refresh and try again.")
            return false
        }
        let rowIndexes = rows.filter { snapshot.cells.indices.contains($0) }
        guard !rowIndexes.isEmpty else {
            cellEditState = .failed("The selected rows are no longer available. Refresh the table and try again.")
            return false
        }

        let primaryKeyColumns = snapshot.columns.enumerated().filter { $0.element.isPrimaryKey }
        guard !primaryKeyColumns.isEmpty else {
            cellEditState = .failed("This table has no primary key, so MyDBMS cannot safely target rows for deletion.")
            return false
        }

        let rowPrimaryKeyValues = rowIndexes.map { row in
            primaryKeyColumns.map { index, column in
                ExplorerPrimaryKeyValue(column: column.name, value: snapshot.cells[row][index].displayText)
            }
        }
        let command = ExplorerRowDelete(rows: rowPrimaryKeyValues)
        let table = snapshot.table
        let sessionID = activeContext.id.uuidString
        // Same mid-flight tab-switch guard as the cell update path: the
        // delete is already targeted, but the page patch must not land on
        // another tab's snapshot.
        let originatingContextID = activeContextID
        cellUpdateGeneration &+= 1
        let updateGeneration = cellUpdateGeneration
        cellEditState = .working
        do {
            let deletedCount = try await client.deleteRows(table: table, sessionID: sessionID, command: command)
            guard !Task.isCancelled, updateGeneration == cellUpdateGeneration, activeContextID == originatingContextID, selectedTable == table else { return false }
            cellEditState = .succeeded(deletedCount == 1 ? "Deleted 1 row." : "Deleted \(deletedCount) rows.")
            discardLocalSortOriginal()
            tableState = .loaded(snapshot.removingRows(at: IndexSet(rowIndexes)))
            return true
        } catch is CancellationError {
            return false
        } catch {
            cellEditState = .failed(message(for: error))
            return false
        }
    }

    /// Prepares the exact-SQL confirmation for a cell save. Nothing is
    /// written until `confirmPendingWrite()`; the SQL comes from Rust's
    /// preview of the same plan the write executes.
    public func requestCellUpdateConfirmation(row: Int, column: Int, newValue: String?) async {
        guard let snapshot = loadedSnapshot,
              snapshot.columns.indices.contains(column),
              let identity = primaryKeyIdentity(in: snapshot, row: row)
        else {
            cellEditState = .failed("This cell cannot be targeted by primary key. Refresh the table and try again.")
            return
        }
        let command = ExplorerCellUpdate(
            targetColumn: snapshot.columns[column].name,
            primaryKeyValues: identity,
            newValue: newValue
        )
        await presentWriteConfirmation(
            title: "Update \(command.targetColumn)",
            action: .cellUpdate(row: row, column: column, newValue: newValue)
        ) { client, table, sessionID in
            [try await client.previewCellUpdate(table: table, sessionID: sessionID, command: command)]
        }
    }

    /// Prepares the exact per-row DELETE confirmation for the given rows.
    public func requestRowDeleteConfirmation(_ rows: IndexSet) async {
        guard let snapshot = loadedSnapshot else { return }
        let identities = rows.compactMap { primaryKeyIdentity(in: snapshot, row: $0) }
        guard !identities.isEmpty, identities.count == rows.count else {
            cellEditState = .failed("The selected rows cannot be targeted by primary key. Refresh the table and try again.")
            return
        }
        let command = ExplorerRowDelete(rows: identities)
        await presentWriteConfirmation(
            title: rows.count == 1 ? "Delete 1 Row" : "Delete \(rows.count) Rows",
            action: .rowDelete(rows)
        ) { client, table, sessionID in
            try await client.previewRowDelete(table: table, sessionID: sessionID, command: command)
        }
    }

    /// Executes the confirmed write through the existing write path, which
    /// re-targets by primary key and enforces the one-row-per-statement guard.
    @discardableResult
    public func confirmPendingWrite() async -> Bool {
        guard let pending = pendingWriteConfirmation else { return false }
        pendingWriteConfirmation = nil
        guard pending.contextID == activeContextID, selectedTable == pending.table else {
            cellEditState = .failed("The table changed before the write was confirmed. Nothing was written.")
            return false
        }
        switch pending.action {
        case let .cellUpdate(row, column, newValue):
            return await updateCell(row: row, column: column, newValue: newValue)
        case let .rowDelete(rows):
            guard copyDeletedRowsInsertBackup(rows) else {
                cellEditState = .failed(
                    "The affected rows could not be copied to the clipboard as INSERT SQL before deleting, "
                        + "so nothing was written. Refresh the table and try the delete again."
                )
                return false
            }
            return await deleteRows(rows)
        }
    }

    /// A confirmed delete first puts the affected rows' full INSERT SQL on the
    /// clipboard, so deletion is reversible by hand even without an undo
    /// stack. The copy reads the same snapshot and row indexes the delete
    /// immediately targets, and a failed copy blocks the write: deleting
    /// without the backup would be a silent safety-net loss.
    private func copyDeletedRowsInsertBackup(_ rows: IndexSet) -> Bool {
        guard let snapshot = loadedSnapshot else { return false }
        guard let insertSQL = try? TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: rows,
            format: .insertSQL
        ) else { return false }
        NSPasteboard.general.clearContents()
        guard NSPasteboard.general.setString(insertSQL, forType: .string) else { return false }
        return true
    }

    public func cancelPendingWrite() {
        pendingWriteConfirmation = nil
    }

    private func presentWriteConfirmation(
        title: String,
        action: PendingWriteConfirmation.Action,
        preview: (ExplorerClient, ExplorerTable, String) async throws -> [String]
    ) async {
        guard let snapshot = loadedSnapshot else { return }
        let table = snapshot.table
        let contextID = activeContextID
        do {
            let statements = try await preview(client, table, activeContext.id.uuidString)
            guard !Task.isCancelled, contextID == activeContextID, selectedTable == table else { return }
            pendingWriteConfirmation = PendingWriteConfirmation(
                title: title,
                table: table,
                contextID: contextID,
                statements: statements,
                action: action
            )
        } catch {
            cellEditState = .failed(message(for: error))
        }
    }

    private func primaryKeyIdentity(in snapshot: ExplorerTableSnapshot, row: Int) -> [ExplorerPrimaryKeyValue]? {
        guard snapshot.cells.indices.contains(row) else { return nil }
        let identity = snapshot.columns.enumerated()
            .filter { $0.element.isPrimaryKey }
            .map { ExplorerPrimaryKeyValue(column: $0.element.name, value: snapshot.cells[row][$0.offset].displayText) }
        return identity.isEmpty ? nil : identity
    }

    public func firstPage() { guard let table = selectedTable else { return }; clearDiffHighlighting(); loadPage(table: table, request: browseRequest(offset: 0), refresh: false) }
    public func previousPage() {
        guard let snapshot = loadedSnapshot else { return }
        clearDiffHighlighting()
        loadPage(table: snapshot.table, request: browseRequest(offset: max(0, snapshot.offset - browsePageSize.rowCount)), refresh: false)
    }
    public func nextPage() {
        guard let snapshot = loadedSnapshot, snapshot.hasMore else { return }
        clearDiffHighlighting()
        loadPage(table: snapshot.table, request: browseRequest(offset: snapshot.offset + browsePageSize.rowCount), refresh: false)
    }
    /// Re-fetches the current page. A valid filter draft is promoted first, so
    /// Cmd-R applies what the user typed; an invalid or half-typed draft row
    /// can never be promoted, so it stays on screen with its validation
    /// message while the refresh falls back to the last applied filters.
    /// Refresh therefore always fetches — it is never silently swallowed by
    /// draft state.
    public func refreshTable() {
        guard let table = selectedTable else { return }
        if let filters = preparedFilters() {
            activeFilters = filters
            filterValidationMessage = nil
        }
        loadPage(table: table, request: browseRequest(offset: loadedSnapshot?.offset ?? 0), refresh: true)
    }
    public func setBrowsePageSize(_ value: ExplorerBrowsePageSize) { guard browsePageSize != value else { return }; browsePageSize = value; reloadFirstPage() }
    public func setSortColumn(_ value: String) {
        guard sortColumn != value || sortScope != .database else { return }
        sortColumn = value
        sortScope = .database
        localSortOriginalCells = nil
        reloadFirstPage()
        pendingPreferenceSave = true
    }
    public func setSortDirection(_ value: ExplorerTableSortDirection) {
        guard sortDirection != value || sortScope != .database else { return }
        sortDirection = value
        sortScope = .database
        localSortOriginalCells = nil
        reloadFirstPage()
        pendingPreferenceSave = true
    }
    /// Database sort: server ORDER BY over the full filtered set. Part of the
    /// browse request, retained cache key, and durable preference.
    public func applyDatabaseSort(column: String, direction: ExplorerTableSortDirection) {
        sortColumn = column
        sortDirection = direction
        sortScope = .database
        localSortOriginalCells = nil
        reloadFirstPage()
        pendingPreferenceSave = true
    }
    /// Current-page sort: ephemeral in-memory reorder of the loaded page.
    /// Issues no request and never touches the cache key or preferences.
    /// Returns false when there is no page or the column holds previews.
    @discardableResult
    public func applyLocalSort(column: String, direction: ExplorerTableSortDirection) -> Bool {
        guard let snapshot = loadedSnapshot,
              let index = snapshot.columns.firstIndex(where: { $0.name == column }),
              LocalPageSort.canSortLocally(cells: snapshot.cells, column: index)
        else { return false }
        if localSortOriginalCells == nil { localSortOriginalCells = snapshot.cells }
        let order = LocalPageSort.sortedRowIndexes(
            cells: localSortOriginalCells ?? snapshot.cells,
            column: index,
            columnType: snapshot.columns[index].type,
            direction: direction
        )
        let base = localSortOriginalCells ?? snapshot.cells
        sortColumn = column
        sortDirection = direction
        sortScope = .currentPage
        clearDiffHighlighting()
        resetRowDetailState()
        tableState = .loaded(ExplorerTableSnapshot(
            table: snapshot.table,
            columns: snapshot.columns,
            cells: order.map { base[$0] },
            offset: snapshot.offset,
            hasMore: snapshot.hasMore,
            schemaGeneration: snapshot.schemaGeneration
        ))
        return true
    }
    public func clearSort() {
        guard !sortColumn.isEmpty else { return }
        if sortScope == .currentPage, let original = localSortOriginalCells, let snapshot = loadedSnapshot {
            localSortOriginalCells = nil
            sortColumn = ""
            sortDirection = .ascending
            sortScope = .database
            clearDiffHighlighting()
            resetRowDetailState()
            tableState = .loaded(ExplorerTableSnapshot(
                table: snapshot.table,
                columns: snapshot.columns,
                cells: original,
                offset: snapshot.offset,
                hasMore: snapshot.hasMore,
                schemaGeneration: snapshot.schemaGeneration
            ))
            return
        }
        localSortOriginalCells = nil
        sortColumn = ""
        sortDirection = .ascending
        sortScope = .database
        reloadFirstPage()
        pendingPreferenceSave = true
    }
    /// A confirmed edit/delete keeps the displayed rows but drops the saved
    /// original order: row indexes no longer map back after the mutation.
    private func discardLocalSortOriginal() {
        localSortOriginalCells = nil
    }
    /// Compatibility helpers target the first visible row. The native UI uses
    /// the explicit row methods below so multiple enabled rows stay ordered.
    public func setFilterColumn(_ value: String) {
        updateFirstFilterRow {
            $0.column = value
            $0.isEnabled = true
            let column = loadedSnapshot?.columns.first { $0.name == value }
            let available = CellFilterActions.availableOperators(for: column)
            if !available.contains($0.operator) {
                $0.operator = CellFilterActions.defaultOperator(for: column)
                $0.value = ""
                $0.secondValue = ""
            }
        }
    }
    public func setFilterOperator(_ value: ExplorerTableFilterOperator) { updateFirstFilterRow { $0.operator = value } }
    public func setFilterValue(_ value: String) { updateFirstFilterRow { $0.value = value } }
    public func selectFilterRow(_ id: UUID?) {
        guard id == nil || filterRows.contains(where: { $0.id == id }) else { return }
        selectedFilterRowID = id
    }
    public func addFilterRow() {
        var row = nextFilterRow()
        // A newly-created row is the user's active filter target. If we have
        // a known column, selecting it also checks the row; an empty row stays
        // disabled until a column is chosen so it cannot produce a validation
        // error before the user has had a chance to edit it.
        row = ExplorerFilterRow(
            isEnabled: !row.column.isEmpty,
            column: row.column,
            operator: row.operator,
            value: row.value
        )
        filterRows.append(row)
        selectedFilterRowID = row.id
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
    }
    public func removeFilterRow(_ id: UUID) {
        filterRows.removeAll { $0.id == id }
        if selectedFilterRowID == id {
            selectedFilterRowID = filterRows.last?.id
        }
        applyFilters()
        syncAutoRefreshFilterHold()
    }
    public func setFilterRowEnabled(_ id: UUID, enabled: Bool) {
        selectedFilterRowID = id
        updateFilterRow(id) { $0.isEnabled = enabled }
    }
    public func setAllFilterRowsEnabled(_ enabled: Bool) {
        for index in filterRows.indices {
            filterRows[index].isEnabled = enabled && !filterRows[index].column.isEmpty
        }
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
    }
    public func setFilterRowColumn(_ id: UUID, column: String) {
        selectedFilterRowID = id
        updateFilterRow(id) {
            $0.column = column
            $0.isEnabled = !column.isEmpty
            let selectedColumn = loadedSnapshot?.columns.first { $0.name == column }
            let available = CellFilterActions.availableOperators(for: selectedColumn)
            if !available.contains($0.operator) {
                $0.operator = CellFilterActions.defaultOperator(for: selectedColumn)
                $0.value = ""
                $0.secondValue = ""
            }
        }
    }
    public func setFilterRowOperator(_ id: UUID, operator value: ExplorerTableFilterOperator) {
        selectedFilterRowID = id
        updateFilterRow(id) {
            $0.operator = value
            $0.isEnabled = !$0.column.isEmpty
            if !value.requiresValue { $0.value = "" }
            if !value.requiresSecondValue { $0.secondValue = "" }
        }
    }
    public func setFilterRowValue(_ id: UUID, value: String) {
        selectedFilterRowID = id
        updateFilterRow(id) {
            $0.value = value
            $0.isEnabled = !$0.column.isEmpty && !value.isEmpty
        }
    }
    public func setFilterRowSecondValue(_ id: UUID, value: String) {
        selectedFilterRowID = id
        updateFilterRow(id) {
            $0.secondValue = value
            $0.isEnabled = !$0.column.isEmpty
        }
    }
    // MARK: Bounded auto-refresh

    /// Applies an auto-refresh mutation only when it actually changes the
    /// struct, so redundant suspension toggles never re-publish.
    ///
    /// The interval is excluded: it is owned by the per-table store below, so
    /// suspension changes must never reach `didSet` and reschedule the timer.
    private func setAutoRefresh(_ transform: (inout TableAutoRefresh) -> Void) {
        var updated = autoRefresh
        let currentInterval = updated.interval
        transform(&updated)
        updated.interval = currentInterval
        guard updated != autoRefresh else { return }
        autoRefresh = updated
    }

    /// Arms, disarms, or restores one table's auto-refresh cadence.
    ///
    /// The interval is per table, not per workspace: leaving a table that
    /// refreshes every 5s must not leave the next table refreshing every 5s,
    /// and returning to a table must find the cadence the user set there.
    public func setAutoRefreshInterval(_ interval: AutoRefreshInterval?) {
        // Same table, same cadence: the timer is already correct, even if it was
        // installed by the activation path rather than by the user.
        guard autoRefreshIntervalTable != selectedTable || autoRefresh.interval != interval
        else { return }
        recordAutoRefreshInterval(interval)
    }

    /// Swaps the in-force interval when the displayed table changes. Called
    /// before the table is assigned so a stale cadence is never armed.
    private func restoreAutoRefreshInterval(for table: ExplorerTable?) {
        let restored = table.flatMap { autoRefreshIntervals[$0] } ?? nil
        autoRefreshIntervalTable = table
        guard autoRefresh.interval != restored else { return }
        autoRefresh = {
            var updated = autoRefresh
            updated.interval = restored
            return updated
        }()
    }

    /// True while the armed interval belongs to the displayed table. Guards the
    /// write path so closing a tab never records a cadence against whatever
    /// table happens to be selected afterwards.
    private var isAutoRefreshIntervalOwnedBySelection: Bool {
        autoRefreshIntervalTable == selectedTable
    }

    /// True while the armed interval matches the displayed table's recorded
    /// cadence, i.e. the footer pill may report it.
    public var isAutoRefreshIntervalCurrent: Bool {
        isAutoRefreshIntervalOwnedBySelection
            && autoRefresh.interval == selectedTable.flatMap { autoRefreshIntervals[$0] }
    }

    /// Records one table's cadence and arms it.
    ///
    /// An interval with no selected table cannot belong to any table, so it is
    /// refused rather than armed against whatever is displayed; the previous
    /// table's schedule stays as it is.
    private func recordAutoRefreshInterval(_ interval: AutoRefreshInterval?) {
        guard let table = selectedTable else {
            disarmAutoRefreshInterval()
            return
        }
        autoRefreshIntervals[table] = interval
        autoRefreshIntervalTable = table
        guard autoRefresh.interval != interval else { return }
        autoRefresh = {
            var updated = autoRefresh
            updated.interval = interval
            return updated
        }()
    }

    /// Drops the current interval without recording it for any table. Used when
    /// the selected table disappears, so a removed table never resurfaces with
    /// a cadence the user cannot see.
    private func disarmAutoRefreshInterval() {
        autoRefreshIntervalTable = nil
        guard autoRefresh.interval != nil else { return }
        autoRefresh = {
            var updated = autoRefresh
            updated.interval = nil
            return updated
        }()
    }

    /// One auto-refresh tick. Suspended states skip silently; the timer keeps
    /// running so it resumes the moment the blocking condition ends.
    private func autoRefreshTick() {
        guard autoRefresh.interval != nil else { return }
        // A blocked tick still begins the next wait window. This keeps the
        // countdown honest while a query, editor, draft, or hidden window is
        // preventing a refresh.
        autoRefreshCycleStartedAt = .now
        // Valid-but-unapplied edits hold the tick so it never yanks the grid
        // mid-edit. Invalid drafts don't block: a refresh always runs with
        // the last applied filters, just like Cmd-R.
        if let drafts = try? draftFilters(), drafts != activeFilters { return }
        // Backgrounding holds only past the 5-minute grace window, so brief
        // focus trips never stall the cadence.
        guard !autoRefresh.isBackgroundHeld(), !autoRefresh.isCellEditorOpen, !autoRefresh.isQueryRunning else { return }
        guard selectedTable != nil else { return }
        autoRefreshReloadCount &+= 1
        refreshTable()
    }

    /// Test seam: simulates the background grace interval elapsing.
    func expireAutoRefreshBackgroundGraceForTesting() {
        setAutoRefresh {
            $0.backgroundedSince = Date().addingTimeInterval(-TableAutoRefresh.backgroundGraceInterval - 1)
        }
    }

    /// Why the current filter rows cannot be promoted into a request. Thrown
    /// by `draftFilters()` so callers that only need a yes/no answer (auto-
    /// refresh hold checks) stay free of validation-message side effects.
    enum FilterDraftError: Error, Equatable {
        case missingColumn
        case unsupportedOperator
        case missingValue
        case missingSecondValue
    }

    private func syncAutoRefreshTimer() {
        autoRefreshGeneration &+= 1
        let generation = autoRefreshGeneration
        autoRefreshTimer?.cancel()
        autoRefreshTimer = nil
        autoRefreshCycleStartedAt = autoRefresh.interval.map { _ in .now }
        guard let interval = autoRefresh.interval else { return }
        autoRefreshTimer = autoRefreshScheduler.schedule(interval: interval) { [weak self] in
            guard let self, self.autoRefreshGeneration == generation else { return }
            self.autoRefreshTick()
        }
    }

    /// Publishes whether valid-but-unapplied filter edits are holding auto-
    /// refresh. Called from every path that mutates draft rows or the applied
    /// set so the footer pill can explain a held tick instead of silently
    /// skipping it. Invalid drafts never hold: refreshes run with the last
    /// applied filters.
    private func syncAutoRefreshFilterHold() {
        let holdsEdits = ((try? draftFilters()).map { $0 != activeFilters }) ?? false
        setAutoRefresh { $0.hasUnappliedFilterEdits = holdsEdits }
    }

    public func applyFilter() { applyFilters() }
    /// Appends one enabled filter row from a right-clicked cell and applies
    /// the combined filter set through the normal Apply path. Existing rows
    /// are never cleared or modified.
    public func addCellFilter(_ action: CellFilterRowAction) {
        let row = ExplorerFilterRow(
            isEnabled: true,
            column: action.column,
            operator: action.operator,
            value: action.value
        )
        filterRows.append(row)
        selectedFilterRowID = row.id
        filterValidationMessage = nil
        applyFilters()
    }
    public func applyFilters() {
        guard let filters = preparedFilters() else { return }
        activeFilters = filters
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
        // A filter change is a workspace change: diff highlighting clears.
        // Apply is also an explicit user refresh, but it must not silently
        // turn off an interval the user deliberately enabled.
        clearDiffHighlighting()
        // Apply is an explicit user request for current database truth, just
        // like Cmd-R. Even when the effective request is byte-for-byte the
        // same as the displayed page, do not serve that page from the
        // retained session cache: rows may have changed externally while the
        // user was waiting for them.
        reloadFirstPage(refresh: true)
        pendingPreferenceSave = true
    }
    public func clearFilter() {
        activeFilters = []
        filterRows = defaultFilterRows
        selectedFilterRowID = autoSelectableFilterRowID
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
        // Clearing filters is also an explicit Apply-style action and must
        // observe rows inserted or changed outside this application.
        reloadFirstPage(refresh: true)
        pendingPreferenceSave = true
    }
    public func retryCurrentLoad() {
        if let attempt = lastBrowseAttempt, selectedTable == attempt.table {
            // Retry is an explicit user request for current database truth,
            // so it must fetch — never reinstall an already-displayed stale
            // page from cache without hitting the network. The one exception
            // is when the failed attempt IS the displayed page: then the
            // probe-first path stays, so a confirmed retained page restores
            // without a transfer and without republishing table state. Any
            // other attempt (a failed page turn, a failed fresh open) forces
            // a network fetch.
            let matchesDisplayed = loadedSnapshot?.table == attempt.table
                && loadedSnapshot?.offset == attempt.request.offset
            loadPage(
                table: attempt.table,
                request: attempt.request,
                refresh: matchesDisplayed ? attempt.refresh : true
            )
        } else if let table = selectedTable {
            // No exact attempt (fresh open cancelled or failed before its
            // first request was built): re-run the session restore path so
            // Retry is never a dead button.
            loadTableSession(table: table)
        } else {
            activeContext.retryCurrentLoad()
        }
    }

    private func observeActiveContext() {
        activeContextSubscription = activeContext.objectWillChange.sink { [weak self] _ in self?.objectWillChange.send() }
        objectWillChange.send()
        scheduleSessionSave()
    }

    // MARK: Investigation scratchpad

    /// Captures one clicked cell as evidence. Never mutates browse state,
    /// filters, sort, or the clipboard.
    public func addToScratchpad(
        snapshot: ExplorerTableSnapshot,
        row: Int,
        column: Int
    ) {
        guard
            snapshot.cells.indices.contains(row),
            snapshot.columns.indices.contains(column),
            let profileID = selectedProfileID
        else { return }
        let primaryKeyColumns = snapshot.columns.enumerated()
            .filter { $0.element.isPrimaryKey }
            .map { (index: $0.offset, column: $0.element) }
        let entry = InvestigationScratchpad.entry(
            tableName: snapshot.table.name,
            column: snapshot.columns[column],
            cell: snapshot.cells[row][column],
            profileID: profileID,
            databaseName: snapshot.table.database.name,
            primaryKeyColumns: primaryKeyColumns,
            rowCells: snapshot.cells[row]
        )
        scratchpad.add(entry)
    }

    public func removeScratchpadEntry(id: UUID) {
        scratchpad.remove(id: id)
    }

    public func clearScratchpad() {
        scratchpad.removeAll()
    }

    public func toggleScratchpad() {
        isScratchpadPresented.toggle()
    }

    /// Generation counter for ⌘F "Find in Page" requests. The browse view
    /// observes it to reveal and focus the floating find pill; the counter
    /// (not a boolean) keeps repeated ⌘F presses refocusing the field.
    @Published public private(set) var gridFindRequestGeneration = 0

    public func requestGridFind() {
        gridFindRequestGeneration &+= 1
    }

    /// Navigates back to a captured entry's table and, when the row's primary
    /// key still resolves in the retained page, selects that row. Otherwise
    /// applies primary-key equality filters so the row is one Apply away; if
    /// even that is impossible the entry degrades to plain text.
    public func navigateToScratchpadEntry(_ entry: ScratchpadEntry) {
        guard
            let context = contexts.first(where: {
                $0.selectedProfileID == entry.provenance.profileID &&
                $0.selectedDatabase?.name == entry.provenance.databaseName &&
                $0.selectedTable?.name == entry.tableName
            }) ?? contexts.first(where: {
                $0.selectedProfileID == entry.provenance.profileID &&
                $0.selectedDatabase?.name == entry.provenance.databaseName
            }),
            context.id != activeContextID
        else {
            locateScratchpadRow(entry)
            return
        }
        activateContext(context.id)
        locateScratchpadRow(entry)
    }

    private func locateScratchpadRow(_ entry: ScratchpadEntry) {
        let keys = entry.provenance.primaryKeyValues
        guard !keys.isEmpty else { return }

        if let snapshot = loadedSnapshot, snapshot.table.name == entry.tableName {
            // Match against the typed cells directly and resolve each key's
            // column index once; converting every cell of every page row just
            // to compare primary keys is wasted work.
            let keyColumns = keys.compactMap { key -> (value: String, index: Int)? in
                guard let index = snapshot.columns.firstIndex(where: { $0.name == key.column }) else { return nil }
                return (key.value, index)
            }
            if keyColumns.count == keys.count,
               let rowIndex = snapshot.cells.firstIndex(where: { row in
                   keyColumns.allSatisfy { key in
                       row.indices.contains(key.index) && row[key.index].displayText == key.value
                   }
               }) {
                scratchpadRowSelectionRequest = (tableName: entry.tableName, row: rowIndex)
                return
            }
        }

        // The exact page is not on screen. Filter to the primary-key values so
        // the row becomes findable without guessing pages.
        var filters = keys.map { key in
            ExplorerTableFilter(column: key.column, operator: .equal, value: key.value)
        }
        filters.append(contentsOf: activeFilters.filter { applied in
            !keys.contains(where: { $0.column == applied.column })
        })
        filterRows = filters.map {
            ExplorerFilterRow(isEnabled: true, column: $0.column, operator: $0.operator, value: $0.value ?? "")
        }
        selectedFilterRowID = filterRows.first?.id
        applyFilters()
    }

    /// Set when a scratchpad navigation wants the grid to reveal a specific
    /// row of the current table. The shell consumes it and clears it.
    @Published public private(set) var scratchpadRowSelectionRequest: (tableName: String, row: Int)?

    public func consumeScratchpadRowSelectionRequest() {
        scratchpadRowSelectionRequest = nil
    }

    // MARK: Row detail inspector

    /// Page-relative index of the inspected row. Transient investigation
    /// context: opening or walking reads only the retained snapshot and never
    /// issues a database request.
    @Published public private(set) var rowDetailRowIndex: Int?
    /// Complete values resolved for the inspected row's truncated previews,
    /// keyed by column index. Absent entries still show their preview.
    @Published public private(set) var rowDetailResolvedCellValues: [Int: String] = [:]
    private var rowDetailResolutionTask: Task<Void, Never>?
    private var rowDetailResolutionGeneration = 0

    public func openRowDetail(at rowIndex: Int) {
        guard let snapshot = loadedSnapshot, snapshot.cells.indices.contains(rowIndex) else { return }
        if rowDetailRowIndex != rowIndex {
            cancelRowDetailResolution()
            rowDetailResolvedCellValues = [:]
        }
        rowDetailRowIndex = rowIndex
    }

    public func closeRowDetail() {
        cancelRowDetailResolution()
        rowDetailResolvedCellValues = [:]
        rowDetailRowIndex = nil
    }

    /// Grid selection policy for the docked panel: a single selected row
    /// opens or retargets it. Clearing or extending the selection never
    /// closes it — only an explicit close (button or Esc) does.
    /// The filter row a tab switch focuses: the row the user last worked in
    /// when it still exists, otherwise the first row.
    public var filterRowToFocusOnTabSwitch: UUID? {
        if let selected = selectedFilterRowID, filterRows.contains(where: { $0.id == selected }) {
            return selected
        }
        return filterRows.first?.id
    }

    public func updateRowDetail(for selectedIndexes: IndexSet) {
        guard selectedIndexes.count == 1, let single = selectedIndexes.first else { return }
        openRowDetail(at: single)
    }

    // MARK: Row detail panel sizing and column filter

    public static let rowDetailPanelMinimumWidth: CGFloat = 280
    public static let rowDetailPanelMaximumWidth: CGFloat = 520
    /// Initial panel width as a fraction of the browse container until the
    /// user drags the divider once.
    public static let rowDetailPanelDefaultFraction: CGFloat = 0.18

    /// Width the user set by dragging the divider. Nil falls back to the
    /// fraction-of-container default. Deliberately carried across tables,
    /// pages, and refreshes for the whole session.
    @Published public private(set) var rowDetailPanelWidth: CGFloat?
    /// Column-name filter text for the row detail panel. Context-scoped:
    /// survives row walks, resets with the table/page context.
    @Published public var rowDetailColumnFilter: String = ""

    public func setRowDetailPanelWidth(_ width: CGFloat) {
        rowDetailPanelWidth = Self.clampedRowDetailPanelWidth(width)
    }

    public static func clampedRowDetailPanelWidth(_ width: CGFloat) -> CGFloat {
        min(max(width, rowDetailPanelMinimumWidth), rowDetailPanelMaximumWidth)
    }

    /// The user's dragged width when set; otherwise a fraction of the browse
    /// container so the panel starts proportional to the window size.
    public func resolvedRowDetailPanelWidth(containerWidth: CGFloat) -> CGFloat {
        guard let rowDetailPanelWidth else {
            return Self.clampedRowDetailPanelWidth(containerWidth * Self.rowDetailPanelDefaultFraction)
        }
        return rowDetailPanelWidth
    }

    /// ↑↓ navigation within the retained page. Both ends clamp instead of
    /// wrapping so repeated presses settle on the first or last visible row.
    public func walkRowDetail(by delta: Int) {
        guard
            let current = rowDetailRowIndex,
            let snapshot = loadedSnapshot,
            !snapshot.cells.isEmpty
        else { return }
        let target = delta < 0
            ? RowDetailModel.previousRowIndex(before: current, rowCount: snapshot.cells.count)
            : RowDetailModel.nextRowIndex(after: current, rowCount: snapshot.cells.count)
        openRowDetail(at: target ?? current)
    }

    /// Resolves the inspected row's truncated previews through the existing
    /// PK-targeted bounded read. Only fields that are actually truncated are
    /// read; a read failure degrades silently to the visible preview.
    public func resolveTruncatedRowDetailFields() async {
        guard
            let rowIndex = rowDetailRowIndex,
            let snapshot = loadedSnapshot,
            snapshot.cells.indices.contains(rowIndex),
            snapshot.columns.contains(where: \.isPrimaryKey)
        else { return }
        let targets = snapshot.columns.indices.filter { columnIndex in
            rowDetailResolvedCellValues[columnIndex] == nil &&
                snapshot.cells[rowIndex][columnIndex].isPreviewLikelyTruncated
        }
        guard !targets.isEmpty else { return }
        cancelRowDetailResolution()
        rowDetailResolutionGeneration &+= 1
        let generation = rowDetailResolutionGeneration
        let task = Task { [weak self] in
            guard let self else { return }
            // Accumulate locally and publish once: per-field publishes would
            // re-render the panel once per column, janking the slide-in.
            var resolved: [Int: String] = [:]
            for columnIndex in targets {
                guard
                    !Task.isCancelled,
                    generation == self.rowDetailResolutionGeneration,
                    self.rowDetailRowIndex == rowIndex,
                    self.loadedSnapshot == snapshot
                else {
                    self.mergeRowDetailResolvedValues(resolved, generation: generation, rowIndex: rowIndex, snapshot: snapshot)
                    return
                }
                do {
                    let fullValue = try await self.readFullCellValue(row: rowIndex, column: columnIndex)
                    guard
                        !Task.isCancelled,
                        generation == self.rowDetailResolutionGeneration,
                        self.rowDetailRowIndex == rowIndex,
                        self.loadedSnapshot == snapshot
                    else {
                        self.mergeRowDetailResolvedValues(resolved, generation: generation, rowIndex: rowIndex, snapshot: snapshot)
                        return
                    }
                    resolved[columnIndex] = fullValue
                } catch {
                    continue
                }
            }
            self.mergeRowDetailResolvedValues(resolved, generation: generation, rowIndex: rowIndex, snapshot: snapshot)
        }
        rowDetailResolutionTask = task
        await task.value
    }

    /// Single publish point for resolved full values. The merge lands only
    /// when the panel still shows the row the reads targeted, so a walk,
    /// close, or refresh mid-flight can never smear stale values onto a new
    /// row; an empty merge skips the publish so nothing re-renders.
    private func mergeRowDetailResolvedValues(
        _ resolved: [Int: String],
        generation: Int,
        rowIndex: Int,
        snapshot: ExplorerTableSnapshot
    ) {
        guard !resolved.isEmpty,
              generation == rowDetailResolutionGeneration,
              rowDetailRowIndex == rowIndex,
              loadedSnapshot == snapshot
        else { return }
        rowDetailResolvedCellValues.merge(resolved) { _, new in new }
    }

    private func cancelRowDetailResolution() {
        rowDetailResolutionGeneration &+= 1
        rowDetailResolutionTask?.cancel()
        rowDetailResolutionTask = nil
    }

    /// Any new page content invalidates a row identity the panel may hold.
    /// Called from every snapshot-install path so no context change can leave
    /// a stale panel behind.
    private func resetRowDetailState() {
        cancelRowDetailResolution()
        if rowDetailResolvedCellValues != [:] { rowDetailResolvedCellValues = [:] }
        if rowDetailColumnFilter != "" { rowDetailColumnFilter = "" }
        if rowDetailRowIndex != nil { rowDetailRowIndex = nil }
    }

    // MARK: Command palette

    @Published public private(set) var isCommandPalettePresented = false
    @Published public private(set) var commandPaletteLayer: CommandPaletteLayer = .default
    @Published public private(set) var commandPaletteResults: CommandPaletteModel.RankedResults = .empty
    private var commandPaletteModel = CommandPaletteModel()
    private var commandPaletteQueryText = ""
    private var commandPaletteCatalogLoadTask: Task<Void, Never>?
    private var isCommandPaletteCatalogLoading = false
    private var commandPaletteCatalogLoadError: String?
    /// Distinguishes the same-tab database action from the normal `db:`
    /// shortcut and the connection → database preview used by Quick Jump.
    private var isChangingDatabaseInCurrentTab = false
    /// Databases the user picked in the palette whose table catalogs were not
    /// warm yet. The next palette open offers their tables directly.
    private var pendingTableLayerDatabase: ExplorerDatabase?

    public func showCommandPalette() {
        isCommandPalettePresented = true
        commandPaletteCatalogLoadError = nil
        isChangingDatabaseInCurrentTab = false
        if let database = pendingTableLayerDatabase, cachedTableCatalog(for: database) != nil {
            pendingTableLayerDatabase = nil
            commandPaletteLayer = .tables(database: database)
            updateCommandPaletteResults(query: "")
            return
        }
        if let database = pendingTableLayerDatabase {
            pendingTableLayerDatabase = nil
            commandPaletteLayer = .tables(database: database)
            updateCommandPaletteResults(query: "")
            loadCommandPaletteTableCatalog(database: database, refresh: false)
            return
        }
        pendingTableLayerDatabase = nil
        commandPaletteLayer = .default
        updateCommandPaletteResults(query: "")
    }

    public func dismissCommandPalette() {
        cancelCommandPaletteLoad()
        commandPaletteCatalogLoadError = nil
        isCommandPalettePresented = false
        commandPaletteLayer = .default
        commandPaletteResults = .empty
        commandPaletteQueryText = ""
        pendingTableLayerDatabase = nil
        isChangingDatabaseInCurrentTab = false
    }

    /// True while a cold database/table catalog is being fetched for the
    /// palette. The view uses this to show progress instead of a fake action
    /// row that users have to select before anything happens.
    public var commandPaletteCatalogIsLoading: Bool { isCommandPaletteCatalogLoading }
    public var commandPaletteCatalogFailureMessage: String? { commandPaletteCatalogLoadError }

    /// Explicitly refetches the catalog for the palette's current layer. A
    /// cached list remains visible while the refresh is in flight.
    public func refreshCommandPaletteCatalog() {
        switch commandPaletteLayer {
        case let .browseDatabases(profileID):
            loadCommandPaletteDatabaseCatalog(profileID: profileID, refresh: true)
        case .databases:
            if let profileID = selectedProfileID {
                loadCommandPaletteDatabaseCatalog(profileID: profileID, refresh: true)
            }
        case let .browseTables(database):
            loadCommandPaletteTableCatalog(database: database, refresh: true)
        case let .tables(database):
            loadCommandPaletteTableCatalog(database: database, refresh: true)
        default:
            break
        }
    }

    public func setCommandPaletteText(_ text: String) {
        commandPaletteQueryText = text
        let previousLayer = commandPaletteLayer
        let parsed = CommandPaletteQuery.parse(text, currentLayer: commandPaletteLayer)
        commandPaletteLayer = parsed.layer
        updateCommandPaletteResults(query: parsed.text)
        guard parsed.layer != previousLayer else { return }
        switch parsed.layer {
        case .databases:
            if let profileID = selectedProfileID {
                loadCommandPaletteDatabaseCatalog(profileID: profileID, refresh: false)
            }
        case let .tables(database):
            loadCommandPaletteTableCatalog(database: database, refresh: false)
        default:
            break
        }
    }

    /// Backspace on an empty query exits a deeper layer back to default and
    /// returns true so the editor can swallow the keystroke.
    public func commandPaletteBackspaceOnEmpty() -> Bool {
        guard let exited = CommandPaletteQuery.exit(layer: commandPaletteLayer) else { return false }
        cancelCommandPaletteLoad()
        commandPaletteLayer = exited
        commandPaletteQueryText = ""
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: "")
        return true
    }

    /// Tab accepts the highlighted item without closing so the user can chain,
    /// e.g. db: pick then table pick.
    public func acceptCommandPaletteItemWithoutClosing(_ item: CommandPaletteItem) {
        guard commandPaletteResults.items.contains(item) else { return }
        performCommandPaletteSelection(item, closeAfter: false)
    }

    public func selectCommandPaletteItem(_ item: CommandPaletteItem) {
        // A query update can replace the list between an arrow move and a
        // confirmation. Never allow a stale, no-longer-visible row to route
        // the user into another connection or catalog.
        guard commandPaletteResults.items.contains(item) else { return }
        performCommandPaletteSelection(item, closeAfter: true)
    }

    private func performCommandPaletteSelection(_ item: CommandPaletteItem, closeAfter: Bool) {
        switch item.destination {
        case let .table(table):
            if case .browseTables = commandPaletteLayer {
                dismissCommandPalette()
                openTableFromCommandPalette(table)
            } else if case .recentTables = commandPaletteLayer {
                dismissCommandPalette()
                openTableFromCommandPalette(table)
            } else {
                if closeAfter { dismissCommandPalette() }
                select(table: table)
            }
        case let .database(database):
            if case .browseDatabases = commandPaletteLayer {
                cancelCommandPaletteLoad()
                commandPaletteLayer = .browseTables(database: database)
                commandPaletteQueryText = ""
                commandPaletteCatalogLoadError = nil
                updateCommandPaletteResults(query: "")
                loadCommandPaletteTableCatalog(database: database, refresh: false)
            } else {
                if isChangingDatabaseInCurrentTab {
                    changeDatabaseInCurrentTab(to: database)
                    if closeAfter { dismissCommandPalette() }
                } else {
                    if closeAfter { dismissCommandPalette() }
                    select(database: database)
                }
                // Remember the destination so reopening ⌘K lands in its table
                // layer once navigation has warmed the catalog.
                pendingTableLayerDatabase = cachedTableCatalog(for: database)?.items.isEmpty == false ? nil : database
            }
        case let .connection(profile):
            // Browse preview must never alter the active context or begin a
            // catalog request. The next stage is built solely from its cache.
            cancelCommandPaletteLoad()
            commandPaletteLayer = .browseDatabases(profileID: profile.id)
            commandPaletteQueryText = ""
            commandPaletteCatalogLoadError = nil
            updateCommandPaletteResults(query: "")
            loadCommandPaletteDatabaseCatalog(profileID: profile.id, refresh: false)
        case let .loadDatabaseCatalog(profileID):
            loadCommandPaletteDatabaseCatalog(profileID: profileID, refresh: false)
        case let .loadTableCatalog(database):
            loadCommandPaletteTableCatalog(database: database, refresh: false)
        case let .tab(contextID, _):
            if closeAfter { dismissCommandPalette() }
            activateContext(contextID)
        case let .recentDestination(table, contextID):
            if closeAfter { dismissCommandPalette() }
            if contextID != activeContextID { activateContext(contextID) }
            select(table: table)
        case let .action(action):
            if action == .browseTable {
                beginCommandPaletteBrowse()
            } else if action == .recentTables {
                beginRecentTables()
            } else if action == .changeDatabase {
                beginChangeDatabaseInCurrentTab()
            } else if action == .changeTable {
                beginChangeTableInCurrentTab()
            } else {
                if closeAfter { dismissCommandPalette() }
                runCommandPaletteAction(action)
            }
        }
    }

    /// Enters the durable Recent Tables route. It needs no catalogs: every
    /// entry already names its connection and database, so this performs no
    /// network or FFI work.
    private func beginRecentTables() {
        cancelCommandPaletteLoad()
        isChangingDatabaseInCurrentTab = false
        commandPaletteLayer = .recentTables
        commandPaletteQueryText = ""
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: "")
    }

    /// Enters the explicit Connection → Database → Table route. It is usable
    /// with no selected profile and does not perform network or FFI work.
    private func beginCommandPaletteBrowse() {
        cancelCommandPaletteLoad()
        isChangingDatabaseInCurrentTab = false
        commandPaletteLayer = .connections
        commandPaletteQueryText = ""
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: "")
    }

    private func beginChangeDatabaseInCurrentTab() {
        guard selectedProfileID != nil, selectedDatabase != nil else { return }
        cancelCommandPaletteLoad()
        isChangingDatabaseInCurrentTab = true
        commandPaletteLayer = .databases
        commandPaletteQueryText = ""
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: "")
        if let profileID = selectedProfileID {
            loadCommandPaletteDatabaseCatalog(profileID: profileID, refresh: false)
        }
    }

    private func beginChangeTableInCurrentTab() {
        guard let database = selectedDatabase else { return }
        cancelCommandPaletteLoad()
        isChangingDatabaseInCurrentTab = false
        commandPaletteLayer = .tables(database: database)
        commandPaletteQueryText = ""
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: "")
        loadCommandPaletteTableCatalog(database: database, refresh: false)
    }

    /// Changes only the active tab's database. If its previous table name is
    /// present in the destination catalog, reopen it automatically; otherwise
    /// leave the tab at the normal blank table state for an explicit choice.
    private func changeDatabaseInCurrentTab(to database: ExplorerDatabase) {
        guard let previousDatabase = selectedDatabase, previousDatabase != database else { return }
        let previousTableName = selectedTable?.name
        let contextID = activeContextID
        resetActiveBrowse()
        activeContext.select(database: database)
        scheduleSessionSave()
        guard let previousTableName else { return }

        Task { [weak self] in
            guard let self else { return }
            await self.activeContext.waitForTableCatalog()
            guard
                self.activeContextID == contextID,
                self.selectedDatabase == database,
                case let .loaded(tables) = self.tablesState,
                let matchingTable = tables.first(where: { $0.name == previousTableName })
            else { return }
            self.select(table: matchingTable)
        }
    }

    /// A cold catalog is loaded once when a palette layer is entered. The
    /// production client writes the result into the same bounded catalog cache
    /// that normal navigation uses.
    private func loadCommandPaletteDatabaseCatalog(profileID: String, refresh: Bool = false) {
        guard
            commandPaletteLayer == .browseDatabases(profileID: profileID) ||
                (commandPaletteLayer == .databases && selectedProfileID == profileID),
            !isCommandPaletteCatalogLoading
        else { return }
        if !refresh, cachedDatabaseCatalog(profileID: profileID) != nil { return }
        isCommandPaletteCatalogLoading = true
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: commandPaletteQueryText)
        commandPaletteCatalogLoadTask = Task { [weak self, client] in
            do {
                _ = try await client.searchDatabases(profileID: profileID, query: "", refresh: refresh)
                guard let self, !Task.isCancelled,
                      self.commandPaletteDatabaseLayerMatches(profileID: profileID) else { return }
                self.isCommandPaletteCatalogLoading = false
                self.updateCommandPaletteResults(query: self.commandPaletteQueryText)
            } catch {
                guard let self, !Task.isCancelled,
                      self.commandPaletteDatabaseLayerMatches(profileID: profileID) else { return }
                self.isCommandPaletteCatalogLoading = false
                self.commandPaletteCatalogLoadError = self.message(for: error)
                self.updateCommandPaletteResults(query: self.commandPaletteQueryText)
            }
        }
    }

    private func cancelCommandPaletteLoad() {
        commandPaletteCatalogLoadTask?.cancel()
        commandPaletteCatalogLoadTask = nil
        isCommandPaletteCatalogLoading = false
    }

    private func loadCommandPaletteTableCatalog(database: ExplorerDatabase, refresh: Bool = false) {
        guard
            commandPaletteTableLayerMatches(database: database),
            !isCommandPaletteCatalogLoading
        else { return }
        if !refresh, cachedTableCatalog(for: database) != nil { return }
        if !refresh,
           let context = contexts.first(where: { $0.selectedDatabase == database }),
           context.tablesState == .loading {
            isCommandPaletteCatalogLoading = true
            commandPaletteCatalogLoadError = nil
            updateCommandPaletteResults(query: commandPaletteQueryText)
            commandPaletteCatalogLoadTask = Task { [weak self] in
                await context.waitForTableCatalog()
                guard let self, !Task.isCancelled,
                      self.commandPaletteTableLayerMatches(database: database) else { return }
                self.isCommandPaletteCatalogLoading = false
                if case let .failed(message) = context.tablesState {
                    self.commandPaletteCatalogLoadError = message
                }
                self.updateCommandPaletteResults(query: self.commandPaletteQueryText)
            }
            return
        }
        isCommandPaletteCatalogLoading = true
        commandPaletteCatalogLoadError = nil
        updateCommandPaletteResults(query: commandPaletteQueryText)
        commandPaletteCatalogLoadTask = Task { [weak self, client] in
            do {
                _ = try await client.tables(in: database, refresh: refresh)
                guard let self, !Task.isCancelled,
                      self.commandPaletteTableLayerMatches(database: database) else { return }
                self.isCommandPaletteCatalogLoading = false
                self.updateCommandPaletteResults(query: self.commandPaletteQueryText)
            } catch {
                guard let self, !Task.isCancelled,
                      self.commandPaletteTableLayerMatches(database: database) else { return }
                self.isCommandPaletteCatalogLoading = false
                self.commandPaletteCatalogLoadError = self.message(for: error)
                self.updateCommandPaletteResults(query: self.commandPaletteQueryText)
            }
        }
    }

    private func commandPaletteDatabaseLayerMatches(profileID: String) -> Bool {
        switch commandPaletteLayer {
        case let .browseDatabases(layerProfileID): layerProfileID == profileID
        case .databases: selectedProfileID == profileID
        default: false
        }
    }

    private func commandPaletteTableLayerMatches(database: ExplorerDatabase) -> Bool {
        switch commandPaletteLayer {
        case let .browseTables(layerDatabase), let .tables(layerDatabase): layerDatabase == database
        default: false
        }
    }

    /// Commits a fully cache-validated browse route in one operation. Unlike
    /// normal connection selection it deliberately suppresses the redundant
    /// database-catalog load: the palette could not have reached this table
    /// without its database and table catalogs already being warm.
    private func openTableFromCommandPalette(_ table: ExplorerTable) {
        // Quick Jump is deliberately a new-tab action. `openTable(inNewTab:)`
        // owns the bounded-tab fallback and the normal fresh-session setup.
        openTable(inNewTab: table)
    }

    private func runCommandPaletteAction(_ action: CommandPaletteAction) {
        switch action {
        case .browseTable:
            beginCommandPaletteBrowse()
        case .recentTables:
            beginRecentTables()
        case .changeDatabase:
            beginChangeDatabaseInCurrentTab()
        case .changeTable:
            beginChangeTableInCurrentTab()
        case .refreshPage:
            refreshTable()
        case .reloadTables:
            if let database = selectedDatabase { loadTables(in: database, refresh: true) }
        case .refreshDatabaseCatalog:
            reloadDatabases()
        case .duplicateTab:
            duplicateActiveContext()
        case .newTab:
            addContext()
        case .clearFilters:
            clearFilter()
        case .exportTable:
            exportRequestedFromPalette = loadedSnapshot?.table
        case .openSettings:
            openSettingsRequest += 1
        case .openDiagnostics:
            openDiagnosticsRequest += 1
        }
    }

    /// Set when the palette asks for a full-table export; the shell presents
    /// its save panel and clears this.
    @Published public private(set) var exportRequestedFromPalette: ExplorerTable?
    /// Bumped when the palette asks for Settings; the app scene observes it.
    @Published public private(set) var openSettingsRequest = 0
    /// Bumped when the palette asks for the separate Diagnostics window; the
    /// app scene owns opening that window because it is a scene concern.
    @Published public private(set) var openDiagnosticsRequest = 0

    public func consumePaletteExportRequest() {
        exportRequestedFromPalette = nil
    }

    // MARK: Timestamp display modes

    /// Global default applied to every datetime column without a per-column
    /// override. Persisted like other durable settings.
    @Published public private(set) var defaultTimestampMode: TimestampDisplayMode = .relative
    private var timestampModeSaveTask: Task<Void, Never>?
    /// Per-column overrides keyed by "profile:database:table:column". They are
    /// session-lifetime by design: a column's mode is investigation context,
    /// not durable state.
    @Published public private(set) var timestampModes: [String: TimestampDisplayMode] = [:]
    @Published public private(set) var timestampInterpretations: [String: TimestampFormatter.Interpretation] = [:]

    public func setDefaultTimestampMode(_ mode: TimestampDisplayMode) {
        guard defaultTimestampMode != mode else { return }
        defaultTimestampMode = mode
        timestampModeSaveTask?.cancel()
        timestampModeSaveTask = Task { [client] in
            try? await Task.sleep(nanoseconds: 200_000_000)
            guard !Task.isCancelled else { return }
            try? await client.writeAppSetting(key: AppSettingKey.defaultTimestampMode, value: mode.rawValue)
        }
    }

    public func loadDefaultTimestampModePreference() async {
        guard
            let stored = try? await client.readAppSetting(key: AppSettingKey.defaultTimestampMode),
            let mode = TimestampDisplayMode(rawValue: stored)
        else { return }
        defaultTimestampMode = mode
    }

    public func setTimestampMode(
        _ mode: TimestampDisplayMode?,
        forColumn column: String,
        ofTable table: ExplorerTable
    ) {
        let key = Self.timestampKey(column: column, table: table)
        if let mode {
            timestampModes[key] = mode
        } else {
            timestampModes.removeValue(forKey: key)
        }
    }

    public func setTimestampInterpretation(
        _ interpretation: TimestampFormatter.Interpretation?,
        forColumn column: String,
        ofTable table: ExplorerTable
    ) {
        let key = Self.timestampKey(column: column, table: table)
        if let interpretation {
            timestampInterpretations[key] = interpretation
        } else {
            timestampInterpretations.removeValue(forKey: key)
        }
    }

    public func effectiveTimestampMode(
        forColumn column: String,
        ofTable table: ExplorerTable
    ) -> TimestampDisplayMode? {
        guard TimestampFormatter.kind(ofColumnType: columnType(of: column)) != nil else { return nil }
        return timestampModes[Self.timestampKey(column: column, table: table)] ?? defaultTimestampMode
    }

    public func effectiveTimestampInterpretation(
        forColumn column: String,
        ofTable table: ExplorerTable
    ) -> TimestampFormatter.Interpretation {
        timestampInterpretations[Self.timestampKey(column: column, table: table)] ?? .utc
    }

    static func timestampKey(column: String, table: ExplorerTable) -> String {
        "\(table.database.profileID):\(table.database.name):\(table.name):\(column)"
    }

    /// Bumped whenever rendered timestamp text may change without a snapshot
    /// change so the AppKit grid knows to reload visible cells.
    public func bumpTimestampDisplayGeneration() {
        timestampDisplayGeneration += 1
    }
    @Published public private(set) var timestampDisplayGeneration = 0

    private func columnType(of columnName: String) -> String {
        loadedColumnTypes[columnName] ?? queryColumnTypes[columnName] ?? ""
    }

    fileprivate func cachedTableCatalog(
        for database: ExplorerDatabase
    ) -> ExplorerCatalogResult<ExplorerTable>? {
        if let cached = client.cachedTables(in: database) { return cached }

        // A context can already be showing this database's table list even if
        // the shared catalog cache was evicted or an adapter did not retain
        // it. The palette must treat that visible, bounded list as warm too;
        // this fallback is synchronous and never turns a search or arrow key
        // into a database request.
        guard let context = contexts.first(where: { $0.selectedDatabase == database }) else {
            return nil
        }
        switch context.tablesState {
        case let .loaded(tables):
            return ExplorerCatalogResult(items: tables, hasMore: context.tableCatalogHasMore)
        case .empty:
            return ExplorerCatalogResult(items: [], hasMore: false)
        case .idle, .loading, .failed:
            return nil
        }
    }

    private func cachedDatabaseCatalog(
        profileID: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        client.cachedDatabases(profileID: profileID, query: "")
    }

    private func updateCommandPaletteResults(query text: String) {
        switch commandPaletteLayer {
        case .default:
            commandPaletteResults = defaultLayerResults(matching: text)
        case .connections:
            commandPaletteResults = connectionLayerResults(matching: text)
        case let .browseDatabases(profileID):
            commandPaletteResults = browseDatabaseLayerResults(profileID: profileID, matching: text)
        case let .browseTables(database):
            commandPaletteResults = browseTableLayerResults(for: database, matching: text)
        case .recentTables:
            commandPaletteResults = recentTablesLayerResults(matching: text)
        case .databases:
            commandPaletteResults = databaseLayerResults(matching: text)
        case let .tables(database):
            commandPaletteResults = tableLayerResults(for: database, matching: text)
        case .actions:
            commandPaletteResults = actionsLayerResults(matching: text)
        }
    }

    private func defaultLayerResults(matching query: String) -> CommandPaletteModel.RankedResults {
        var items: [CommandPaletteItem] = [
            CommandPaletteItem(
                id: "action:browseTable",
                title: CommandPaletteAction.browseTable.title,
                subtitle: CommandPaletteAction.browseTable.subtitle,
                destination: .action(.browseTable),
                recencyRank: -2,
                frequency: nil
            ),
            CommandPaletteItem(
                id: "action:recentTables",
                title: CommandPaletteAction.recentTables.title,
                subtitle: CommandPaletteAction.recentTables.subtitle,
                destination: .action(.recentTables),
                recencyRank: -1,
                frequency: nil
            ),
        ]

        guard selectedProfileID != nil else {
            return commandPaletteModel.rank(items, matching: query)
        }

        // Recent destinations come straight from F-017 history, newest first.
        for (rank, entry) in tableNavigationHistory.recentEntries().enumerated() where entry.contextID == activeContextID {
            items.append(CommandPaletteItem(
                id: "recent:\(entry.table.id)",
                title: entry.table.name,
                subtitle: "Recent · \(entry.table.database.name)",
                destination: .recentDestination(table: entry.table, contextID: entry.contextID),
                recencyRank: rank,
                frequency: nil
            ))
        }

        for context in contexts where context.selectedDatabase != nil {
            let title = context.title(profiles: profiles)
            items.append(CommandPaletteItem(
                id: "tab:\(context.id.uuidString)",
                title: title,
                subtitle: "Open tab",
                destination: .tab(contextID: context.id, title: title),
                recencyRank: context.id == activeContextID ? -1 : nil,
                frequency: nil
            ))
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    private func connectionLayerResults(matching query: String) -> CommandPaletteModel.RankedResults {
        let items = profiles.map { profile in
            CommandPaletteItem(
                id: "connection:\(profile.id)",
                title: profile.name,
                subtitle: "\(profile.host):\(profile.port) · \(profile.accessMode.displayName)",
                destination: .connection(profile)
            )
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    private func browseDatabaseLayerResults(
        profileID: String,
        matching query: String
    ) -> CommandPaletteModel.RankedResults {
        guard let cached = cachedDatabaseCatalog(profileID: profileID) else { return .empty }
        let items = cached.items.map { database in
            CommandPaletteItem(
                id: "browse-db:\(database.id)",
                title: database.name,
                subtitle: "Database",
                destination: .database(database)
            )
        }
        var ranked = commandPaletteModel.rank(items, matching: query)
        if cached.hasMore && !ranked.isTruncated && query.isEmpty {
            ranked = CommandPaletteModel.RankedResults(items: ranked.items, isTruncated: true)
        }
        return ranked
    }

    private func browseTableLayerResults(
        for database: ExplorerDatabase,
        matching query: String
    ) -> CommandPaletteModel.RankedResults {
        guard let cached = cachedTableCatalog(for: database) else { return .empty }
        let items = cached.items.map { table in
            CommandPaletteItem(
                id: "browse-table:\(table.id)",
                title: table.name,
                subtitle: "Table · \(database.name)",
                destination: .table(table)
            )
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    /// Durable visited tables, newest first. Each row matches the table,
    /// database, and connection names together so a fragment of any of the
    /// three narrows the list.
    private func recentTablesLayerResults(matching query: String) -> CommandPaletteModel.RankedResults {
        let items = availableRecentVisitedTables.enumerated().map { rank, entry in
            let profileName = profiles.first(where: { $0.id == entry.profileID })?.name ?? entry.profileID
            return CommandPaletteItem(
                id: "recent-table:\(entry.id)",
                title: entry.tableName,
                subtitle: "\(profileName) · \(entry.databaseName)",
                destination: .table(entry.table),
                recencyRank: rank,
                frequency: nil,
                searchText: "\(entry.tableName) \(entry.databaseName) \(profileName)"
            )
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    private func databaseLayerResults(matching query: String) -> CommandPaletteModel.RankedResults {
        guard
            let profileID = selectedProfileID,
            let cached = cachedDatabaseCatalog(profileID: profileID)
        else { return .empty }
        let items = cached.items.map { database in
            CommandPaletteItem(
                id: "db:\(database.name)",
                title: database.name,
                subtitle: "Database",
                destination: .database(database)
            )
        }
        var ranked = commandPaletteModel.rank(items, matching: query)
        // The warm-tables lookup consults the client cache, so run it only for
        // the bounded visible rows rather than every database per keystroke.
        ranked = CommandPaletteModel.RankedResults(
            items: ranked.items.map { item in
                guard case let .database(database) = item.destination,
                      cachedTableCatalog(for: database)?.items.isEmpty == false
                else { return item }
                return CommandPaletteItem(
                    id: item.id,
                    title: item.title,
                    subtitle: "Database · tables ready",
                    destination: item.destination,
                    recencyRank: item.recencyRank,
                    frequency: item.frequency,
                    searchText: item.searchText
                )
            },
            isTruncated: ranked.isTruncated
        )
        if cached.hasMore && ranked.isTruncated == false && query.isEmpty {
            ranked = CommandPaletteModel.RankedResults(items: ranked.items, isTruncated: true)
        }
        return ranked
    }

    private func tableLayerResults(
        for database: ExplorerDatabase,
        matching query: String
    ) -> CommandPaletteModel.RankedResults {
        guard let cached = cachedTableCatalog(for: database) else { return .empty }
        let key = RecentTablesKey(profileID: database.profileID, databaseName: database.name)
        let recentNames = recentTableNames[key] ?? []
        let items = cached.items.map { table -> CommandPaletteItem in
            let rank = recentNames.firstIndex(of: table.name).map { $0 + 1 }
            return CommandPaletteItem(
                id: "table:\(table.id)",
                title: table.name,
                subtitle: "Table · \(database.name)",
                destination: .table(table),
                recencyRank: rank,
                frequency: nil
            )
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    private func actionsLayerResults(matching query: String) -> CommandPaletteModel.RankedResults {
        let canChangeContext = selectedProfileID != nil && selectedDatabase != nil
        let actions = CommandPaletteAction.allCases.filter { action in
            switch action {
            case .changeDatabase, .changeTable: canChangeContext
            default: true
            }
        }
        let items = actions.map { action in
            CommandPaletteItem(
                id: "action:\(action.rawValue)",
                title: action.title,
                subtitle: action.subtitle,
                destination: .action(action)
            )
        }
        return commandPaletteModel.rank(items, matching: query)
    }

    // MARK: Session persistence and restore

    /// The startup behavior shown in Settings. Defaults to `.resume` until a
    /// stored preference says otherwise.
    @Published public private(set) var startupMode: StartupMode = .standard
    private var startupModeSaveTask: Task<Void, Never>?

    /// Loads the stored startup-mode preference once for the Settings pane.
    public func loadStartupModePreference() async {
        guard let stored = try? await client.readAppSetting(key: AppSettingKey.startupMode) else { return }
        if let mode = StartupMode(rawValue: stored) { startupMode = mode }
    }

    /// Persists the startup mode behind a short debounce so rapid toggles in
    /// Settings coalesce into one background write.
    public func setStartupMode(_ mode: StartupMode) {
        guard startupMode != mode else { return }
        startupMode = mode
        startupModeSaveTask?.cancel()
        startupModeSaveTask = Task { [client] in
            try? await Task.sleep(nanoseconds: 200_000_000)
            guard !Task.isCancelled else { return }
            try? await client.writeAppSetting(key: AppSettingKey.startupMode, value: mode.rawValue)
        }
    }

    /// Inclusive range accepted for the connect and query timeout
    /// preferences, matching the engine-side validation.
    public static let connectionTimeoutRangeSeconds: ClosedRange<Int> = 1...600

    /// The connect timeout shown in Settings, in seconds. Defaults to the
    /// connector's built-in default until a stored override says otherwise.
    @Published public private(set) var connectTimeoutSeconds: Int = 10
    /// The page/general query timeout shown in Settings, in seconds. Defaults
    /// to the connector's built-in default until a stored override says
    /// otherwise.
    @Published public private(set) var queryTimeoutSeconds: Int = 60
    private var connectTimeoutSaveTask: Task<Void, Never>?
    private var queryTimeoutSaveTask: Task<Void, Never>?

    /// Loads the stored connect/query timeout overrides once for the
    /// Settings pane. Missing or invalid stored values keep the default.
    public func loadConnectionTimeoutPreferences() async {
        if let stored = try? await client.readConnectTimeoutSeconds() {
            connectTimeoutSeconds = stored
        }
        if let stored = try? await client.readQueryTimeoutSeconds() {
            queryTimeoutSeconds = stored
        }
    }

    /// Persists the connect timeout behind a short debounce. `seconds` is
    /// clamped to `connectionTimeoutRangeSeconds` before it is shown or saved.
    public func setConnectTimeoutSeconds(_ seconds: Int) {
        let range = Self.connectionTimeoutRangeSeconds
        let clamped = min(max(seconds, range.lowerBound), range.upperBound)
        guard connectTimeoutSeconds != clamped else { return }
        connectTimeoutSeconds = clamped
        connectTimeoutSaveTask?.cancel()
        connectTimeoutSaveTask = Task { [client] in
            try? await Task.sleep(nanoseconds: 200_000_000)
            guard !Task.isCancelled else { return }
            try? await client.writeConnectTimeoutSeconds(clamped)
        }
    }

    /// Persists the page/general query timeout behind a short debounce.
    /// `seconds` is clamped to `connectionTimeoutRangeSeconds` before it is
    /// shown or saved.
    public func setQueryTimeoutSeconds(_ seconds: Int) {
        let range = Self.connectionTimeoutRangeSeconds
        let clamped = min(max(seconds, range.lowerBound), range.upperBound)
        guard queryTimeoutSeconds != clamped else { return }
        queryTimeoutSeconds = clamped
        queryTimeoutSaveTask?.cancel()
        queryTimeoutSaveTask = Task { [client] in
            try? await Task.sleep(nanoseconds: 200_000_000)
            guard !Task.isCancelled else { return }
            try? await client.writeQueryTimeoutSeconds(clamped)
        }
    }

    /// Serializes the navigation identity of every tab. Row data, filters,
    /// sort, and page state are intentionally excluded: restored tabs always
    /// re-query fresh server data.
    private func currentSavedSession() -> SavedSession {
        let tabs = contexts.map { context in
            SavedSessionTab(
                profileID: context.selectedProfileID ?? "",
                databaseName: context.selectedDatabase?.name,
                tableName: context.selectedTable?.name
            )
        }
        let activeIndex = contexts.firstIndex(where: { $0.id == activeContextID }) ?? 0
        return SavedSession(tabs: tabs, activeTabIndex: activeIndex)
    }

    /// Coalesces rapid navigation changes into one eventual background write.
    /// This never blocks the UI path; an immediate quit may lose the final
    /// write by design.
    func scheduleSessionSave() {
        guard !isRestoringSession else { return }
        sessionSaveTask?.cancel()
        sessionSaveTask = Task { [weak self, client] in
            try? await Task.sleep(nanoseconds: Self.sessionSaveDebounceNanoseconds)
            // Re-checked at fire time: a save scheduled before restore began
            // must not capture a snapshot whose tables are still resolving.
            guard !Task.isCancelled, let self, !self.isRestoringSession else { return }
            let session = self.currentSavedSession()
            guard session != self.lastPersistedSession else { return }
            self.lastPersistedSession = session
            guard let json = session.encodedJSON() else { return }
            try? await client.writeAppSetting(key: AppSettingKey.savedSession, value: json)
        }
    }

    /// Writes any state still pending behind a debounce immediately so an
    /// imminent quit cannot drop the latest changes.
    public func flushPendingSaves() async {
        recentTablesSaveTask?.cancel()
        sessionSaveTask?.cancel()
        timestampModeSaveTask?.cancel()
        startupModeSaveTask?.cancel()
        connectTimeoutSaveTask?.cancel()
        queryTimeoutSaveTask?.cancel()
        await recentTablesSaveTask?.value
        await sessionSaveTask?.value
        await timestampModeSaveTask?.value
        await startupModeSaveTask?.value
        await connectTimeoutSaveTask?.value
        await queryTimeoutSaveTask?.value

        let recentTables = RecentTablesSnapshot(
            entries: recentTableNames.map { key, names in
                RecentTablesEntry(profileID: key.profileID, databaseName: key.databaseName, tableNames: names)
            }
        )
        if let json = recentTables.encodedJSON() {
            lastPersistedRecentTables = recentTables
            try? await client.writeAppSetting(key: AppSettingKey.recentTables, value: json)
        }

        await quickConnectSaveTask?.value
        await recentVisitedSaveTask?.value

        // Quitting mid-restore keeps the last complete snapshot on disk. The
        // in-flight one has not resolved its saved tables yet, so writing it
        // would drop them on the next launch.
        let session = currentSavedSession()
        if !isRestoringSession, session != lastPersistedSession {
            lastPersistedSession = session
            if let json = session.encodedJSON() {
                try? await client.writeAppSetting(key: AppSettingKey.savedSession, value: json)
            }
        }

        try? await client.writeAppSetting(key: AppSettingKey.defaultTimestampMode, value: defaultTimestampMode.rawValue)
        try? await client.writeAppSetting(key: AppSettingKey.startupMode, value: startupMode.rawValue)
        try? await client.writeConnectTimeoutSeconds(connectTimeoutSeconds)
        try? await client.writeQueryTimeoutSeconds(queryTimeoutSeconds)
    }

    /// Restores the previous session's tabs when startup mode is `resume`
    /// (the default). Connections, catalogs, and table pages are re-fetched
    /// from the server, so no stale records are ever displayed.
    public func restoreLastSessionIfEnabled() async {
        if case .failed = profilesState { return }
        async let storedModeRead = client.readAppSetting(key: AppSettingKey.startupMode)
        async let savedSessionRead = client.readAppSetting(key: AppSettingKey.savedSession)
        let storedMode = try? await storedModeRead
        let mode = storedMode.flatMap(StartupMode.init(rawValue:)) ?? StartupMode.standard
        guard mode == .resume else { return }
        guard let json = try? await savedSessionRead,
              let saved = SavedSession.decode(json)
        else { return }

        isRestoringSession = true
        defer {
            isRestoringSession = false
            lastPersistedSession = currentSavedSession()
            scheduleSessionSave()
        }

        Self.logger.notice("session_restore tabs=\(saved.tabs.count, privacy: .public)")
        let restored = saved.tabs.map { tab in
            restoredContext(for: tab)
        }
        contexts = restored
        activeContextID = restored[saved.activeTabIndex].id
        resetActiveBrowse()
        observeActiveContext()

        // Tabs restore concurrently. Each tab's catalog waits and page load
        // suspend off the main actor, so total ready time approaches the
        // slowest tab instead of the sum of all tabs.
        let restoreStartedAt = Date()
        await withTaskGroup(of: Void.self) { group in
            for (index, context) in restored.enumerated() where !saved.tabs[index].isBlank {
                let tab = saved.tabs[index]
                group.addTask { [weak self] in
                    await self?.restore(tab: tab, into: context)
                }
            }
        }
        // One fire-and-forget summary per restore: tab count plus duration.
        // Buffered engine-side with the debounced saver; never blocks restore.
        let restoredTabs = saved.tabs.filter { !$0.isBlank }.count
        let restoreMs = Int(Date().timeIntervalSince(restoreStartedAt) * 1_000)
        Task { [client] in
            try? await client.recordSessionRestoreSummary(tabCount: restoredTabs, durationMs: restoreMs)
        }
    }

    private func restoredContext(for tab: SavedSessionTab) -> ExplorerContextViewModel {
        let context = ExplorerContextViewModel(client: client)
        context.updateProfiles(profiles)
        if let profile = profiles.first(where: { $0.id == tab.profileID }) {
            context.select(profile: profile, force: true)
        } else {
            context.prepareBlankContext()
        }
        return context
    }

    /// Reconnects one restored tab: waits for its already-started catalog
    /// loads, then re-selects the saved database and table. All tabs' network
    /// work overlaps because each context started fetching when it was built.
    private func restore(tab: SavedSessionTab, into context: ExplorerContextViewModel) async {
        await context.waitForDatabaseCatalog()
        guard context.selectDatabase(named: tab.databaseName ?? "") else { return }
        await context.waitForTableCatalog()
        guard let table = context.selectTable(named: tab.tableName ?? "") else { return }
        // A user can switch tabs while restoration is waiting on a catalog.
        // Decide which presentation path to use at completion time, not only
        // from the startup active index. Otherwise a tab activated during its
        // restore keeps the blank “Choose a table” state after its context has
        // selected the saved table.
        if activeContextID == context.id {
            // Loads the page through the normal retained-session path; the
            // Rust session cache is empty after a restart, so this runs a
            // fresh query. This check is deliberately dynamic: the user may
            // have switched tabs while this tab's catalogs were loading.
            restoreActiveTable()
        } else {
            warmRestoredTable(table: table, contextID: context.id)
        }
    }

    /// Pre-runs a restored background tab's first page through its Rust
    /// session so switching to it later needs no refetch.
    private func warmRestoredTable(table: ExplorerTable, contextID: UUID) {
        let sessionID = contextID.uuidString
        let request = ExplorerTableBrowseRequest(offset: 0, pageSize: Self.defaultPageSize)
        Task { [client] in
            _ = try? await client.browse(table: table, request: request, sessionID: sessionID, refresh: false)
        }
    }

    private func loadPage(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) {
        pageTask?.cancel()
        lastBrowseAttempt = BrowseAttempt(table: table, request: request, refresh: refresh)
        retainedDataError = nil
        // Kickoff stamp for the save gate. A full-pane load also stamps the
        // escape timer; a refresh keeps the old page and its Stop affordance.
        lastBrowseStartedAt = .now
        let escapeStart: Date? = displaysSnapshotForTable(table) ? nil : .now
        if tableLoadStartedAt != escapeStart { tableLoadStartedAt = escapeStart }
        let sessionID = activeContext.id.uuidString
        // Explicit refreshes always fetch, so raise the strip synchronously.
        // Setting it inside the task races the fetch and fast pages would
        // never paint any feedback.
        let stripGeneration: Int?
        if refresh, displaysSnapshotForTable(table) {
            refreshStripGeneration &+= 1
            refreshStripShownAt = .now
            isTableRefreshInFlight = true
            stripGeneration = refreshStripGeneration
        } else {
            stripGeneration = nil
        }
        pageTask = Task { [weak self, client] in
            guard let self else { return }
            guard !Task.isCancelled else { return }
            if !refresh, let retained = await self.retainedSnapshotIfCurrent(
                table: table,
                request: request,
                sessionID: sessionID
            ) {
                // The engine still holds this exact page and the UI already
                // displays it: skip the FFI transfer and any state churn.
                guard !Task.isCancelled else { return }
                self.resetRowDetailState()
                // Re-assigning the identical page would still invalidate the
                // whole shell; only publish when a different page is shown.
                if !self.displaysExactLoad(of: retained) { self.tableState = .loaded(retained) }
                return
            }
            // A cancel that lands between the synchronous strip raise above
            // and this first suspension must win: never re-raise progress or
            // replace the displayed page for a superseded request.
            guard !Task.isCancelled else { return }
            if self.displaysSnapshotForTable(table) {
                self.isTableRefreshInFlight = true
            } else {
                self.tableState = .loading
            }
            do {
                let snapshot = try await client.browse(
                    table: table,
                    request: request,
                    sessionID: sessionID,
                    refresh: refresh
                )
                guard !Task.isCancelled, self.selectedTable == table else { return }
                if self.activeContext.selectedProfileID != nil {
                    self.activeContext.markConnected()
                }
                self.installSnapshot(table: table, request: request, snapshot: snapshot)
                self.clearRefreshStrip(generation: stripGeneration)
                self.installDefaultFilterRowIfNeeded(columns: snapshot.columns)
            } catch {
                guard !Task.isCancelled, self.selectedTable == table else { return }
                if let clientError = error as? ExplorerClientError, case .connection = clientError {
                    self.activeContext.markDisconnected()
                }
                self.finishFailedBrowse(table: table, message: self.message(for: error), stripGeneration: stripGeneration)
            }
        }
    }

    /// Clears the refresh strip, keeping it visible for at least
    /// `refreshStripMinimumDuration` so fast pages still animate feedback. A
    /// nil generation means the strip was never raised for this load.
    private func clearRefreshStrip(generation: Int?) {
        guard let generation else {
            isTableRefreshInFlight = false
            return
        }
        let elapsed = Date().timeIntervalSince(refreshStripShownAt ?? .distantPast)
        let remaining = Self.refreshStripMinimumDuration - elapsed
        guard remaining > 0 else {
            if generation == refreshStripGeneration { isTableRefreshInFlight = false }
            return
        }
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(Int(remaining * 1_000)))
            guard let self else { return }
            guard generation == self.refreshStripGeneration else { return }
            self.isTableRefreshInFlight = false
        }
    }

    /// Cheap identity check (no cell walk): one fetch stamps a unique
    /// `loadedAt`, and a retained page is the same object graph as displayed.
    private func displaysExactLoad(of snapshot: ExplorerTableSnapshot) -> Bool {
        guard case let .loaded(shown) = tableState else { return false }
        return shown.isSameLoad(as: snapshot)
    }

    private func displaysSnapshotForTable(_ table: ExplorerTable) -> Bool {
        guard case let .loaded(snapshot) = tableState else { return false }
        return snapshot.table == table
    }

    /// A failed re-read of a displayed page keeps that page installed so the
    /// investigation context is never destroyed by a transient error; the
    /// shell surfaces `retainedDataError` as a banner instead.
    private func finishFailedBrowse(table: ExplorerTable, message: String, stripGeneration: Int? = nil) {
        clearRefreshStrip(generation: stripGeneration)
        // A failed load never earns its armed preference save, and a table
        // that never displayed drops its deferred visit recording.
        pendingPreferenceSave = false
        clearTableLoadTimer()
        if pendingDurableVisit == table { pendingDurableVisit = nil }
        if displaysSnapshotForTable(table) {
            retainedDataError = message
        } else {
            tableState = .failed(message)
            invalidateRowCount()
        }
    }

    public func dismissRetainedDataError() {
        retainedDataError = nil
    }

    /// Returns a retained snapshot when the engine's session cache confirms it
    /// is still the exact page for `request`. The probe transfers a generation
    /// token instead of the full page, so revisiting an unchanged table costs
    /// no serialization on either side of the boundary.
    private func retainedSnapshotIfCurrent(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String
    ) async -> ExplorerTableSnapshot? {
        let key = RetainedSnapshotKey(contextID: activeContextID, table: table)
        guard let retained = retainedSnapshots[key], retained.request == request else { return nil }
        let generation = try? await client.probeTableSession(
            sessionID: sessionID,
            table: table,
            request: request
        )
        guard let generation, generation == retained.snapshot.schemaGeneration else { return nil }
        touchRetainedSnapshot(table)
        return retained.snapshot
    }

    /// Swaps a freshly fetched page into the UI and computes the visual diff
    /// against the previous page when (and only when) the identical browse
    /// request produced both pages. The diff runs on the cooperative pool;
    /// only its small result crosses back to the main actor.
    private func installSnapshot(table: ExplorerTable, request: ExplorerTableBrowseRequest, snapshot: ExplorerTableSnapshot) {
        resetRowDetailState()
        // Any fresh server page discards an ephemeral current-page order and
        // shows natural server order; database sorts arrive already ordered.
        localSortOriginalCells = nil
        sortScope = .database
        sortColumn = request.sort?.column ?? ""
        sortDirection = request.sort?.direction ?? .ascending
        let previous = previousPageForDiff
        let diffBase = previous?.snapshot
        let canDiff = SnapshotDiffer.requestsMatch(
            previous?.request,
            request,
            table: previous?.table,
            table: table
        )
        tableState = .loaded(snapshot)
        refreshRowCount(table: table, request: request)
        retainSnapshot(table: table, request: request, snapshot: snapshot)
        // Post-install quality-of-life work: the page is on screen, so the
        // save gate, visit recording, and estimate can no longer cost the load.
        clearTableLoadTimer()
        maybePersistBrowsePreference()
        consumePendingDurableVisit(table: table)
        guard canDiff, let diffBase else {
            previousPageForDiff = (table, request, snapshot)
            snapshotDiffGeneration &+= 1
            snapshotDiff = nil
            return
        }
        previousPageForDiff = (table, request, snapshot)
        snapshotDiffGeneration &+= 1
        let generation = snapshotDiffGeneration
        Task.detached { [weak self] in
            let computed = SnapshotDiffer.diff(previous: diffBase, current: snapshot)
            await MainActor.run { [weak self] in
                guard
                    let self,
                    generation == self.snapshotDiffGeneration,
                    self.selectedTable == table,
                    self.displaysExactLoad(of: snapshot)
                else { return }
                self.snapshotDiff = computed
            }
        }
    }

    private var rowCountTask: Task<Void, Never>?
    private var countedRowCountKey: RowCountKey?
    /// Per filtered-set estimate cache so tab switches restore the footer
    /// synchronously instead of re-running EXPLAIN and flashing a pending
    /// state for a value already seen this session.
    private var cachedRowCounts: [RowCountKey: ExplorerRowCount] = [:]
    private var exactRowCountTask: Task<Void, Never>?
    private var exactCountedRowCountKey: RowCountKey?
    /// True while the user's explicit "Get exact count" request is in flight.
    /// The footer keeps showing the estimate meanwhile; the flag only drives
    /// the button's disabled/spinner presentation.
    @Published public private(set) var isResolvingExactCount = false

    /// Starts, or reuses, the estimated total for the request just displayed.
    ///
    /// The estimate describes the filtered set, so paging and re-sorting the
    /// same filters reuse the value already on screen instead of re-querying.
    /// Any other change cancels the in-flight estimate first — and any
    /// in-flight exact count, whose result would describe a superseded
    /// filtered set. A superseded result must never land next to a newer page.
    private func refreshRowCount(table: ExplorerTable, request: ExplorerTableBrowseRequest) {
        let key = RowCountKey(table: table, filters: request.filters)
        if key == countedRowCountKey, case .available = rowCountState { return }
        // A tab revisit already knows this filtered set's estimate. Restore
        // it synchronously so the footer never flashes pending for a value
        // already seen, and skip the EXPLAIN round trip entirely.
        if let cached = cachedRowCounts[key] {
            rowCountTask?.cancel()
            cancelExactRowCount()
            countedRowCountKey = key
            if rowCountState != .available(cached) {
                rowCountState = .available(cached)
            }
            return
        }

        rowCountTask?.cancel()
        cancelExactRowCount()
        countedRowCountKey = key
        rowCountState = .pending
        rowCountTask = Task { [weak self] in
            guard let self else { return }
            let outcome = try? await self.client.estimateRowCount(table: table, request: request)
            guard !Task.isCancelled else { return }
            await MainActor.run { [weak self] in
                guard let self, self.countedRowCountKey == key else { return }
                if let outcome {
                    self.cachedRowCounts[key] = outcome
                }
                self.rowCountState = outcome.map { .available($0) } ?? .unavailable
            }
        }
    }

    /// Measures the current filtered set on the user's explicit request and
    /// replaces the footer estimate with the outcome.
    ///
    /// Runs only from the footer's "Get exact count" action, never
    /// automatically: the measured `COUNT(*)` is what the estimate-first
    /// default exists to avoid. A superseded or cancelled request leaves the
    /// estimate on screen. When the server still answers with an estimate
    /// (the set exceeds its exact-count limit) that fresher estimate replaces
    /// the old one instead.
    public func requestExactRowCount() {
        guard let key = countedRowCountKey, rowCountState.offersExactCount else { return }
        if key == exactCountedRowCountKey, isResolvingExactCount { return }
        exactRowCountTask?.cancel()
        exactCountedRowCountKey = key
        isResolvingExactCount = true
        let table = key.table
        let client = self.client
        // The request carries the filters, never the page: rebuild it from the
        // key so the exact count cannot drift from the displayed estimate.
        let request = ExplorerTableBrowseRequest(filters: key.filters)
        exactRowCountTask = Task { [weak self] in
            guard let self else { return }
            let outcome = try? await client.rowCount(table: table, request: request)
            guard !Task.isCancelled else { return }
            await MainActor.run { [weak self] in
                guard let self, self.countedRowCountKey == key else { return }
                self.isResolvingExactCount = false
                if let outcome {
                    self.rowCountState = .available(outcome)
                }
            }
        }
    }

    private func cancelExactRowCount() {
        exactRowCountTask?.cancel()
        exactRowCountTask = nil
        exactCountedRowCountKey = nil
        if isResolvingExactCount { isResolvingExactCount = false }
    }

    /// Drops any count so a stale total cannot outlive the page it described.
    private func invalidateRowCount() {
        rowCountTask?.cancel()
        rowCountTask = nil
        countedRowCountKey = nil
        cancelExactRowCount()
        rowCountState = .unavailable
    }

    private func reloadFirstPage(refresh: Bool = false) {
        guard let table = selectedTable else { return }
        clearDiffHighlighting()
        loadPage(table: table, request: browseRequest(offset: 0), refresh: refresh)
    }

    private func browseRequest(offset: Int) -> ExplorerTableBrowseRequest {
        let databaseSort: ExplorerTableSort? =
            (sortColumn.isEmpty || sortScope != .database)
            ? nil
            : ExplorerTableSort(column: sortColumn, direction: sortDirection)
        return ExplorerTableBrowseRequest(
            offset: offset,
            pageSize: browsePageSize,
            sort: databaseSort,
            filters: activeFilters
        )
    }

    private func preparedFilters() -> [ExplorerTableFilter]? {
        do {
            return try draftFilters()
        } catch let error as FilterDraftError {
            filterValidationMessage = switch error {
            case .missingColumn: "Choose a column to filter."
            case .unsupportedOperator: "Choose an operator supported by this column."
            case .missingValue: "Enter a filter value."
            case .missingSecondValue: "Enter both range values."
            }
            return nil
        } catch {
            filterValidationMessage = "Enter a filter value."
            return nil
        }
    }

    /// The enabled rows as a request, without touching `filterValidationMessage`.
    /// Lets refresh, auto-refresh, and hold checks read drafts on every
    /// keystroke without flashing validation errors mid-edit.
    private func draftFilters() throws -> [ExplorerTableFilter] {
        var filters: [ExplorerTableFilter] = []
        for row in filterRows where row.isEnabled {
            guard !row.column.isEmpty else { throw FilterDraftError.missingColumn }
            let column = loadedSnapshot?.columns.first { $0.name == row.column }
            guard CellFilterActions.availableOperators(for: column).contains(row.operator) else {
                throw FilterDraftError.unsupportedOperator
            }
            let value = row.value.trimmingCharacters(in: .whitespacesAndNewlines)
            if row.operator.requiresValue, value.isEmpty { throw FilterDraftError.missingValue }
            let secondValue = row.secondValue.trimmingCharacters(in: .whitespacesAndNewlines)
            if row.operator.requiresSecondValue, secondValue.isEmpty { throw FilterDraftError.missingSecondValue }
            let executedValue: String
            if row.operator == .inList || row.operator == .notInList {
                // Datetime entry is converted per list item: a whole-list
                // string never parses as one timestamp, and canonical forms
                // contain neither commas nor quotes, so a plain split is exact.
                executedValue = value
                    .split(separator: ",")
                    .map { timestampFilterValue(forColumn: row.column, enteredValue: $0.trimmingCharacters(in: .whitespacesAndNewlines)) }
                    .joined(separator: ", ")
            } else {
                executedValue = timestampFilterValue(forColumn: row.column, enteredValue: value)
            }
            let executedSecondValue = timestampFilterValue(forColumn: row.column, enteredValue: secondValue)
            filters.append(ExplorerTableFilter(
                column: row.column,
                operator: row.operator,
                value: row.operator.requiresValue ? executedValue : nil,
                secondValue: row.operator.requiresSecondValue ? executedSecondValue : nil
            ))
        }
        return filters
    }

    /// Datetime filter fields accept local input; the executed predicate uses
    /// the column's canonical form. The chip keeps what the user typed.
    private func timestampFilterValue(forColumn columnName: String, enteredValue: String) -> String {
        guard let table = loadedSnapshot?.table else { return enteredValue }
        guard effectiveTimestampMode(forColumn: columnName, ofTable: table) != nil else {
            return enteredValue
        }
        let kind = TimestampFormatter.kind(ofColumnType: columnType(of: columnName)) ?? .dateTime
        return TimestampFormatter().canonicalFilterValue(
            fromEnteredText: enteredValue,
            columnKind: kind
        )
    }

    private func resetActiveBrowse(preservingTableState: Bool = false) {
        pageTask?.cancel()
        overviewTask?.cancel()
        tableReopenTask?.cancel()
        cellUpdateGeneration &+= 1
        cellEditState = .idle
        refreshStripGeneration &+= 1
        refreshStripShownAt = nil
        isTableRefreshInFlight = false
        retainedDataError = nil
        clearTableLoadTimer()
        resetRowDetailState()
        selectedTable = nil
        if !preservingTableState {
            tableState = .idle
            invalidateRowCount()
        }
        tableOverviewState = .idle
        lastBrowseAttempt = nil
        previousPageForDiff = nil
        clearDiffHighlighting()
        resetBrowseControls()
        // `selectedTable` is already nil, so `resetBrowseControls` has no entry
        // to retire. The armed interval belongs to the table being abandoned,
        // so it is dropped without being recorded anywhere. Recorded cadences
        // survive: the tab keeps its own interval when it is reactivated.
        if isAutoRefreshIntervalOwnedBySelection { disarmAutoRefreshInterval() }
    }

    private func restoreActiveTable() {
        guard let table = activeContext.selectedTable, table.database == activeContext.selectedDatabase else { return }
        if selectedTable != table {
            restoreAutoRefreshInterval(for: table)
            selectedTable = table
        }
        noteVisibleTableChange(to: table)
        loadTableSession(table: table)
    }

    private func loadTableSession(table: ExplorerTable) {
        pageTask?.cancel()
        refreshStripGeneration &+= 1
        refreshStripShownAt = nil
        if isTableRefreshInFlight { isTableRefreshInFlight = false }
        if retainedDataError != nil { retainedDataError = nil }
        resetRowDetailState()
        // Kickoff stamp for the save gate. "Open without saved filters"
        // forces a fresh load even when this tab retains a page.
        lastBrowseStartedAt = .now
        let bypassesPreference = pendingBypassPreferenceTable == table
        let sessionID = activeContext.id.uuidString
        // A tab revisit already has the last page in the UI-owned retention
        // cache. Install it before starting the async session probe so the
        // tab switch never passes through `.idle`/`.loading` just to redraw
        // data we already have. The probe below still verifies that the Rust
        // session is current; a stale hit is refreshed in place.
        let retainedKey = RetainedSnapshotKey(contextID: activeContextID, table: table)
        let locallyRetained = bypassesPreference ? nil : retainedSnapshots[retainedKey]
        if let locallyRetained {
            clearTableLoadTimer()
            restoreBrowseControls(from: locallyRetained.request)
            // Mirrors the engine-restore path: an unfiltered request carries
            // no filter rows, so reseed the default row now instead of after
            // the async probe, or the filter bar collapses for a moment.
            installDefaultFilterRowIfNeeded(columns: locallyRetained.snapshot.columns)
            lastBrowseAttempt = BrowseAttempt(
                table: table,
                request: locallyRetained.request,
                refresh: false
            )
            previousPageForDiff = (table, locallyRetained.request, locallyRetained.snapshot)
            clearDiffHighlighting()
            if tableState != .loaded(locallyRetained.snapshot) {
                tableState = .loaded(locallyRetained.snapshot)
            }
            refreshRowCount(table: table, request: locallyRetained.request)
            touchRetainedSnapshot(table)
            consumePendingDurableVisit(table: table)
        } else {
            // There is no UI-owned page for this tab. Replace any page left
            // by the previous tab immediately so it cannot be mistaken for
            // the destination table while the async restore/fetch runs.
            // Browse controls are reset here (not on the retained fast path)
            // so a first-open tab never inherits the previous tab's filters.
            // A duplicate's true-copy request is reinstalled after the reset.
            previousPageForDiff = nil
            clearDiffHighlighting()
            resetBrowseControls()
            if let dup = pendingDuplicateRequest, dup.table == table {
                restoreBrowseControls(from: dup.request)
                if browsePageSize != dup.request.pageSize { browsePageSize = dup.request.pageSize }
            }
            tableLoadStartedAt = .now
            tableState = .loading
        }
        let retainedRequest = locallyRetained?.request
        pageTask = Task { [weak self, client] in
            guard let self else { return }
            guard !Task.isCancelled else { return }
            if !bypassesPreference,
               let retainedRequest,
               let retained = await self.retainedSnapshotIfCurrent(
                   table: table,
                   request: retainedRequest,
                   sessionID: sessionID
               ) {
                // The engine confirms the displayed snapshot is still the exact
                // first page for the current controls: no transfer needed.
                guard !Task.isCancelled else { return }
                if self.tableState != .loaded(retained) {
                    self.tableState = .loaded(retained)
                }
                self.clearTableLoadTimer()
                self.consumePendingDurableVisit(table: table)
                return
            }
            guard !Task.isCancelled else { return }
            if locallyRetained != nil, self.displaysSnapshotForTable(table) {
                self.isTableRefreshInFlight = true
            }
            do {
                if !bypassesPreference,
                   let cached = try await client.restoreTableSession(sessionID: sessionID, table: table) {
                    guard !Task.isCancelled, self.selectedTable == table else { return }
                    self.isTableRefreshInFlight = false
                    self.clearTableLoadTimer()
                    self.restoreBrowseControls(from: cached.request)
                    self.lastBrowseAttempt = BrowseAttempt(
                        table: table,
                        request: cached.request,
                        refresh: false
                    )
                    self.previousPageForDiff = (table, cached.request, cached.snapshot)
                    self.clearDiffHighlighting()
                    self.tableState = .loaded(cached.snapshot)
                    self.refreshRowCount(table: table, request: cached.request)
                    self.retainSnapshot(table: table, request: cached.request, snapshot: cached.snapshot)
                    self.installDefaultFilterRowIfNeeded(columns: cached.snapshot.columns)
                    self.consumePendingDurableVisit(table: table)
                    return
                }

                // Fresh open (no retained session): restore the durable
                // per-table preference before issuing the first page so the
                // request itself carries the previously applied filters and
                // sort. A stored preference always suppresses the seeded
                // default row and heuristic default sort for this open.
                // A duplicate's true-copy request and the
                // open-without-filters bypass both skip the preference read.
                var restoredPreference = false
                if let dup = self.pendingDuplicateRequest, dup.table == table {
                    self.pendingDuplicateRequest = nil
                    guard !Task.isCancelled, self.selectedTable == table else { return }
                    self.restoreBrowseControls(from: dup.request)
                    if self.browsePageSize != dup.request.pageSize { self.browsePageSize = dup.request.pageSize }
                    restoredPreference = !dup.request.filters.isEmpty
                } else if self.pendingBypassPreferenceTable == table {
                    self.pendingBypassPreferenceTable = nil
                } else {
                    if self.pendingBypassPreferenceTable != nil { self.pendingBypassPreferenceTable = nil }
                    if let preference = try? await client.readTableBrowsePreference(
                        profileID: table.database.profileID,
                        database: table.database.name,
                        table: table.name
                    ) {
                        guard !Task.isCancelled, self.selectedTable == table else { return }
                        self.applyDurablePreference(preference)
                        restoredPreference = true
                    }
                }

                let request = self.browseRequest(offset: 0)
                self.lastBrowseAttempt = BrowseAttempt(table: table, request: request, refresh: false)
                let snapshot = try await client.browse(
                    table: table,
                    request: request,
                    sessionID: sessionID,
                    refresh: false
                )
                guard !Task.isCancelled, self.selectedTable == table else { return }
                if self.activeContext.selectedProfileID != nil {
                    self.activeContext.markConnected()
                }
                self.previousPageForDiff = (table, request, snapshot)
                self.clearDiffHighlighting()
                self.tableState = .loaded(snapshot)
                self.retainSnapshot(table: table, request: request, snapshot: snapshot)
                // Post-install quality-of-life work only: the estimate, the
                // save gate, and visit recording start after the page shows,
                // never beside the query, so the page holds the full pool.
                self.clearTableLoadTimer()
                self.refreshRowCount(table: table, request: request)
                self.maybePersistBrowsePreference()
                self.consumePendingDurableVisit(table: table)
                if !restoredPreference {
                    self.installDefaultFilterRowIfNeeded(columns: snapshot.columns)
                }
            } catch {
                guard !Task.isCancelled, self.selectedTable == table else { return }
                if let clientError = error as? ExplorerClientError, case .connection = clientError {
                    self.activeContext.markDisconnected()
                }
                self.pendingPreferenceSave = false
                self.clearTableLoadTimer()
                if self.pendingDurableVisit == table { self.pendingDurableVisit = nil }
                self.tableState = .failed(self.message(for: error))
                self.invalidateRowCount()
            }
        }
    }

    private func restoreBrowseControls(from request: ExplorerTableBrowseRequest) {
        // Tab switches reinstall the destination tab's request synchronously.
        // Every redundant publish re-evaluates the filter bar, toolbar, and
        // grid body, so values that already match are left untouched.
        if browsePageSize != request.pageSize { browsePageSize = request.pageSize }
        let sortColumnValue = request.sort?.column ?? ""
        if sortColumn != sortColumnValue { sortColumn = sortColumnValue }
        let sortDirectionValue = request.sort?.direction ?? .ascending
        if sortDirection != sortDirectionValue { sortDirection = sortDirectionValue }
        if sortScope != .database { sortScope = .database }
        localSortOriginalCells = nil
        if activeFilters != request.filters { activeFilters = request.filters }
        // Reinstalling identical rows with fresh ids destroys the focused
        // value editor and drops keyboard focus, which breaks copy → switch
        // table → paste. Revisits routinely reinstall twice (retained snapshot
        // first, session restore second), so when the effective rows are
        // unchanged the existing identities are kept and only the selection
        // is repaired.
        let rebuilt = request.filters.map {
            ExplorerFilterRow(
                isEnabled: true,
                column: $0.column,
                operator: $0.operator,
                value: $0.value ?? "",
                secondValue: $0.secondValue ?? ""
            )
        }
        if rebuilt.map(\.contentKey) == filterRows.map(\.contentKey) {
            if selectedFilterRowID == nil || !filterRows.contains(where: { $0.id == selectedFilterRowID }) {
                if selectedFilterRowID != autoSelectableFilterRowID { selectedFilterRowID = autoSelectableFilterRowID }
            }
        } else {
            filterRows = rebuilt
            if selectedFilterRowID != autoSelectableFilterRowID { selectedFilterRowID = autoSelectableFilterRowID }
        }
        if filterValidationMessage != nil { filterValidationMessage = nil }
        syncAutoRefreshFilterHold()
    }

    /// Installs a durable per-table preference as the applied browse state.
    private func applyDurablePreference(_ preference: ExplorerTableBrowsePreference) {
        sortColumn = preference.sort?.column ?? ""
        sortDirection = preference.sort?.direction ?? .ascending
        sortScope = .database
        localSortOriginalCells = nil
        activeFilters = preference.filters
        filterRows = preference.filters.map {
            ExplorerFilterRow(
                isEnabled: true,
                column: $0.column,
                operator: $0.operator,
                value: $0.value ?? "",
                secondValue: $0.secondValue ?? ""
            )
        }
        selectedFilterRowID = autoSelectableFilterRowID
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
    }

    /// Clears the escape timer without publishing when already clear, so tab
    /// switches between settled pages cost no extra body evaluation.
    private func clearTableLoadTimer() {
        if tableLoadStartedAt != nil { tableLoadStartedAt = nil }
    }

    /// Lands the armed preference save when the installing load earned it: a
    /// fresh server success within the threshold. Cache hits never arm, and
    /// cancelled, failed, timed-out, or slow loads clear the flag elsewhere,
    /// so this is the single write point for durable browse preferences.
    private func maybePersistBrowsePreference() {
        guard pendingPreferenceSave else { return }
        pendingPreferenceSave = false
        guard let startedAt = lastBrowseStartedAt,
              Date().timeIntervalSince(startedAt) <= durablePreferenceSaveThreshold
        else { return }
        persistBrowsePreference()
    }

    /// Records the deferred durable visit once the table's page installs.
    /// A table that never displays (failure, cancel, supersede) drops it.
    private func consumePendingDurableVisit(table: ExplorerTable) {
        guard pendingDurableVisit == table else { return }
        pendingDurableVisit = nil
        recordRecentQuickConnect(table)
        recordRecentVisitedTable(table)
        recordRecentTable(table)
    }

    /// Slow-load escape: abandons the in-flight load and opens the table's
    /// default unfiltered first page for this view only. Never persists and
    /// never touches the saved preference.
    public func cancelAndLoadWithoutFilters() {
        guard let table = selectedTable else { return }
        cancelTableLoad()
        sortColumn = ""
        sortDirection = .ascending
        sortScope = .database
        localSortOriginalCells = nil
        activeFilters = []
        filterRows = []
        selectedFilterRowID = nil
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
        clearDiffHighlighting()
        loadPage(table: table, request: ExplorerTableBrowseRequest(offset: 0, pageSize: browsePageSize), refresh: false)
    }

    /// True while the last load attempt carried filters or a sort, so the
    /// failed pane can offer "Retry without filters" next to Retry.
    public var canRetryWithoutFilters: Bool {
        guard let attempt = lastBrowseAttempt, selectedTable == attempt.table else { return false }
        return !attempt.request.filters.isEmpty || attempt.request.sort != nil
    }

    /// Failed-pane escape: re-runs the current table unfiltered. Like the
    /// loading-pane escape, this view-only load never persists.
    public func retryWithoutFilters() {
        guard selectedTable != nil, canRetryWithoutFilters else { return }
        cancelAndLoadWithoutFilters()
    }

    /// Opens a table while skipping its saved preference for one fresh load.
    /// Plain selection still restores saved filters; this is the explicit out.
    /// The flag goes up before `select` so the session kickoff (which runs
    /// synchronously inside it) already honors the bypass.
    public func openTableWithoutSavedFilters(_ table: ExplorerTable) {
        guard selectedDatabase == nil || table.database == selectedDatabase else { return }
        pendingBypassPreferenceTable = table
        select(table: table)
    }

    /// Replaces a table's saved preference with empty, leaving the live
    /// session (filters, page, sort) untouched.
    public func forgetSavedFilters(_ table: ExplorerTable) {
        let client = client
        Task {
            try? await client.saveTableBrowsePreference(
                profileID: table.database.profileID,
                database: table.database.name,
                table: table.name,
                preference: ExplorerTableBrowsePreference(filters: [], sort: nil)
            )
        }
    }

    /// Saves the applied filters and sort as the table's durable preference.
    /// Writes are serialized so rapid successive applies cannot land out of
    /// order; failures are silent because the session cache still covers this
    /// session's revisits. Only called via `maybePersistBrowsePreference`.
    private func persistBrowsePreference() {
        guard let table = selectedTable else { return }
        // Current-page sorts are ephemeral and never persisted.
        let durableSort: ExplorerTableSort? =
            (sortColumn.isEmpty || sortScope != .database)
            ? nil
            : ExplorerTableSort(column: sortColumn, direction: sortDirection)
        let preference = ExplorerTableBrowsePreference(
            filters: activeFilters,
            sort: durableSort
        )
        let previous = preferenceWriteTask
        preferenceWriteTask = Task { [client] in
            _ = await previous?.result
            try? await client.saveTableBrowsePreference(
                profileID: table.database.profileID,
                database: table.database.name,
                table: table.name,
                preference: preference
            )
        }
    }

    private func resetBrowseControls() {
        browsePageSize = Self.defaultPageSize
        sortColumn = ""
        sortDirection = .ascending
        sortScope = .database
        localSortOriginalCells = nil
        filterRows = []
        selectedFilterRowID = nil
        filterValidationMessage = nil
        activeFilters = []
        // Fresh controls mean fresh intent: any armed save from the previous
        // table dies here. ⌘D re-arms explicitly after this reset.
        pendingPreferenceSave = false
        syncAutoRefreshFilterHold()
        clearDiffHighlighting()
        // Auto-refresh is deliberately untouched. It is per table, and the
        // incoming table's own interval was already installed when the
        // selection changed; clearing here would disarm a revisiting table.
    }

    /// Highlighting is purely visual and never survives a control change.
    /// The generation bump keeps an in-flight diff from repainting afterwards.
    /// The publish is skipped when there is nothing to clear so tab switches
    /// between unhighlighted pages cost no body evaluation.
    private func clearDiffHighlighting() {
        snapshotDiffGeneration &+= 1
        if snapshotDiff != nil { snapshotDiff = nil }
    }

    private var defaultFilterRows: [ExplorerFilterRow] {
        guard let columns = loadedSnapshot?.columns else { return [] }
        return defaultFilterRow(columns: columns).map { [$0] } ?? []
    }

    private func nextFilterRow() -> ExplorerFilterRow {
        guard let columns = loadedSnapshot?.columns, !columns.isEmpty else {
            return ExplorerFilterRow()
        }
        let usedColumns = Set(filterRows.map(\.column))
        let column = columns.first(where: { !usedColumns.contains($0.name) }) ?? columns[0]
        return ExplorerFilterRow(
            isEnabled: true,
            column: column.name,
            operator: CellFilterActions.defaultOperator(for: column)
        )
    }

    private func installDefaultFilterRowIfNeeded(columns: [ExplorerColumn]) {
        guard filterRows.isEmpty else { return }
        filterRows = defaultFilterRow(columns: columns).map { [$0] } ?? []
        if selectedFilterRowID != autoSelectableFilterRowID { selectedFilterRowID = autoSelectableFilterRowID }
    }

    /// Load/reload paths only preselect a row the user could actually apply:
    /// a row needing a value stays unselected while its value is empty.
    private var autoSelectableFilterRowID: UUID? {
        filterRows.first(where: { !$0.operator.requiresValue || !$0.value.isEmpty })?.id
    }

    private func defaultFilterRow(columns: [ExplorerColumn]) -> ExplorerFilterRow? {
        guard let column = columns.first(where: \.isPrimaryKey) ?? columns.first else { return nil }
        return ExplorerFilterRow(column: column.name, operator: CellFilterActions.defaultOperator(for: column))
    }

    private func updateFirstFilterRow(_ update: (inout ExplorerFilterRow) -> Void) {
        if filterRows.isEmpty { filterRows = defaultFilterRows }
        if filterRows.isEmpty { filterRows = [ExplorerFilterRow()] }
        guard !filterRows.isEmpty else { return }
        selectedFilterRowID = filterRows[0].id
        update(&filterRows[0])
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
    }

    private func updateFilterRow(_ id: UUID, _ update: (inout ExplorerFilterRow) -> Void) {
        guard let index = filterRows.firstIndex(where: { $0.id == id }) else { return }
        update(&filterRows[index])
        filterValidationMessage = nil
        syncAutoRefreshFilterHold()
    }

    private func message(for error: Error) -> String {
        guard let error = error as? ExplorerClientError else { return "The operation could not be completed." }
        return error.errorDescription ?? "The operation could not be completed."
    }
}

extension ExplorerProfileDraft {
    /// First blocking problem with the draft, or nil when it can be saved or tested.
    var validationMessage: String? {
        if name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter a profile name." }
        if engine == .d1 {
            return defaultDatabase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Enter the D1 database name."
                : nil
        }
        if host.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter a MySQL host." }
        guard let portNumber = Int(port), (1...65_535).contains(portNumber) else { return "Enter a valid port." }
        return nil
    }
}

public extension ExplorerViewModel {
    static func live() -> ExplorerViewModel { ExplorerViewModel(client: GeneratedExplorerClient.live) }
}

extension ExplorerTableSnapshot {
    /// Compares fetch identity without walking every cell of the page.
    func isSameLoad(as other: ExplorerTableSnapshot) -> Bool {
        table == other.table
            && offset == other.offset
            && loadedAt == other.loadedAt
            && schemaGeneration == other.schemaGeneration
            && cells.count == other.cells.count
            && columns.count == other.columns.count
            && hasMore == other.hasMore
    }
}
