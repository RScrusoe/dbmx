# MyDBMS Rune application

This is the production UI migration target, separate from the existing Swift app.
It opens its own private application state at
`~/Library/Application Support/MyDBMS Rune/state.sqlite` through
`my-dbms-ffi::ExplorerEngine`. Main profiles are not imported automatically;
synthetic data is used only by explicit test fixtures. The Swift application remains the
behavior and regression baseline until every feature slice has parity.

## Current runnable slice

The Connections/start screen is now a screen-by-screen port of the Swift layout:
grouped connections with Import/Add, saved tab identities, context toolbar, and
adaptive Quick Connect cards. Import uses a native property-list picker and the
Swift-compatible parser; database navigation and bounded page loading run on
workers. Arrow keys move connection focus; Return activates. Recent cards open
on double-click or keyboard activation. The first-screen Rune PNG and element tree
captures use synthetic data. Automatic active-tab restoration
and the cards' default accessibility action remain pending. The database-selected workspace now keeps the same shell and switches the sidebar
to tables. Overview is mounted with worker-backed metadata; row details can open
the full-value cell editor with preview/confirmation and worker dispatch. Remaining
Swift parity is tracked explicitly in TEST_PLAN.md.


The native shell loads connection profile records, selects a connection,
database, and table, browses bounded pages (25/50/100/200), and supports
searchable in-memory catalogs, a text filter, server sort, paging, and explicit
table-catalog and page refresh. Browse, SQL, and Settings are mounted in a compact
sidebar. New/Edit connection actions open a validated profile editor with
worker-backed Test and Save actions; editing keeps the saved password unless the
user enters a replacement. Table switches use the existing Rust session cache;
refresh bypasses that page cache. A Rune `Table` renders the bounded snapshot
with virtual rows, resizable columns, server-side sort requests, multi-row
selection, keyboard navigation, selected-row CSV copy, and a bounded read-only
row inspector.

The SQL console keeps its editor and result page across route changes. It uses the
currently selected profile ID, database, and access mode, and sends execution
through `FfiQueryApi` on a worker. Bounded result preparation also runs on that
worker, with separate query-grid state so Browse keeps its page and selection.
Late results are rejected after either a run generation or profile/database
context changes. Stop prevents later statements and result installation, while an
already-running synchronous FFI call may finish in the background. The Settings
route loads and saves typed connection/query timeout values on workers, including
safe partial-save messages. Startup restore and datetime display controls are
clearly marked unavailable because no consumers are implemented yet. SQL and row
values are not logged.

## Module contracts

- `src/main.rs` owns Rune state, navigation, worker dispatch, and view rendering.
  FFI work stays off the UI thread. Completion handlers ignore results whose
  profile/database/table no longer matches the active selection, and per-catalog
  and page generations also reject stale results when a selection returns to
  the same target. `install_grid_page` preserves same-table column widths by
  column name across refresh and schema changes. For primary-key tables, it
  keeps selection/cursor IDs that still exist in the fresh page and clears all
  interaction state when an ID is stale; Rune exposes no public API for partial
  multi-selection or anchor reconciliation. A no-primary-key page replacement
  always clears ordinal selection. Up to 512 widths and one cursor identity are
  retained with browse controls for the 10 most recently visited tables. These
  sessions are process-only; row snapshots remain in Rust's bounded cache.
- `src/query.rs` and `src/query_view.rs` own the persistent SQL editor/controller
  and host contract. A worker runs `execute_request` through `FfiQueryApi`,
  prepares the bounded result there, then installs it only when both the
  controller generation and active profile/database still match. SQL results
  live in their own grid; switching routes preserves both grids. The engine
  remains the read/write policy boundary, with no extra confirmation dialog.
  Stop cancels later statements and discards stale results, but cannot interrupt
  an in-flight synchronous FFI call.
- `src/settings.rs` and `src/settings_view.rs` expose only the typed connection
  and query timeout settings currently consumed by the engine. Load/save uses
  `FfiSettingsStore` on a worker; save failures use redacted messages and report
  the connection-timeout partial-save case explicitly. Startup restore and
  datetime display are labelled unavailable in the UI.
- `src/profile_editor.rs` and `src/profile_form.rs` implement New/Edit, validation,
  Test, and Save. A new editor session identity plus a per-editor generation
  prevents stale Test/Save completions from changing or closing a newer form.
  Test with a replacement password uses `test_draft_connection`; Test without
  one checks the retained engine credential; Save uses `ExplorerEngine`. Form
  controls scroll inside a centered, bounded panel, with actions fixed in view.
- `src/browse.rs` owns bounded UI session state and case-insensitive catalog
  search. The current filter editor sends one `Contains` predicate. The bounded
  page reports its returned row range and `has_more`; it does not claim a total
  count because the browse API does not return one.
- `src/engine.rs` is the synchronous typed FFI adapter. Call it only from worker
  threads. It uses one Rune session ID, allowlisted page sizes, bounded offset,
  filters and sort, and the existing catalog/cache APIs.
