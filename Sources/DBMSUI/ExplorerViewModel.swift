import Combine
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

public enum ExplorerActionState: Equatable {
    case idle
    case working
    case succeeded(String)
    case failed(String)
}

/// One process-lifetime investigation context. Contexts deliberately share an
/// ExplorerClient, so the engine's bounded catalogs, pages, and connection
/// pools remain reusable while each tab owns independent navigation/UI state.
@MainActor
public final class ExplorerContextViewModel: ObservableObject, Identifiable {
    public let id: UUID
    @Published public private(set) var selectedProfileID: String?
    @Published public var databaseSearchText = ""
    @Published public var tableSearchText = ""
    @Published public private(set) var databasesState: ExplorerLoadState<[ExplorerDatabase]> = .idle
    @Published public private(set) var databaseCatalogHasMore = false
    @Published public private(set) var recentDatabases: [ExplorerDatabase] = []
    @Published public private(set) var selectedDatabase: ExplorerDatabase?
    @Published public private(set) var tablesState: ExplorerLoadState<[ExplorerTable]> = .idle
    @Published public private(set) var tableCatalogHasMore = false
    @Published public private(set) var selectedTable: ExplorerTable?

    private let client: any ExplorerClient
    private var profiles: [ExplorerProfile] = []
    private var databaseSearchTask: Task<Void, Never>?
    private var tableListTask: Task<Void, Never>?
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

    func select(profile: ExplorerProfile, force: Bool = false) {
        guard force || selectedProfileID != profile.id else { return }
        cancelAllTasks()
        selectedProfileID = profile.id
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
        startDatabaseSearch(refresh: false)
    }

