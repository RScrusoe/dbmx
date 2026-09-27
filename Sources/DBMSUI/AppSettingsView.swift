import AppKit
import SwiftUI

/// The app's Settings pane. Startup behavior is the only product preference
/// here; it persists through the same durable settings store the session
/// snapshot uses.
public struct AppSettingsView: View {
    @ObservedObject private var viewModel: ExplorerViewModel
    // Accent uses AppStorage/UserDefaults as a hex string on purpose: the
    // neighbouring preferences go through ExplorerViewModel and the Rust
    // settings store, but adding a new FFI call for a purely local UI tint
    // is explicitly out of scope.
    @AppStorage("mydbms.accentColorHex") private var accentHexStorage: String = ""

    public init(viewModel: ExplorerViewModel) {
        self.viewModel = viewModel
    }

    public var body: some View {
        Form {
            Picker("On startup:", selection: startupModeBinding) {
                ForEach(StartupMode.allCases) { mode in
                    Text(mode.displayName).tag(mode)
                }
            }
            .pickerStyle(.radioGroup)
            .accessibilityIdentifier("startup-mode-picker")

            Text(viewModel.startupMode.explanation)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)

            Divider()

            Picker("Timestamps:", selection: timestampModeBinding) {
                ForEach(TimestampDisplayMode.allCases) { mode in
                    Text(mode.displayName).tag(mode)
                }
            }
            .accessibilityIdentifier("default-timestamp-mode-picker")

            Text("Default display for datetime columns. Copy, filter, and edit always use the canonical database value.")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)

            Divider()

            HStack(spacing: Theme.Space.s) {
                ColorPicker("Accent color", selection: accentColorBinding, supportsOpacity: false)
                    .accessibilityIdentifier("accent-color-picker")
                Spacer(minLength: Theme.Space.s)
                Button("Reset to default") { accentHexStorage = "" }
                    .accessibilityIdentifier("accent-color-reset")
                    .disabled(accentHexStorage.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }

            Text("Applies to selection, focus, and prominent controls. Reset restores the built-in teal.")
                .font(Theme.Typography.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)

            Divider()

            HStack(spacing: Theme.Space.s) {
                Text("Connect timeout:")
                TextField("Seconds", value: connectTimeoutBinding, format: .number)
                    .frame(width: 70)
                    .multilineTextAlignment(.trailing)
                    .accessibilityIdentifier("connect-timeout-field")
                Text("seconds")
                    .foregroundStyle(.secondary)
            }

            HStack(spacing: Theme.Space.s) {
                Text("Query timeout:")
                TextField("Seconds", value: queryTimeoutBinding, format: .number)
                    .frame(width: 70)
                    .multilineTextAlignment(.trailing)
                    .accessibilityIdentifier("query-timeout-field")
                Text("seconds")
                    .foregroundStyle(.secondary)
            }

            Text("How long to wait when opening a connection or running a table/query page fetch, from 1 to 600 seconds.")
                .font(Theme.Typography.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(20)
        .frame(width: 420, alignment: .topLeading)
        .task {
            await viewModel.loadStartupModePreference()
            await viewModel.loadDefaultTimestampModePreference()
            await viewModel.loadConnectionTimeoutPreferences()
        }
    }

    private var connectTimeoutBinding: Binding<Int> {
        Binding(
            get: { viewModel.connectTimeoutSeconds },
            set: { viewModel.setConnectTimeoutSeconds($0) }
        )
    }

    private var queryTimeoutBinding: Binding<Int> {
        Binding(
            get: { viewModel.queryTimeoutSeconds },
            set: { viewModel.setQueryTimeoutSeconds($0) }
        )
    }

    private var startupModeBinding: Binding<StartupMode> {
        Binding(
            get: { viewModel.startupMode },
            set: { viewModel.setStartupMode($0) }
        )
    }

    private var timestampModeBinding: Binding<TimestampDisplayMode> {
        Binding(
            get: { viewModel.defaultTimestampMode },
            set: { viewModel.setDefaultTimestampMode($0) }
        )
    }

    private var accentColorBinding: Binding<Color> {
        Binding(
            get: {
                let stored = accentHexStorage.trimmingCharacters(in: .whitespacesAndNewlines)
                if !stored.isEmpty, let custom = Theme.accentNSColor(fromHex: stored) {
                    return Color(nsColor: custom)
                }
                if let fallback = Theme.accentNSColor(fromHex: Theme.defaultAccentHex) {
                    return Color(nsColor: fallback)
                }
                return Theme.accent
            },
            set: { newColor in
                let nsColor = NSColor(newColor)
                if let hex = Theme.hexString(forAccent: nsColor) {
                    accentHexStorage = hex
                }
            }
        )
    }
}
