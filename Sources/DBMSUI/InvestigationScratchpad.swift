import DBMSFFI
import Foundation

/// One captured evidence cell. Display fields are what the user sees;
/// provenance is kept silently for navigation back to the exact row.
public struct ScratchpadEntry: Identifiable, Equatable, Sendable {
    public let id: UUID
    public let tableName: String
    public let columnName: String
    public let value: String
    public let isNullValue: Bool
    public let capturedAt: Date
    public let provenance: Provenance

    public struct Provenance: Equatable, Sendable {
        public let profileID: String
        public let databaseName: String
        /// Complete primary-key identity of the row the cell came from.
        /// Empty when the table has no primary key (navigation degrades).
        public let primaryKeyValues: [ExplorerPrimaryKeyValue]

        public init(
            profileID: String,
            databaseName: String,
            primaryKeyValues: [ExplorerPrimaryKeyValue]
        ) {
            self.profileID = profileID
            self.databaseName = databaseName
            self.primaryKeyValues = primaryKeyValues
        }
    }

    init(
        id: UUID = UUID(),
        tableName: String,
        columnName: String,
        value: String,
        isNullValue: Bool,
        capturedAt: Date,
        provenance: Provenance
    ) {
        self.id = id
        self.tableName = tableName
        self.columnName = columnName
        self.value = value
        self.isNullValue = isNullValue
        self.capturedAt = capturedAt
        self.provenance = provenance
    }

    /// The raw canonical clipboard value; NULL entries copy nothing useful,
    /// so they copy the literal SQL NULL spelling used everywhere else.
    public var copyValue: String { isNullValue ? "NULL" : value }
}

/// Process-lifetime bounded collection of captured cells. Oldest entries are
/// evicted beyond the capacity. Pure value semantics keep it unit-testable;
/// persistence is explicitly out of scope.
public struct InvestigationScratchpad: Equatable {
    public static let capacity = 50

    public private(set) var entries: [ScratchpadEntry] = []

    public init() {}

    public var isEmpty: Bool { entries.isEmpty }
    public var count: Int { entries.count }

    @discardableResult
    public mutating func add(_ entry: ScratchpadEntry) -> ScratchpadEntry? {
        let evicted = entries.count >= Self.capacity && !entries.contains(where: { $0.id == entry.id })
            ? entries.last
            : nil
        entries.removeAll { $0.id == entry.id }
        entries.insert(entry, at: 0)
        if entries.count > Self.capacity {
            entries.removeLast(entries.count - Self.capacity)
        }
        return evicted
    }

    public mutating func remove(id: UUID) {
        entries.removeAll { $0.id == id }
    }

    public mutating func removeAll() {
        entries.removeAll()
    }

    /// Builds an entry from one clicked snapshot cell, capturing silent
    /// primary-key provenance when the row can be targeted.
    public static func entry(
        tableName: String,
        column: ExplorerColumn,
        cell: ExplorerTableCell,
        profileID: String,
        databaseName: String,
        primaryKeyColumns: [(index: Int, column: ExplorerColumn)],
        rowCells: [ExplorerTableCell],
        capturedAt: Date = .now
    ) -> ScratchpadEntry {
        let primaryKeyValues = primaryKeyColumns.compactMap { key -> ExplorerPrimaryKeyValue? in
            guard rowCells.indices.contains(key.index) else { return nil }
            return ExplorerPrimaryKeyValue(
                column: key.column.name,
                value: rowCells[key.index].displayText
            )
        }
        return ScratchpadEntry(
            tableName: tableName,
            columnName: column.name,
            value: cell.isNull ? "" : cell.displayText,
            isNullValue: cell.isNull,
            capturedAt: capturedAt,
            provenance: ScratchpadEntry.Provenance(
                profileID: profileID,
                databaseName: databaseName,
                primaryKeyValues: primaryKeyValues
            )
        )
    }
}