    func resetSelection() {
        cancelAllTasks()
        selectedProfileID = nil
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

    public func startDatabaseSearch(refresh: Bool, debounce: Bool = false) {
        databaseSearchTask?.cancel()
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
        databaseSearchTask = Task { [weak self, client] in
            if debounce {
                do { try await Task.sleep(nanoseconds: 180_000_000) } catch { return }
            }
            guard let self else { return }
            do {
                let catalog = try await client.searchDatabases(profileID: profileID, query: query, refresh: refresh)
                guard !Task.isCancelled, self.selectedProfileID == profileID, self.databaseSearchText == query else { return }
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
        tableListTask?.cancel()
        tableListTask = Task { [weak self, client] in
            guard let self else { return }
            self.tablesState = .loading
            do {
                let catalog = try await client.tables(in: database, refresh: refresh)
                guard !Task.isCancelled, self.selectedDatabase == database else { return }
                self.tableCatalogHasMore = catalog.hasMore
                self.tablesState = catalog.items.isEmpty ? .empty : .loaded(catalog.items)
            } catch {
                guard !Task.isCancelled, self.selectedDatabase == database else { return }
                self.tableCatalogHasMore = false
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

    public var filteredTables: [ExplorerTable] {
        guard case let .loaded(tables) = tablesState else { return [] }
        let query = tableSearchText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return tables }
        return tables.filter { $0.name.localizedCaseInsensitiveContains(query) }
    }

    public func title(profiles: [ExplorerProfile]) -> String {
        let profile = selectedProfileID.flatMap { id in profiles.first(where: { $0.id == id }) }
        if let database = selectedDatabase, let profile { return "\(profile.name) · \(database.name)" }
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
/// investigation contexts. No tab state is written to SQLite.
@MainActor
public final class ExplorerViewModel: ObservableObject {
    public static let defaultPageSize: ExplorerBrowsePageSize = .twentyFive
    public static let maximumContextCount = 8

    @Published public private(set) var profiles: [ExplorerProfile] = []
    @Published public private(set) var profilesState: ExplorerLoadState<[ExplorerProfile]> = .idle
    @Published public private(set) var contexts: [ExplorerContextViewModel]
    @Published public private(set) var activeContextID: UUID
    @Published public private(set) var selectedTable: ExplorerTable?
    @Published public private(set) var tableState: ExplorerLoadState<ExplorerTableSnapshot> = .idle
    @Published public private(set) var browsePageSize: ExplorerBrowsePageSize = defaultPageSize
    @Published public private(set) var sortColumn = ""
    @Published public private(set) var sortDirection: ExplorerTableSortDirection = .ascending
    @Published public private(set) var filterColumn = ""
    @Published public private(set) var filterOperator: ExplorerTableFilterOperator = .contains
    @Published public private(set) var filterValue = ""
    @Published public private(set) var filterValidationMessage: String?
    @Published public var isProfileEditorPresented = false
    @Published public var profileDraft = ExplorerProfileDraft()
    @Published public private(set) var profileActionState: ExplorerActionState = .idle

    private let client: any ExplorerClient
    private static let logger = Logger(subsystem: "dev.mydbms.prototype", category: "navigation")
    private var activeContextSubscription: AnyCancellable?
    private var pageTask: Task<Void, Never>?
    private var activeFilter: ExplorerTableFilter?
    private var lastBrowseAttempt: BrowseAttempt?

    private struct BrowseAttempt: Equatable {
        let table: ExplorerTable
        let request: ExplorerTableBrowseRequest
        let refresh: Bool
    }

    public init(client: any ExplorerClient) {
        self.client = client
        let context = ExplorerContextViewModel(client: client)
        contexts = [context]
        activeContextID = context.id
        selectedTable = nil
        observeActiveContext()
    }

    public var activeContext: ExplorerContextViewModel {
        contexts.first(where: { $0.id == activeContextID }) ?? contexts[0]
    }

    public var canAddContext: Bool { contexts.count < Self.maximumContextCount }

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

    public var canDuplicateContext: Bool {
        canAddContext && selectedProfileID != nil && selectedDatabase != nil
    }

    /// Duplicates only the visible navigation target. Browse controls, page,
    /// filter, sort, and scroll state are intentionally reset; the shared
    /// client page cache may satisfy the duplicated first-page request.
    public func duplicateActiveContext() {
        guard
            canDuplicateContext,
            let profileID = selectedProfileID,
            let database = selectedDatabase
        else { return }
        let table = selectedTable
        let context = ExplorerContextViewModel(client: client)
        context.updateProfiles(profiles)
        context.cloneContext(profileID: profileID, database: database)
        context.rememberSelectedTable(table)
        contexts.append(context)
        activeContextID = context.id
        resetActiveBrowse()
        observeActiveContext()
        context.recordRecentSelection(database)
        restoreActiveTable()
        Self.logger.notice("tab_duplicate count=\(self.contexts.count, privacy: .public) has_table=\(table != nil, privacy: .public)")
    }

    public func activateContext(_ id: UUID) {
        guard id != activeContextID, contexts.contains(where: { $0.id == id }) else { return }
        activeContextID = id
        resetActiveBrowse()
        observeActiveContext()
        restoreActiveTable()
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

    public func closeContext(_ id: UUID) {
        guard let index = contexts.firstIndex(where: { $0.id == id }) else { return }
        let wasActive = activeContextID == id
        contexts[index].cancelAllTasks()
        contexts.remove(at: index)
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
        if wasActive { restoreActiveTable() }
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

    public func saveProfile() async {
        guard let validationMessage = validationMessage(for: profileDraft) else {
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
        guard let validationMessage = validationMessage(for: profileDraft) else {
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
            for context in contexts where context.selectedProfileID == profile.id { context.resetSelection() }
            await loadProfiles()
            profileActionState = .succeeded("Deleted \(profile.name).")
        } catch { profileActionState = .failed(message(for: error)) }
    }

    // Active-context compatibility surface used by the existing native shell.
    public var selectedProfileID: String? { activeContext.selectedProfileID }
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
    public var tablesState: ExplorerLoadState<[ExplorerTable]> { activeContext.tablesState }
    public var tableCatalogHasMore: Bool { activeContext.tableCatalogHasMore }
    public var loadedSnapshot: ExplorerTableSnapshot? {
        guard case let .loaded(snapshot) = tableState else { return nil }
        return snapshot
    }
    public var filteredTables: [ExplorerTable] { activeContext.filteredTables }
    public var activeBrowseRequest: ExplorerTableBrowseRequest { browseRequest(offset: loadedSnapshot?.offset ?? 0) }

    public func select(profile: ExplorerProfile) { resetActiveBrowse(); activeContext.select(profile: profile) }
    public func clearActiveContextSelection() {
        resetActiveBrowse()
        activeContext.resetSelection()
    }
    public func startDatabaseSearch(refresh: Bool, debounce: Bool = false) { activeContext.startDatabaseSearch(refresh: refresh, debounce: debounce) }
    public func reloadDatabases() {
        Self.logger.notice("database_catalog_refresh")
        activeContext.startDatabaseSearch(refresh: true)
    }
    public func select(database: ExplorerDatabase) {
        if let existing = contexts.first(where: {
            $0.id != activeContextID &&
            $0.selectedProfileID == database.profileID &&
            $0.selectedDatabase == database
        }) {
            // A just-added empty tab is transient. Selecting an already-open
            // context focuses the existing tab instead of leaving a duplicate.
            let transientID = activeContextID
            if activeContext.selectedDatabase == nil, contexts.count > 1 {
                closeContext(transientID)
            }
            activateContext(existing.id)
            return
        }
        resetActiveBrowse()
        activeContext.select(database: database)
        Self.logger.notice("context_stage database_selected")
    }
    public func loadTables(in database: ExplorerDatabase, refresh: Bool) {
        if refresh { Self.logger.notice("table_catalog_refresh") }
        activeContext.loadTables(in: database, refresh: refresh)
    }
    public func select(table: ExplorerTable) {
        guard selectedDatabase == nil || table.database == selectedDatabase else { return }
        if selectedTable != table { resetBrowseControls() }
        selectedTable = table
        activeContext.rememberSelectedTable(table)
        loadPage(table: table, request: browseRequest(offset: 0), refresh: false)
    }
    public func firstPage() { guard let table = selectedTable else { return }; loadPage(table: table, request: browseRequest(offset: 0), refresh: false) }
    public func previousPage() {
        guard let snapshot = loadedSnapshot else { return }
        loadPage(table: snapshot.table, request: browseRequest(offset: max(0, snapshot.offset - browsePageSize.rowCount)), refresh: false)
    }
    public func nextPage() {
        guard let snapshot = loadedSnapshot, snapshot.hasMore else { return }
        loadPage(table: snapshot.table, request: browseRequest(offset: snapshot.offset + browsePageSize.rowCount), refresh: false)
    }
    public func refreshTable() { guard let table = selectedTable else { return }; loadPage(table: table, request: browseRequest(offset: loadedSnapshot?.offset ?? 0), refresh: true) }
    public func setBrowsePageSize(_ value: ExplorerBrowsePageSize) { guard browsePageSize != value else { return }; browsePageSize = value; reloadFirstPage() }
    public func setSortColumn(_ value: String) { guard sortColumn != value else { return }; sortColumn = value; reloadFirstPage() }
    public func setSortDirection(_ value: ExplorerTableSortDirection) { guard sortDirection != value else { return }; sortDirection = value; reloadFirstPage() }
    public func setFilterColumn(_ value: String) { filterColumn = value; filterValidationMessage = nil }
    public func setFilterOperator(_ value: ExplorerTableFilterOperator) { filterOperator = value; filterValidationMessage = nil }
    public func setFilterValue(_ value: String) { filterValue = value; filterValidationMessage = nil }
    public func applyFilter() { guard let filter = preparedFilter() else { return }; activeFilter = filter; filterValidationMessage = nil; reloadFirstPage() }
    public func clearFilter() { filterColumn = ""; filterOperator = .contains; filterValue = ""; filterValidationMessage = nil; activeFilter = nil; reloadFirstPage() }
    public func retryCurrentLoad() {
        if let attempt = lastBrowseAttempt, selectedTable == attempt.table {
            loadPage(table: attempt.table, request: attempt.request, refresh: attempt.refresh)
        } else if selectedTable == nil {
            activeContext.retryCurrentLoad()
        }
    }

    private func observeActiveContext() {
        activeContextSubscription = activeContext.objectWillChange.sink { [weak self] _ in self?.objectWillChange.send() }
        objectWillChange.send()
    }

    private func loadPage(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) {
        pageTask?.cancel()
        lastBrowseAttempt = BrowseAttempt(table: table, request: request, refresh: refresh)
        pageTask = Task { [weak self, client] in
            guard let self else { return }
            self.tableState = .loading
            do {
                let snapshot = try await client.browse(table: table, request: request, refresh: refresh)
                guard !Task.isCancelled, self.selectedTable == table else { return }
                self.tableState = .loaded(snapshot)
            } catch {
                guard !Task.isCancelled, self.selectedTable == table else { return }
                self.tableState = .failed(self.message(for: error))
            }
        }
    }

    private func reloadFirstPage() {
        guard let table = selectedTable else { return }
        loadPage(table: table, request: browseRequest(offset: 0), refresh: false)
    }

    private func browseRequest(offset: Int) -> ExplorerTableBrowseRequest {
        ExplorerTableBrowseRequest(
            offset: offset,
            pageSize: browsePageSize,
            sort: sortColumn.isEmpty ? nil : ExplorerTableSort(column: sortColumn, direction: sortDirection),
            filter: activeFilter
        )
    }

    private func preparedFilter() -> ExplorerTableFilter? {
        guard !filterColumn.isEmpty else { filterValidationMessage = "Choose a column to filter."; return nil }
        let value = filterValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if filterOperator.requiresValue, value.isEmpty { filterValidationMessage = "Enter a filter value."; return nil }
        return ExplorerTableFilter(column: filterColumn, operator: filterOperator, value: filterOperator.requiresValue ? value : nil)
    }

    private func resetActiveBrowse() {
        pageTask?.cancel()
        selectedTable = nil
        tableState = .idle
        lastBrowseAttempt = nil
        resetBrowseControls()
    }

    private func restoreActiveTable() {
        guard let table = activeContext.selectedTable, table.database == activeContext.selectedDatabase else { return }
        selectedTable = table
        loadPage(table: table, request: browseRequest(offset: 0), refresh: false)
    }

    private func resetBrowseControls() {
        browsePageSize = Self.defaultPageSize
        sortColumn = ""
        sortDirection = .ascending
        filterColumn = ""
        filterOperator = .contains
        filterValue = ""
        filterValidationMessage = nil
        activeFilter = nil
    }

    private func validationMessage(for draft: ExplorerProfileDraft) -> String? {
        if draft.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter a profile name." }
        if draft.host.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter a MySQL host." }
        guard let port = Int(draft.port), (1...65_535).contains(port) else { return "Enter a valid port." }
        return nil
    }

    private func message(for error: Error) -> String {
        guard let error = error as? ExplorerClientError else { return "The operation could not be completed." }
        return error.errorDescription ?? "The operation could not be completed."
    }
}

public extension ExplorerViewModel {
    static func live() -> ExplorerViewModel { ExplorerViewModel(client: GeneratedExplorerClient.live) }
}
