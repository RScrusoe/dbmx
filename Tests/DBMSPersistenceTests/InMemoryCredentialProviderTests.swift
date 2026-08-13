import DBMSPersistence
import XCTest

final class InMemoryCredentialProviderTests: XCTestCase {
    func testSetAndGetReturnsTypedCredential() async throws {
        let provider = InMemoryCredentialProvider()
        let profileID = CredentialProfileID(rawValue: "profile-alpha")
        let credentialID = CredentialID(rawValue: "credential-alpha")
        let value = CleartextCredential(username: "example-user", password: "not-a-real-secret-alpha")

        let stored = await provider.set(value, for: profileID, credentialID: credentialID)

        XCTAssertEqual(stored.id, credentialID)
        XCTAssertEqual(stored.profileID, profileID)
        let loaded = try await provider.credential(for: profileID)
        XCTAssertEqual(loaded, stored)
    }

    func testSetForExistingProfileUpdatesValueAndPreservesCredentialIdentity() async throws {
        let provider = InMemoryCredentialProvider()
        let profileID = CredentialProfileID(rawValue: "profile-alpha")
        let originalID = CredentialID(rawValue: "credential-alpha")
        let replacementID = CredentialID(rawValue: "credential-replacement")
        _ = await provider.set(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-old"),
            for: profileID,
            credentialID: originalID
        )

        let replaced = await provider.set(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-new"),
            for: profileID,
            credentialID: replacementID
        )

        XCTAssertEqual(replaced.id, originalID)
        XCTAssertEqual(replaced.value, CleartextCredential(username: "example-user", password: "not-a-real-secret-new"))
    }

    func testUpdatePreservesIdentity() async throws {
        let provider = InMemoryCredentialProvider()
        let profileID = CredentialProfileID(rawValue: "profile-alpha")
        let credentialID = CredentialID(rawValue: "credential-alpha")
        _ = await provider.set(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-old"),
            for: profileID,
            credentialID: credentialID
        )

        let updated = try await provider.update(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-new"),
            for: profileID
        )

        XCTAssertEqual(updated.id, credentialID)
        XCTAssertEqual(updated.value.password, "not-a-real-secret-new")
    }

    func testDeleteRemovesCredentialAndSubsequentGetIsMissing() async throws {
        let provider = InMemoryCredentialProvider()
        let profileID = CredentialProfileID(rawValue: "profile-alpha")
        let credentialID = CredentialID(rawValue: "credential-alpha")
        _ = await provider.set(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-alpha"),
            for: profileID,
            credentialID: credentialID
        )

        let deleted = try await provider.deleteCredential(for: profileID)
        XCTAssertEqual(deleted.id, credentialID)

        await XCTAssertThrowsErrorAsync(try await provider.credential(for: profileID)) { error in
            XCTAssertEqual(error as? CredentialProviderError, .credentialNotFound(profileID: profileID))
        }
    }

    func testProvidersAreIsolated() async throws {
        let first = InMemoryCredentialProvider()
        let second = InMemoryCredentialProvider()
        let profileID = CredentialProfileID(rawValue: "profile-alpha")
        _ = await first.set(
            CleartextCredential(username: "example-user", password: "not-a-real-secret-alpha"),
            for: profileID,
            credentialID: CredentialID(rawValue: "credential-alpha")
        )

        await XCTAssertThrowsErrorAsync(try await second.credential(for: profileID)) { error in
            XCTAssertEqual(error as? CredentialProviderError, .credentialNotFound(profileID: profileID))
        }
    }
}

private func XCTAssertThrowsErrorAsync<T>(
    _ expression: @autoclosure () async throws -> T,
    _ errorHandler: (Error) -> Void
) async {
    do {
        _ = try await expression()
        XCTFail("Expected expression to throw")
    } catch {
        errorHandler(error)
    }
}
