import DBMSDomain

/// Marker for non-secret local persistence adapters.
///
/// Credentials are deliberately separate from durable application-state
/// storage. The initial implementation is process-local; a future Keychain
/// adapter can conform to ``CredentialProviding`` without changing callers.
public enum PersistenceModule: Sendable {
    public static let name = "persistence"
}

/// A stable, typed identity for the connection profile that owns credentials.
public struct CredentialProfileID: Hashable, Sendable, RawRepresentable {
    public let rawValue: String

    public init(rawValue: String) {
        self.rawValue = rawValue
    }
}

/// A stable, typed identity for one profile's credentials.
public struct CredentialID: Hashable, Sendable, RawRepresentable {
    public let rawValue: String

    public init(rawValue: String) {
        self.rawValue = rawValue
    }
}

/// The cleartext connection credentials required by the database connector.
///
/// This value must remain process-local. It intentionally does not conform to
/// `Codable`, and its descriptions redact all fields to keep accidental
/// diagnostics from disclosing connection details.
public struct CleartextCredential: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public let username: String
    public let password: String

    public init(username: String, password: String) {
        self.username = username
        self.password = password
    }

    public var description: String {
        "CleartextCredential(<redacted>)"
    }

    public var debugDescription: String {
        description
    }
}

/// A credential together with the typed identities that bind it to a profile.
public struct StoredCredential: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public let id: CredentialID
    public let profileID: CredentialProfileID
    public let value: CleartextCredential

    public init(id: CredentialID, profileID: CredentialProfileID, value: CleartextCredential) {
        self.id = id
        self.profileID = profileID
        self.value = value
    }

    public var description: String {
        "StoredCredential(<redacted>)"
    }

    public var debugDescription: String {
        description
    }
}

/// Errors exposed by credential providers without exposing credential values.
public enum CredentialProviderError: Error, Equatable, Sendable {
    case credentialNotFound(profileID: CredentialProfileID)
}

/// Supplies credentials for a connection profile.
///
/// Providers must not persist or log cleartext credentials. The app currently
/// uses ``InMemoryCredentialProvider``; a future Keychain-backed provider can
/// implement this protocol without changing connector-facing code.
public protocol CredentialProviding: Sendable {
    @discardableResult
    func set(
        _ value: CleartextCredential,
        for profileID: CredentialProfileID,
        credentialID: CredentialID
    ) async -> StoredCredential

    @discardableResult
    func update(
        _ value: CleartextCredential,
        for profileID: CredentialProfileID
    ) async throws -> StoredCredential

    func credential(for profileID: CredentialProfileID) async throws -> StoredCredential

    @discardableResult
    func deleteCredential(for profileID: CredentialProfileID) async throws -> StoredCredential
}

/// A process-local prototype credential provider.
///
/// This actor owns credentials for the lifetime of the running app only. It
/// performs no file I/O, serialization, logging, or durable persistence.
public actor InMemoryCredentialProvider: CredentialProviding {
    private var credentialsByProfileID: [CredentialProfileID: StoredCredential] = [:]

    public init() {}

    /// Stores a new credential or replaces an existing credential for a profile.
    ///
    /// Replacing a credential preserves its existing credential identity, so
    /// references to that credential remain stable across password rotations.
    @discardableResult
    public func set(
        _ value: CleartextCredential,
        for profileID: CredentialProfileID,
        credentialID: CredentialID
    ) -> StoredCredential {
        let id = credentialsByProfileID[profileID]?.id ?? credentialID
        let credential = StoredCredential(id: id, profileID: profileID, value: value)
        credentialsByProfileID[profileID] = credential
        return credential
    }

    /// Updates an existing credential while retaining its stable identity.
    @discardableResult
    public func update(
        _ value: CleartextCredential,
        for profileID: CredentialProfileID
    ) throws -> StoredCredential {
        guard let existing = credentialsByProfileID[profileID] else {
            throw CredentialProviderError.credentialNotFound(profileID: profileID)
        }

        let credential = StoredCredential(id: existing.id, profileID: profileID, value: value)
        credentialsByProfileID[profileID] = credential
        return credential
    }

    public func credential(for profileID: CredentialProfileID) throws -> StoredCredential {
        guard let credential = credentialsByProfileID[profileID] else {
            throw CredentialProviderError.credentialNotFound(profileID: profileID)
        }

        return credential
    }

    /// Removes and returns credentials for the profile.
    @discardableResult
    public func deleteCredential(for profileID: CredentialProfileID) throws -> StoredCredential {
        guard let credential = credentialsByProfileID.removeValue(forKey: profileID) else {
            throw CredentialProviderError.credentialNotFound(profileID: profileID)
        }

        return credential
    }
}
