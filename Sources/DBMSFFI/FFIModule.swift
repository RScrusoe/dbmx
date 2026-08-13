import DBMSConnectors
import DBMSDomain
import DBMSPersistence
import DBMSPolicy

/// Stable marker for the narrow generated Rust/Swift boundary.
public enum FFIModule: Sendable {
    public static let name = "ffi"
}
