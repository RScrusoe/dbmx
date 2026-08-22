import DBMSUI
import AppKit
import SwiftUI

@main
struct MyDBMSApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var explorerViewModel = ExplorerViewModel.live()

    var body: some Scene {
        WindowGroup {
            NativeShellView(
                viewModel: explorerViewModel
            )
            .frame(minWidth: 900, minHeight: 620)
            .onAppear { appDelegate.attach(viewModel: explorerViewModel) }
        }
        .defaultSize(width: 1280, height: 800)
        .windowResizability(.contentMinSize)
        .commands {
            ExplorerTabCommands()
        }

        Settings {
            AppSettingsView(viewModel: explorerViewModel)
        }
    }
}

private struct ExplorerTabCommands: Commands {
    @FocusedValue(\.explorerCommandActions) private var actions

    var body: some Commands {
        CommandGroup(after: .newItem) {
            Button("New Tab") {
                actions?.createTab()
            }
            .keyboardShortcut("t", modifiers: .command)
            .disabled(actions?.canCreateTab != true)

            Button("Duplicate Tab") {
                actions?.duplicateTab()
            }
            .keyboardShortcut("d", modifiers: .command)
            .disabled(actions?.canDuplicateTab != true)

            Divider()

            Button("Next Tab") {
                actions?.nextTab()
            }
            .keyboardShortcut(.tab, modifiers: .control)
            .disabled(actions?.canCycleTabs != true)

            Button("Previous Tab") {
                actions?.previousTab()
            }
            .keyboardShortcut(.tab, modifiers: [.control, .shift])
            .disabled(actions?.canCycleTabs != true)

            Button("Refresh Table") {
                actions?.refreshTable()
            }
            .keyboardShortcut("r", modifiers: .command)
            .disabled(actions?.canRefreshTable != true)

            Divider()

            Button("Previous Table") {
                actions?.goToPreviousTable()
            }
            .keyboardShortcut("-", modifiers: .control)
            .disabled(actions?.canGoToPreviousTable != true)

            Button("Next Table") {
                actions?.goToNextTable()
            }
            .keyboardShortcut("+", modifiers: .control)
            .disabled(actions?.canGoToNextTable != true)

            Divider()

            Button("Toggle Investigation Scratchpad") {
                actions?.toggleScratchpad()
            }
            .keyboardShortcut("y", modifiers: [.command, .shift])
        }
    }
}

@MainActor
private final class AppDelegate: NSObject, NSApplicationDelegate {
    private weak var viewModel: ExplorerViewModel?

    func attach(viewModel: ExplorerViewModel) {
        self.viewModel = viewModel
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        DispatchQueue.main.async {
            guard let window = NSApp.windows.first else { return }
            window.isOpaque = true
            window.backgroundColor = .windowBackgroundColor
            window.titleVisibility = .hidden
            window.title = ""
            window.titlebarAppearsTransparent = true
            window.styleMask.insert(.fullSizeContentView)
            window.makeKeyAndOrderFront(nil)
        }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let viewModel else { return .terminateNow }
        let finished = CompletionFlag()
        Task { [viewModel] in
            await viewModel.flushPendingSaves()
            finished.set()
        }
        let deadline = Date().addingTimeInterval(2)
        while !finished.isSet && Date() < deadline {
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
        }
        return .terminateNow
    }
}

private final class CompletionFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var isSetStorage = false

    var isSet: Bool { lock.withLock { isSetStorage } }
    func set() { lock.withLock { isSetStorage = true } }
}
