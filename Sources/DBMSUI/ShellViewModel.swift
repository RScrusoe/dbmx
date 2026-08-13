import DBMSFFI
import Foundation

@MainActor
public final class ShellViewModel: ObservableObject {
    public enum EngineState: Equatable {
        case idle
        case loading
        case ready(EngineStatus)
        case failed(String)
    }

    @Published public private(set) var engineState: EngineState = .idle
    public let fixture: FixtureTableSnapshot

    private let engineClient: any EngineClient

    public init(
        engineClient: any EngineClient,
        fixture: FixtureTableSnapshot = .sample
    ) {
        self.engineClient = engineClient
        self.fixture = fixture
    }

    public func loadEngineStatus() async {
        engineState = .loading
        do {
            engineState = .ready(try await engineClient.health())
        } catch {
            engineState = .failed(error.localizedDescription)
        }
    }
}

public extension ShellViewModel {
    static func live(fixture: FixtureTableSnapshot = .sample) -> ShellViewModel {
        ShellViewModel(engineClient: GeneratedEngineClient.live, fixture: fixture)
    }
}
