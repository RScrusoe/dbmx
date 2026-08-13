import DBMSDomain

/// Marker for client-side capability and access policy.
///
/// Policy remains a defense-in-depth boundary; server-side database privileges
/// are always authoritative.
public enum PolicyModule: Sendable {
    public static let name = "policy"
}
