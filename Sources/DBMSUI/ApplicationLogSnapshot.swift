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
    public static let maximumSnapshotCount = 10
    public static let maximumSnapshotBytes = 25 * 1024 * 1024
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
            "mydbms-\(Int(Date().timeIntervalSince1970 * 1_000))-\(UUID().uuidString.lowercased()).log",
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
            pruneSnapshots(in: logDirectory, fileManager: fileManager)
            return url
        } catch {
            try? fileManager.removeItem(at: temporaryURL)
            throw error
        }
    }

    static func pruneSnapshots(in directory: URL, fileManager: FileManager = .default) {
        guard let urls = try? fileManager.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else { return }

        let snapshots = urls
            .filter { $0.lastPathComponent.hasPrefix("mydbms-") && $0.pathExtension == "log" }
            .sorted { $0.lastPathComponent > $1.lastPathComponent }
            .map { url in
                let attributes = try? fileManager.attributesOfItem(atPath: url.path)
                let bytes = (attributes?[.size] as? NSNumber)?.intValue ?? 0
                return (url, bytes)
            }

        var keptCount = 0
        var keptBytes = 0
        for snapshot in snapshots {
            if keptCount < maximumSnapshotCount,
               keptBytes + snapshot.1 <= maximumSnapshotBytes
            {
                keptCount += 1
                keptBytes += snapshot.1
            } else {
                try? fileManager.removeItem(at: snapshot.0)
            }
        }
    }
}
