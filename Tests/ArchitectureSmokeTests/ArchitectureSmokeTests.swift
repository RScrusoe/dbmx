import DBMSConnectors
import DBMSDomain
import DBMSFFI
import DBMSPersistence
import DBMSPolicy
import XCTest

final class ArchitectureSmokeTests: XCTestCase {
    func testArchitecturalModulesAreLinked() {
        XCTAssertEqual(
            [
                DomainModule.name,
                ConnectorsModule.name,
                PersistenceModule.name,
                PolicyModule.name,
                FFIModule.name
            ],
            ["domain", "connectors", "persistence", "policy", "ffi"]
        )
    }
}
