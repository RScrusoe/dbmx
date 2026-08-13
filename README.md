# MyDBMS

Native Apple-Silicon macOS database workstation built with SwiftUI/AppKit and a Rust engine.

## Requirements

- Apple Silicon Mac running macOS 15 or newer
- Full Xcode selected with `xcode-select`
- Rust stable toolchain with `rustfmt` and `clippy`

Install Rust:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile default
source "$HOME/.cargo/env"
```

After installing Xcode from the App Store, select and initialize it:

```sh
sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
sudo xcodebuild -license accept
sudo xcodebuild -runFirstLaunch
```

## Development

Open `Package.swift` in Xcode for the macOS application and Swift tests. The application targets macOS 15. The Rust workspace is rooted at `Cargo.toml`.

Run every automated check from the project root:

```sh
./scripts/check.sh
```

Build a normal local `.app` bundle and launch it with correct macOS activation/focus:

```sh
make run
```

The runnable bundle is created at `.build/MyDBMS.app`. You can subsequently double-click that bundle in Finder; rerun `make run` after source changes. Use `make check` for the complete automated suite.

To watch secret-safe Swift and Rust application logs while using the app, run this in a second terminal:

```sh
make logs
```

This streams the app's Swift and Rust events from macOS Unified Logging. Events report only fixed event names, outcomes, phase durations, pool/cache use, schema version, estimated cache bytes, and bounded counts; they never log connection details, database/table names, SQL, credentials, or row values. You can also open **Console.app**, select the current MyDBMS process, and search for subsystem <code>dev.mydbms.prototype</code>.

To inspect process-level memory reported by macOS, run:

```sh
make metrics
```

`make metrics` reports RSS/VSZ for the running app; `make logs` reports app-owned cache estimates and the configured 1 GiB ceiling.

In the app, choose **Add Connection**, enter a name, host, and port, use **Test Connection**, then **Save**. Username and password are optional, including for databases reached through an SDM tunnel. Command-T opens a blank tab: choose a connection from the persistent sidebar list, then choose a database. The picker shows the five most-recently used databases first. Command-D duplicates the active connection, database, and selected table; Control-Tab and Control-Shift-Tab cycle tabs with wraparound. Database names (up to the supported 5,000) are fetched once per connection and searched in memory; use the database refresh button to replace that catalog. Table names are cached per database; use **Reload Tables** to replace the active database’s table list. The development process cache is capped at 1 GiB (128 MiB catalogs plus 896 MiB table pages). The table toolbar starts at 25 rows and provides 25/50/100/200-row pages, first/previous/next navigation, row refresh, single-column sorting, and contains/equal/null filters. Select rows and press Command-C to copy tab-separated values. Profile metadata, recent database-choice history, and prototype cleartext credentials persist in `~/Library/Application Support/MyDBMS/state.sqlite`; catalogs and rows remain process-only. Broader retained table-workspace behavior is on hold under F-005/T-009.

The check command builds the Rust engine for <code>aarch64-apple-darwin</code>, regenerates the pinned UniFFI Swift bindings, statically links the engine into the Swift executable, and runs both Rust and Swift test suites. Open <code>Package.swift</code> in Xcode only after running the check once so the generated bindings and native archive exist.

Machine-local connection bootstrap data belongs in `.local/connections.yaml`. The directory is ignored, the file must remain owner-readable only (`0600`), and it must never be bundled, committed, logged, or used in fixtures/generated artifacts. During the local-only prototype, cleartext credentials may be stored through the credential-provider interface in the private owner-only SQLite database. T-011 replaces readable-at-rest credentials with encrypted storage before distribution.

## Toolchain baseline

Verified on 2026-08-13:

- Apple Silicon (`arm64`), macOS 26.6
- Xcode 26.6 (build 17F113), Apple Swift 6.3.3
- Rust 1.97.1 and Cargo 1.97.1
