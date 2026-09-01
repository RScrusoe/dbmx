import DBMSFFI
import SwiftUI

/// The keyboard model for the database chooser is deliberately independent of
/// SwiftUI focus. This keeps the first/last-item behavior deterministic and
/// makes it possible to exercise the chooser without posting native events.
enum DatabaseChooserMoveDirection {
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

enum DatabaseChooserKeyboardNavigation {
    /// Keeps the chooser's recently-used section first while ensuring that a
    /// database has one selectable identity even if both catalogs contain it.
    static func orderedDatabases(
        recent: [ExplorerDatabase],
        catalog: [ExplorerDatabase]
    ) -> [ExplorerDatabase] {
        var seen = Set<String>()
        return (recent + catalog).filter { seen.insert($0.id).inserted }
    }

    /// A first arrow from the search field enters the list. At the ends, the
    /// selection stays put rather than wrapping unexpectedly.
    static func movedSelection(
        currentID: String?,
        in databases: [ExplorerDatabase],
        direction: DatabaseChooserMoveDirection
    ) -> String? {
        guard !databases.isEmpty else { return nil }
        guard let currentIndex = databases.firstIndex(where: { $0.id == currentID }) else {
            return direction == .down ? databases.first?.id : databases.last?.id
        }

        switch direction {
        case .up:
            return databases[max(databases.startIndex, currentIndex - 1)].id
        case .down:
            return databases[min(databases.index(before: databases.endIndex), currentIndex + 1)].id
        }
    }

    static func database(
        withID id: String?,
        in databases: [ExplorerDatabase]
    ) -> ExplorerDatabase? {
        guard let id else { return nil }
        return databases.first { $0.id == id }
    }

    /// Keeps a keyboard preview only while its row remains visible after a
    /// debounced search result replaces the catalog.
    static func retainedSelection(
        currentID: String?,
        in databases: [ExplorerDatabase]
    ) -> String? {
        database(withID: currentID, in: databases)?.id
    }
}
