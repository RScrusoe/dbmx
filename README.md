# dbmx

```sh
curl -fsSLo /tmp/dbmx-macos-arm64.zip https://github.com/RScrusoe/dbmx/releases/latest/download/dbmx-macos-arm64.zip && ditto -xk /tmp/dbmx-macos-arm64.zip /Applications && open "/Applications/MyDBMS Rune.app"
```

Blazingly fast, obsessively convenient, full of aha moments — yet another database explorer for Mac, except this one actually feels good to use.

dbmx is a native Apple-Silicon macOS database workstation: a Rust engine behind a Rust + Rune UI. It is designed for quick navigation, table browsing, filtering, and repeated movement through an active data-investigation context without unnecessary refetching or state loss.

## Features

- Native Mac app (Rust + Rune UI), no installed runtime or database driver
- Rust domain engine with MySQL 8+ support (SQLite planned next)
- Connection profiles with explicit read-only/read-write access modes
- Bounded pagination, persistent filter bar, sortable columns
- Retained table sessions: returning to a visited table restores its snapshot and UI state without refetching
- In-memory database/table catalogs with search and explicit refresh
- Cell inspector with JSON formatting, find/highlight navigation, and safe editing for read/write profiles
- Export selected rows as JSON/CSV/INSERT SQL; Sequel Ace favorites import

## Requirements

- Apple Silicon Mac running macOS 15 or newer
- Xcode Command Line Tools (the macOS linker and SDK)
- Rust stable toolchain with `rustfmt` and `clippy`

Install Rust:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile default
source "$HOME/.cargo/env"
```

If the command line tools are missing: `xcode-select --install`.

Fetch the pinned [Rune](https://github.com/anomalyco/rune) checkout into `rune/` (details in [apps/rune-dbms/vendor/README.md](apps/rune-dbms/vendor/README.md)):

```sh
git clone https://github.com/anomalyco/rune.git rune
git -C rune checkout cca5df6fafb4721d96fe105f126ebfd2ec351bb6
```

## Build and run

```sh
make run      # rebuild and launch the app
make reopen   # close running instances, rebuild, relaunch
make open     # launch the last built app without rebuilding
```

The bundle is written to `.build/rune/MyDBMS Rune.app` (bundle id `dev.mydbms.rune`). The first build compiles the whole Rune workspace in release mode for `aarch64-apple-darwin` and takes several minutes; later builds are incremental.

## Test

```sh
make check    # fast gate (no Docker): fmt, clippy and all Rust + Rune app tests
```

Live MySQL integration tests require Docker Desktop:

```sh
make test-integration             # ephemeral mysql:8.0 container on 127.0.0.1:13306
make test-integration --keep      # keep the container running while iterating
```

Scoped iteration:

```sh
cargo test -p my-dbms-connectors --lib
cargo test -p my-dbms-ffi --lib
cargo test --manifest-path apps/rune-dbms/Cargo.toml -- <name>
```

## Install

Run the command at the top, or download the latest `dbmx-macos-arm64.zip` from [Releases](https://github.com/RScrusoe/dbmx/releases), unzip it, and drag `MyDBMS Rune.app` into `/Applications`.

The bundle is ad-hoc signed and not notarized, so Gatekeeper asks the first time: right-click the app and choose **Open** (or `xattr -cr "/Applications/MyDBMS Rune.app"`).

## Release

Build the bundle, zip it, tag, and publish:

```sh
make reopen
ditto -c -k --keepParent ".build/rune/MyDBMS Rune.app" "dbmx-macos-arm64.zip"
git tag <version> && git push origin <version>
gh release create <version> "dbmx-macos-arm64.zip" --title "dbmx <version>" --notes "..."
```

## Development logs and metrics

```sh
make logs      # stream secret-safe app events from Unified Logging
make metrics   # report RSS/VSZ for the running app
```

The app writes telemetry to macOS Unified Logging rather than a live text file. In Diagnostics, **Open Logs…** creates a secret-safe snapshot of the last hour at `~/Library/Logs/MyDBMS/` and opens it in the default app or an app you choose. Snapshots retain at most 10 files and 25 MiB. This is separate from the in-memory SQL/parameter trace, which is never exported.

Events report only fixed event names, outcomes, phase durations, safe connection-failure categories, pool/cache use, schema version, estimated cache bytes, and bounded counts; they never log connection details, database/table names, SQL, credentials, or row values.

## Usage analytics (local only)

```sh
make usage-report   # read-only flow report (7/30/90-day windows) from the local store
```

Store: `~/Library/Application Support/MyDBMS/state.sqlite`, table `usage_events` (90-day / 20 MiB cap, idle-only cleanup). Columns: `recorded_at`, `event_kind` (`browse_page|table_open|filter_apply|filter_clear|sort_apply|session_probe|session_restore|inspector_open|query_run|session_summary`), `offset_bucket` (0 first page / 1 page 2 / 2 deeper), `page_size`, `filter_count`, `has_explicit_sort`, `refresh`, `cache_hit`, `tab_count`, `duration_ms`, `profile_name`, `database_name`, `table_name`, `sort_column`, `sort_indexed`, `limit_value`, `offset_value`, `filter_summary` (JSON column/operator descriptors, no values), `sql_text` (empty unless `USAGE_LOG_RAW_SQL` in `rust/ffi/src/lib.rs` is set to `true` for a local analysis build). Never stored: credentials, hosts, ports, filter/cell values in structured fields. Key query — pagination shares: `SELECT offset_bucket, COUNT(*) FROM usage_events WHERE event_kind='browse_page' AND recorded_at >= strftime('%s','now','-7 days') GROUP BY offset_bucket;` (swap `-7 days` for 30/90).

## Toolchain baseline

Verified on 2026-08-13:

- Apple Silicon (`arm64`), macOS 26.6
- Xcode 26.6 (build 17F113), Apple Swift 6.3.3
- Rust 1.97.1 and Cargo 1.97.1

## App state

The app keeps its own state under `~/Library/Application Support/MyDBMS Rune/` (SQLite), its `dev.mydbms.rune` preferences, and log snapshots in `~/Library/Logs/MyDBMS Rune`. It does not import or modify profiles, settings or saved sessions from the older Swift app.

## Security note

Saved connection passwords are stored unencrypted in the local app database. The file is readable only by your macOS user (mode `0600`), but anything running as you can read it. Prefer read-only or short-lived database credentials.

## License

[MIT](LICENSE)
