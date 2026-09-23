import DBMSUI
import DBMSFFI
import AppKit
import SwiftUI

@main
struct MyDBMSApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var explorerViewModel = ExplorerViewModel.live()
    @StateObject private var diagnosticsStore = DiagnosticsStore.shared
    @Environment(\.openWindow) private var openWindow

    var body: some Scene {
        WindowGroup {
            ZStack(alignment: .topTrailing) {
                NativeShellView(viewModel: explorerViewModel)
                    .frame(minWidth: 900, minHeight: 620)
                DiagnosticsCaptureIndicator(state: diagnosticsStore.captureState) {
                    openWindow(id: "diagnostics")
                }
                .padding(.top, 10)
                .padding(.trailing, 14)
            }
            .mydbmsAppearance()
            .onAppear {
                appDelegate.attach(viewModel: explorerViewModel)
                diagnosticsStore.attach(transport: GeneratedDiagnosticsClient.live)
            }
            .onChange(of: explorerViewModel.openDiagnosticsRequest) { _, request in
                guard request > 0 else { return }
                openWindow(id: "diagnostics")
            }
        }
        .defaultSize(width: 1280, height: 800)
        // The tab strip is the window's top row. A visible title bar would
        // put an empty band above it that carries no information.
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentMinSize)
        .commands {
            ExplorerTabCommands()
            DiagnosticsCommands()
        }

        Window("Diagnostics", id: "diagnostics") {
            DiagnosticsWindowView(store: diagnosticsStore)
        }
        .defaultSize(width: 1_180, height: 760)

        Settings {
            AppSettingsView(viewModel: explorerViewModel)
                .mydbmsAppearance()
        }
    }
}

private struct DiagnosticsCommands: Commands {
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(after: .windowArrangement) {
            Button("Diagnostics") {
                openWindow(id: "diagnostics")
            }
            .keyboardShortcut("d", modifiers: [.command, .shift])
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

            Button("Close Tab") {
                actions?.closeTab()
            }
            .keyboardShortcut("w", modifiers: .command)
            .disabled(actions == nil)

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

            Divider()

            ForEach(0..<8, id: \.self) { index in
                Button("Tab \(index + 1)") {
                    actions?.selectTab(index)
                }
                .keyboardShortcut(KeyEquivalent(Character(String(index + 1))), modifiers: .command)
                .disabled(index >= (actions?.tabCount ?? 0))
            }

            Button("Refresh Table") {
                actions?.refreshTable()
            }
            .keyboardShortcut("r", modifiers: .command)
            .disabled(actions?.canRefreshTable != true)

            Button("Find in Page…") {
                actions?.findInGrid()
            }
            .keyboardShortcut("f", modifiers: .command)
            .disabled(actions?.canFindInGrid != true)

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
        FirstClickSupport.enable()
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
