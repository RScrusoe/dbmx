@testable import DBMSUI
import DBMSFFI
import XCTest

/// Covers the connection editor's save rules for both engines and the draft
/// mapping that carries a D1 profile's database name and account ID.
final class ExplorerProfileDraftValidationTests: XCTestCase {
    func testD1DraftRequiresDatabaseNameButNoMySQLHost() {
        var draft = ExplorerProfileDraft(name: "shop1", engine: .d1)

        XCTAssertEqual(draft.validationMessage, "Enter the D1 database name.")

        draft.defaultDatabase = "shop1-prod"
        XCTAssertNil(draft.validationMessage)
    }

    func testMySQLDraftStillRequiresHostAndValidPort() {
        var draft = ExplorerProfileDraft(name: "local", host: "", port: "3306", engine: .mySQL)

        XCTAssertEqual(draft.validationMessage, "Enter a MySQL host.")

        draft.host = "db.example.test"
        draft.port = "70000"
        XCTAssertEqual(draft.validationMessage, "Enter a valid port.")

        draft.port = "3306"
        XCTAssertNil(draft.validationMessage)
    }

    func testBlankProfileNameIsRejectedForD1() {
        let draft = ExplorerProfileDraft(name: "   ", defaultDatabase: "shop1-prod", engine: .d1)

        XCTAssertEqual(draft.validationMessage, "Enter a profile name.")
    }

    func testDraftFromD1ProfileKeepsDatabaseEngineAndAccount() {
        let profile = ExplorerProfile(
            id: "d1-shop1-prod",
            name: "shop1 prod",
            host: "api.cloudflare.com",
            port: 443,
            username: "",
            accessMode: .readOnly,
            tlsMode: .required,
            defaultDatabase: "shop1-prod",
            engine: .d1,
            d1AccountID: "account-1"
        )

        let draft = ExplorerProfileDraft(profile: profile)

        XCTAssertEqual(draft.engine, .d1)
        XCTAssertEqual(draft.defaultDatabase, "shop1-prod")
        XCTAssertEqual(draft.d1AccountID, "account-1")
        XCTAssertNil(draft.validationMessage)
    }
}
