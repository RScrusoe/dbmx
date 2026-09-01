import DBMSFFI
import SwiftUI

/// Keyboard movement for the table sidebar. The search field and the list use
/// the same ordered row model, so an arrow always lands on a row the user can
/// actually see and Return can resolve that row without relying on List's
/// implicit selection behavior.
enum TableSidebarMoveDirection {
    case up
    case down

    init?(_ direction: MoveCommandDirection) {
        switch direction {
        case .up: self = .up
        case .down: self = .down
        case .left, .right: return nil
        @unknown default: return nil
        }
    }
}

enum TableSidebarKeyboardNavigation {
    /// Returns the rows in the same order as the sidebar. Recent tables are
    /// canonical when the search is empty; catalog duplicates are omitted so
    /// each table has one keyboard target and one selection identity.
    static func visibleTables(
        filteredTables: [ExplorerTable],
        recentTables: [ExplorerTable],
        searchText: String
    ) -> [ExplorerTable] {
        guard searchText.isEmpty, !recentTables.isEmpty else { return filteredTables }

        var seen = Set<String>()
        return (recentTables + filteredTables).filter { seen.insert($0.id).inserted }
    }

    /// The first arrow from the search field enters the list. Movement clamps
    /// at both ends rather than wrapping around unexpectedly.
    static func movedSelection(
        currentID: String?,
        in tables: [ExplorerTable],
        direction: TableSidebarMoveDirection
    ) -> String? {
        guard !tables.isEmpty else { return nil }
        guard let currentIndex = tables.firstIndex(where: { $0.id == currentID }) else {
            return direction == .down ? tables.first?.id : tables.last?.id
        }

        switch direction {
        case .up:
            return tables[max(tables.startIndex, currentIndex - 1)].id
        case .down:
            return tables[min(tables.index(before: tables.endIndex), currentIndex + 1)].id
        }
    }

    static func table(
        withID id: String?,
        in tables: [ExplorerTable]
    ) -> ExplorerTable? {
        guard let id else { return nil }
        return tables.first { $0.id == id }
    }
}
