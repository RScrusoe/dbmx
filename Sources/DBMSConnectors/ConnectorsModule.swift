import DBMSDomain

/// Marker for database connector adapters.
///
/// Concrete MySQL and SQLite adapters will implement domain-owned protocols in
/// this module. No database driver is selected by the project skeleton.
public enum ConnectorsModule: Sendable {
    public static let name = "connectors"
}
