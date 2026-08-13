import Foundation
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

/// The one-file production seam for generated binding names.
///
/// Integration supplies the generated call as a `Sendable` closure. Keeping
/// generated symbols behind this seam prevents them from leaking into views or
/// view models and makes generator changes local to one adapter.
public struct GeneratedEngineClient: EngineClient {
    public typealias HealthCall = @Sendable () async throws -> EngineStatus

    private let healthCall: HealthCall

    public init(healthCall: @escaping HealthCall) {
        self.healthCall = healthCall
    }

    public func health() async throws -> EngineStatus {
        do {
            let healthCall = self.healthCall
            let status = try await Task.detached {
                try await healthCall()
            }.value
            guard !status.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw EngineClientError.invalidResponse(reason: "engine name is empty")
            }
            guard !status.version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw EngineClientError.invalidResponse(reason: "engine version is empty")
            }
            return status
        } catch let error as EngineClientError {
            throw error
        } catch {
            throw EngineClientError.engineFailure(message: String(describing: error))
        }
    }
}

public extension GeneratedEngineClient {
    /// Production adapter. All UniFFI-generated names are intentionally kept
    /// inside this declaration so a generator update has one edit point.
    static var live: Self {
#if canImport(my_dbms_ffi)
        Self {
            do {
                let health = try my_dbms_ffi.engineHealth()
                switch health.status {
                case .ready:
                    return EngineStatus(name: "my-dbms", version: health.version)
                }
            } catch {
                throw EngineClientError.engineFailure(message: error.localizedDescription)
            }
        }
#else
        Self {
            throw EngineClientError.bindingsUnavailable
        }
#endif
    }
}
