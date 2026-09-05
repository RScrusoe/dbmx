import Foundation

public enum ApplicationLogSnapshotError: LocalizedError, Sendable, Equatable {
    case commandFailed(Int32)
    case unableToOpen

    public var errorDescription: String? {
        switch self {
        case let .commandFailed(status):
            "macOS could not read the application log (status \(status))."
        case .unableToOpen:
            "The application log snapshot could not be opened."
        }
    }
}

/// Exports only the secret-safe Unified Logging stream, never the ephemeral
/// Diagnostics SQL/parameter trace.
public enum ApplicationLogSnapshot {
    public static let subsystem = "dev.mydbms.prototype"
    public static let logExecutable = URL(fileURLWithPath: "/usr/bin/log")
    public static let commandArguments = [
        "show",
        "--style", "compact",
        "--info",
        "--debug",
        "--last", "1h",
        "--predicate", "subsystem == \"\(subsystem)\""
    ]
    public static let logDirectory = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Logs/MyDBMS", isDirectory: true)

    public static func create() async throws -> URL {
        try await Task.detached(priority: .userInitiated) {
            try createSynchronously()
        }.value
    }

    private static func createSynchronously() throws -> URL {
        let fileManager = FileManager.default
        try fileManager.createDirectory(
            at: logDirectory,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )

        let url = logDirectory.appendingPathComponent(
            "mydbms-\(UUID().uuidString.lowercased()).log",
            isDirectory: false
        )
        let temporaryURL = logDirectory.appendingPathComponent(
            ".\(url.lastPathComponent).partial",
            isDirectory: false
        )
        guard fileManager.createFile(
            atPath: temporaryURL.path,
            contents: nil,
            attributes: [.posixPermissions: 0o600]
        ) else {
            throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: temporaryURL.path])
        }

        do {
            let output = try FileHandle(forWritingTo: temporaryURL)
            let process = Process()
            process.executableURL = logExecutable
            process.arguments = commandArguments
            process.standardOutput = output
            process.standardError = FileHandle.nullDevice

            let terminationStatus: Int32
            do {
                try process.run()
                process.waitUntilExit()
                terminationStatus = process.terminationStatus
                try output.close()
            } catch {
                try? output.close()
                throw error
            }

            guard terminationStatus == 0 else {
                throw ApplicationLogSnapshotError.commandFailed(terminationStatus)
            }
            try fileManager.moveItem(at: temporaryURL, to: url)
            return url
        } catch {
            try? fileManager.removeItem(at: temporaryURL)
            throw error
        }
    }
}
