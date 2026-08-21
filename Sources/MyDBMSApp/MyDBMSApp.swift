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
        }
    }
}

@MainActor
private final class AppDelegate: NSObject, NSApplicationDelegate {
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
}
