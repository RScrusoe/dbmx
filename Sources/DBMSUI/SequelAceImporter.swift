import CryptoKit
import DBMSFFI
import Foundation

/// One-level Sequel Ace favorite import. The parser intentionally accepts the
/// common Sequel Ace/Sequel Pro export spellings without logging any values.
enum SequelAceImporter {
    enum ImportError: LocalizedError {
        case unreadable
        case noConnections

        var errorDescription: String? {
            switch self {
            case .unreadable: "The Sequel Ace favorites file could not be read."
            case .noConnections: "No connection favorites were recognized in that file."
            }
        }
    }

    static func drafts(from url: URL) throws -> [ExplorerProfileDraft] {
        let data: Data
        do { data = try Data(contentsOf: url) } catch { throw ImportError.unreadable }
        let propertyList: Any
        do {
            propertyList = try PropertyListSerialization.propertyList(from: data, options: [], format: nil)
        } catch {
            throw ImportError.unreadable
        }
        var seen = Set<String>()
        let imported = walk(propertyList, inheritedFolder: "", seen: &seen)
        guard !imported.isEmpty else { throw ImportError.noConnections }
        return imported.map { record in
            ExplorerProfileDraft(
                id: stableID(for: record),
                name: record.name,
                host: record.host,
                port: String(record.port),
                username: record.username,
                password: record.password,
                replaceSavedPassword: true,
                accessMode: .readOnly,
                tlsMode: record.tlsMode,
                defaultDatabase: record.database ?? "",
                folder: record.folder ?? ""
            )
        }
    }

    private struct Record {
        let name: String
        let host: String
        let port: Int
        let username: String
        let password: String
        let database: String?
        let folder: String?
        let tlsMode: ExplorerTLSMode
    }

    private static let childKeys: Set<String> = [
        "children", "items", "favorites", "connections", "folders", "favoritefolders"
    ]
    private static let genericFolders: Set<String> = [
        "favorites", "favoritefolders", "favoritesroot", "connections", "folders", "sequelacefavorites", "sequelprofavorites"
    ]

    private static func walk(_ value: Any, inheritedFolder: String, seen: inout Set<String>) -> [Record] {
        if let dictionary = value as? [String: Any] {
            if let record = connection(in: dictionary, inheritedFolder: inheritedFolder) {
                let key = "\(record.host.lowercased())\u{1f}\(record.port)\u{1f}\(record.name.lowercased())"
                guard seen.insert(key).inserted else { return [] }
                return [record] + children(of: dictionary).flatMap { walk($0, inheritedFolder: record.folder ?? inheritedFolder, seen: &seen) }
            }
            let candidate = first(dictionary, keys: ["folder", "folderName", "group", "groupName", "title", "name"])
            let normalized = candidate.lowercased().replacingOccurrences(of: " ", with: "")
            let folder = candidate.isEmpty || genericFolders.contains(normalized) ? inheritedFolder : candidate
            var nestedResults: [Record] = []
            for (key, child) in dictionary where !childKeys.contains(key.lowercased()) {
                guard child is [String: Any] || child is [Any] else { continue }
                let normalizedKey = key.lowercased().replacingOccurrences(of: " ", with: "")
                let nestedFolder = genericFolders.contains(normalizedKey) ? inheritedFolder : key
                nestedResults.append(contentsOf: walk(child, inheritedFolder: nestedFolder, seen: &seen))
            }
            return children(of: dictionary).flatMap { walk($0, inheritedFolder: folder, seen: &seen) } + nestedResults
        }
        if let array = value as? [Any] {
            return array.flatMap { walk($0, inheritedFolder: inheritedFolder, seen: &seen) }
        }
        return []
    }

    private static func children(of dictionary: [String: Any]) -> [Any] {
        var result: [Any] = []
        for (key, value) in dictionary where childKeys.contains(key.lowercased()) {
            if let array = value as? [Any] { result.append(contentsOf: array) }
            if let nested = value as? [String: Any] { result.append(nested) }
        }
        return result
    }

    private static func connection(in dictionary: [String: Any], inheritedFolder: String) -> Record? {
        let host = first(dictionary, keys: ["host", "hostname", "server", "address"])
        guard !host.isEmpty else { return nil }
        let port = Int(first(dictionary, keys: ["port", "portNumber", "portnumber"])) ?? 3306
        let safePort = (1...65_535).contains(port) ? port : 3306
        let name = first(dictionary, keys: ["favoriteName", "connectionName", "displayName", "name", "title"]).isEmpty
            ? "\(host):\(safePort)"
            : first(dictionary, keys: ["favoriteName", "connectionName", "displayName", "name", "title"])
        let explicitFolder = first(dictionary, keys: ["folder", "folderName", "group", "groupName"])
        let folder = explicitFolder.isEmpty ? inheritedFolder : explicitFolder
        let ssl = first(dictionary, keys: ["sslMode", "tlsMode", "useSSL", "ssl"]).lowercased()
        let tls: ExplorerTLSMode
        if ["0", "false", "no", "disabled", "none"].contains(ssl) {
            tls = .disabled
        } else if ["required", "verifyca", "verifyidentity"].contains(ssl) {
            tls = .required
        } else {
            tls = .preferred
        }
        return Record(
            name: String(name.prefix(256)),
            host: String(host.prefix(255)),
            port: safePort,
            username: String(first(dictionary, keys: ["username", "user", "login"]).prefix(256)),
            password: first(dictionary, keys: ["password", "pass"]),
            database: String(first(dictionary, keys: ["defaultDatabase", "database", "db", "schema"]).prefix(64)).nilIfEmpty,
            folder: String(folder.prefix(128)).nilIfEmpty,
            tlsMode: tls
        )
    }

    private static func first(_ dictionary: [String: Any], keys: [String]) -> String {
        for wanted in keys {
            if let pair = dictionary.first(where: { $0.key.caseInsensitiveCompare(wanted) == .orderedSame }) {
                if let string = pair.value as? String, !string.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    return string.trimmingCharacters(in: .whitespacesAndNewlines)
                }
                if let number = pair.value as? NSNumber { return number.stringValue }
            }
        }
        return ""
    }

    private static func stableID(for record: Record) -> String {
        let stable = [record.folder ?? "", record.name, record.host.lowercased(), String(record.port), record.username].joined(separator: "\u{1f}")
        let digest = Array(SHA256.hash(data: Data(stable.utf8)).prefix(16))
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        let uuid = "\(hex.prefix(8))-\(hex.dropFirst(8).prefix(4))-5\(hex.dropFirst(13).prefix(3))-\(hex.dropFirst(16).prefix(4))-\(hex.dropFirst(20).prefix(12))"
        return UUID(uuidString: uuid)?.uuidString ?? UUID().uuidString
    }
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}
