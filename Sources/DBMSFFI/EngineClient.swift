import Foundation

/// The bounded application-facing result of the engine health command.
public struct EngineStatus: Sendable, Equatable {
    public let name: String
    public let version: String

    public init(name: String, version: String) {
        self.name = name
        self.version = version
    }
}

/// Explicit application errors hide generated-binding implementation details
/// from the UI and remain stable if the generator changes.
public enum EngineClientError: Error, Sendable, Equatable {
    case bindingsUnavailable
    case engineFailure(message: String)
    case invalidResponse(reason: String)
}

extension EngineClientError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .bindingsUnavailable:
            "The embedded database engine is unavailable."
        case let .engineFailure(message):
            "The database engine reported an error: \(message)"
        case let .invalidResponse(reason):
            "The database engine returned an invalid response: \(reason)"
        }
    }
}

/// Commands are asynchronous even when a first implementation is cheap. This
/// keeps future database and formatting work away from the main actor.
public protocol EngineClient: Sendable {
    func health() async throws -> EngineStatus
}