- `src/grid.rs` decodes one bounded `TablePageRecord` with
  `prepare_page(...)` on a worker and swaps it into `GridState` on the UI thread.
  It never fetches. Row/column IDs include table/schema identity; primary-key row
  IDs hash typed key values. Duplicate prepared primary-key IDs are disambiguated
  for every member using page offset and ordinal. Without a primary key, IDs are
  stable only within a page offset and row ordinal. The debug-only `fixture-grid`
  scene is synthetic and never opens the profile store.
- `src/clipboard_export.rs` contains pure CSV and typed JSON serializers with
  canonical ascending, deduplicated index selection. Selected-row CSV is wired
  to the Browse toolbar and Cmd-C; SQL NULL is empty and literal `NULL` remains
  text. Typed JSON preserves numbers, booleans, nested JSON, and SQL NULL using
  the actual chunk kind, and its bounded grid helper rejects selected previews;
  a JSON copy action is not mounted yet. Cmd-C is intercepted only when the
  Browse grid has focus, so Browse filters, SQL, and profile text fields keep
  normal copy behavior.
  The app also has a bounded read-only row inspector.

## Focused checks and visual QA

```sh
cargo +stable fmt --manifest-path apps/rune-dbms/Cargo.toml
cargo +stable test --manifest-path apps/rune-dbms/Cargo.toml
cargo +stable build --manifest-path apps/rune-dbms/Cargo.toml
cargo +stable run --manifest-path apps/rune-dbms/Cargo.toml
```

Rune's documented headless renderer uses the same app/view and renderer. Visual QA
images and element trees go to the ignored `target/visual-qa` directory. The
tree snapshots used for regression tests live in `test-fixtures/ui-snapshots`.
The QA scenes render at 1280×800 and 900×620. Debug scenes use visibly labeled
synthetic values and do not open the profile store. Browse, SQL, and Settings
have dark captures at both sizes. Their render trees have no warnings or
interactive controls outside the viewport. SQL and Browse show the active
synthetic database and access mode.
Long JSON payload cells clip at their column width.

```sh
mkdir -p apps/rune-dbms/target/visual-qa
apps/rune-dbms/target/debug/rune-dbms --snap apps/rune-dbms/target/visual-qa/startup-empty-dark.png \
  --tree apps/rune-dbms/target/visual-qa/startup-empty-dark.tree.json --size 1280x800 --theme dark
apps/rune-dbms/target/debug/rune-dbms --scene fixture-grid \
  --snap apps/rune-dbms/target/visual-qa/fixture-grid-dark.png \
  --tree apps/rune-dbms/target/visual-qa/fixture-grid-dark.tree.json --size 1280x800 --theme dark
apps/rune-dbms/target/debug/rune-dbms --scene fixture-profile-editor \
  --snap apps/rune-dbms/target/visual-qa/profile-editor-dark.png \
  --tree apps/rune-dbms/target/visual-qa/profile-editor-dark.tree.json --size 1280x800 --theme dark
apps/rune-dbms/target/debug/rune-dbms --scene fixture-sql \
  --snap apps/rune-dbms/target/visual-qa/fixture-sql-integrated-dark-900x620.png \
  --tree apps/rune-dbms/target/visual-qa/fixture-sql-integrated-dark-900x620.tree.json --size 900x620 --theme dark
```

The Rune crates are compiled from the ignored checkout at
`../../../../rune`, pinned here to
`f73f72cdc563534e4f7de9f5a79bed007ac42384`. `vendor/*/Cargo.toml` files are
local manifest shims whose library paths point into that checkout; they are not
a full vendoring of Rune's source or dependency manifests. Optional Mermaid and
test-only reference renderer manifests are resolution stubs and are not linked.

## Next implementation slices

1. **Grid parity:** add column selection, multi-column copy, header actions,
   local find, snapshot diff, a typed JSON copy action, full-value inspection, and
   compatibility checks against the Swift grid. Selected-row CSV copy rejects
   truncated previews; the inspector is read-only and scoped to the current
   bounded page. Per-table retention saves widths and one cursor identity, not
   the full Rune selection/anchor state.
2. **Browse workflow:** richer filter rows/operators, exact or estimated counts,
   true in-flight cancellation, and retry parity for catalog failures. Stop
   invalidates the UI generation so a late result cannot install; the current
   engine browse call exposes no cancel token. Synthetic fake-adapter tests pin
   request reuse, explicit-refresh bypass, table-state restoration, and bounded
   session retention; live database behavior remains unverified here.
3. **Investigation workflows:** SQL completion, typed JSON copy action, guarded
   writes and exact previews, overview, command palette/history, tabs/session
   restore, startup/datetime settings consumers, diagnostics, D1, accessibility,
   and native packaging. Reuse existing domain, policy, connectors, and
   persistence.

Track acceptance and dependencies in `FEATURES.html`, `TECH_TASKS.html`, and
`TEST_PLAN.md`. Do not label the complete migration finished until all parity
criteria and repository gates pass.
