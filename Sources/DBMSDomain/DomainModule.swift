/// Marker for the database-workstation domain module.
///
/// Domain models and use-case protocols will live here without depending on
/// storage, database drivers, UI frameworks, or generated bindings.
public enum DomainModule: Sendable {
    public static let name = "domain"
}
