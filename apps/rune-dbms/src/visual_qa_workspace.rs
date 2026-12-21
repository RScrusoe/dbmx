use super::*;
use std::path::Path;

/// Window used for structural snapshots. One fixed size keeps goldens small and
/// makes a key or layout regression visible without pixel-level noise.
pub(crate) const SNAPSHOT_SIZE: (f32, f32) = (1280.0, 800.0);

pub(crate) fn mount_snapshot_runtime(state: State) -> rune::Runtime<State> {
    let mut runtime =
        rune::Runtime::new(state, crate::view, SNAPSHOT_SIZE, rune::Env::new(true, 1.0));
    runtime.frame(0.0);
    runtime
}

fn escape_snapshot_field(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// Filter rows use a process-wide generated id. Their key shape is stable, so
/// snapshot the shape and not the number.
fn normalize_volatile_key(key: &str) -> String {
    const PREFIXES: [&str; 7] = [
        "filter-row-scroll-",
        "filter-row-",
        "filter-enabled-",
        "filter-column-",
        "filter-operator-",
        "filter-value-",
        "filter-remove-",
    ];
    for prefix in PREFIXES {
        let Some(rest) = key.strip_prefix(prefix) else {
            continue;
        };
        let digits_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits_end > 0 && (digits_end == rest.len() || rest.as_bytes()[digits_end] == b'-') {
            return format!("{prefix}#{}", &rest[digits_end..]);
        }
    }
    key.to_owned()
}

fn serialize_element_tree(runtime: &rune::Runtime<State>) -> String {
    let mut lines = runtime
        .elements()
        .into_iter()
        .map(|element| {
            let key = escape_snapshot_field(&normalize_volatile_key(
                element.key.as_deref().unwrap_or(""),
            ));
            let label = escape_snapshot_field(element.label.as_deref().unwrap_or(""));
            let visible = element.visible[2] > 0.0 && element.visible[3] > 0.0;
            let line = format!(
                "{key}|{}|{label}|{visible}|{}",
                element.role, element.focused
            );
            (key, element.path, line)
        })
        .collect::<Vec<_>>();
    lines.sort();
    let mut text = lines
        .into_iter()
        .map(|(_, _, line)| line)
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    text
}

fn tree_diff(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let (mut i, mut j) = (0, 0);
    let mut diff = Vec::new();
    while i < expected_lines.len() || j < actual_lines.len() {
        if expected_lines.get(i) == actual_lines.get(j)
            && i < expected_lines.len()
            && j < actual_lines.len()
        {
            i += 1;
            j += 1;
        } else if let Some(offset) = actual_lines[j..]
            .iter()
            .position(|line| Some(*line) == expected_lines.get(i).copied())
        {
            for line in &actual_lines[j..j + offset] {
                diff.push(format!("+{line}"));
            }
            j += offset;
        } else if i < expected_lines.len() {
            diff.push(format!("-{}", expected_lines[i]));
            i += 1;
        } else {
            diff.push(format!("+{}", actual_lines[j]));
            j += 1;
        }
    }
    let total = diff.len();
    diff.truncate(80);
    if total > diff.len() {
        diff.push(format!("... {} more changed lines", total - diff.len()));
    }
    diff.join("\n")
}

pub(crate) fn capture_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("target/visual-qa")
}

/// Compares the mounted element tree against a committed golden. Rects, opacity
/// and animation-only fields are deliberately excluded: a key, role, label or
/// visibility change is the regression this catches.
pub(crate) fn assert_element_tree_snapshot(name: &str, runtime: &rune::Runtime<State>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-fixtures/ui-snapshots")
        .join(format!("{name}.tree.snapshot.txt"));
    let actual = serialize_element_tree(runtime);
    if std::env::var_os("MYDBMS_REBASELINE_TREE").is_some() {
        std::fs::write(&path, &actual)
            .unwrap_or_else(|err| panic!("could not re-baseline {}: {err}", path.display()));
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!("missing golden {} ({err}); re-baseline with MYDBMS_REBASELINE_TREE=1 cargo test --manifest-path apps/rune-dbms/Cargo.toml visual_qa_snapshot", path.display())
    });
    assert!(
        expected == actual,
        "element tree drift in {name} (expected `-`, actual `+`):\n{}\n\nReview the diff, then re-baseline with MYDBMS_REBASELINE_TREE=1 cargo test --manifest-path apps/rune-dbms/Cargo.toml visual_qa_snapshot",
        tree_diff(&expected, &actual)
    );
}

fn state_query_idle() -> State {
    let mut state = State::default();
    crate::fixture_grid_scene(&mut state);
    state.route = Route::Sql;
    state.query_model = query::query_view::QueryConsoleModel::default();
    state.query_model.message = "Write a query and press Command-Return".into();
    state
}

fn state_query_results() -> State {
    let mut state = State::default();
    crate::fixture_sql_scene(&mut state);
    state
}

fn state_query_run_menu() -> State {
    let mut state = state_query_results();
    state.query_model.run_menu_open = true;
    state
}

/// The editor dragged to its minimum height, so the results pane owns most of
/// the workspace.
fn state_query_editor_min() -> State {
    let mut state = state_query_results();
    state.query_editor_height = theme::size::query_editor_min;
    state
}

fn state_query_completion() -> State {
    let mut state = state_query_results();
    state.query_model.editor = TextEdit::new("SELECT id, email FROM customers WHERE id = 42;");
    state.query_model.completion.visible = true;
    state.query_model.completion.items = vec![
        my_dbms_ffi::SqlCompletionRecord {
            kind: my_dbms_ffi::SqlCompletionKind::Keyword,
            label: "SELECT".into(),
            detail: "keyword".into(),
        },
        my_dbms_ffi::SqlCompletionRecord {
            kind: my_dbms_ffi::SqlCompletionKind::Table,
            label: "customers".into(),
            detail: "table".into(),
        },
        my_dbms_ffi::SqlCompletionRecord {
            kind: my_dbms_ffi::SqlCompletionKind::Column,
            label: "email".into(),
            detail: "column".into(),
        },
    ];
    state.query_model.completion.selected_index = 0;
    state
}

fn state_query_error() -> State {
    let mut state = state_query_idle();
    state.query_model.editor = TextEdit::new("SELEC id FROM customers;");
    state.query_model.error = Some("Query failed: syntax error near SELEC".into());
    state.query_model.message = "Run failed.".into();
    state
}

fn state_query_running() -> State {
    let mut state = state_query_idle();
    state.query_model.editor = TextEdit::new("SELECT id, email FROM customers WHERE id = 42;");
    let context = query::QueryContext {
        profile_id: "fixture-profile-01".into(),
        database: "tenant_01".into(),
        access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
    };
    if let query::PrepareQuery::Dispatch(request) = state.query_model.controller.prepare(
        &context,
        &state.query_model.editor.text,
        0,
        query::StatementSelection::Current,
        state.query_model.row_limit,
    ) {
        state.query_model.active_token = Some(request.token);
        state.query_model.message = "Running query…".into();
    }
    state
}

fn state_query_multi_statement() -> State {
    let mut state = state_query_idle();
    state.query_model.editor = TextEdit::new(
        "SELECT id, email FROM customers WHERE id = 42;\n\
         SELECT COUNT(*) AS orders, SUM(total) AS revenue FROM orders WHERE created_at > '2026-01-01';\n\
         SELECT status, COUNT(*) FROM invoices GROUP BY status ORDER BY status;",
    );
    state.query_model.message =
        "3 statements ready · Run Statement uses the one under the caret".into();
    state
}

fn large_query_page() -> TablePageRecord {
    let columns = vec![
        TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        },
        TableColumnRecord {
            name: "email".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "status".into(),
            data_type: "VARCHAR(24)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "note".into(),
            data_type: "TEXT".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        },
    ];
    let statuses = ["ok", "pending", "failed", "retry"];
    let emails = (1..=40)
        .map(|i| format!("user{i:02}@tenant{:02}.example.test", (i % 8) + 1))
        .collect::<Vec<_>>();
    let status_values = (0..40).map(|i| statuses[i % 4].to_owned()).collect();
    let notes = (1..=40)
        .map(|i| {
            format!(
                "tenant_{:02} investigation note with a deliberately long suffix to force column clipping in the results grid",
                (i % 8) + 1
            )
        })
        .collect();
    TablePageRecord {
        columns: Some(columns),
        column_chunks: vec![
            ColumnChunk {
                kind: ColumnKind::SignedInteger,
                null_bitmap: Vec::new(),
                int64_values: (1..=40).collect(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
            ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: emails,
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
            ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: status_values,
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
            ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: vec![0b0000_0100, 0, 0, 0, 0],
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: notes,
                binary_values: Vec::new(),
                truncated_bitmap: vec![0b0000_0001, 0, 0, 0, 0],
            },
        ],
        offset: 0,
        page_size: 100,
        has_more: true,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 40,
        column_count: 4,
        schema_generation: 1,
        effective_sort: None,
    }
}

fn state_query_large_find() -> State {
    let mut state = state_query_results();
    let page = large_query_page();
    let prepared = grid::prepare_page("synthetic-query-large", &page, None)
        .expect("large visual query fixture is valid");
    state.query_grid.install_page(prepared);
    state.query_model.result_rows = page.row_count as usize;
    state.query_model.has_more = true;
    state.query_model.last_run_sql =
        "SELECT id, email, status, note FROM customers WHERE note LIKE '%tenant%' LIMIT 40;".into();
    state.query_model.message = "40 rows · first page of 200".into();
    state.query_find_visible = true;
    state.query_find_text.replace_text("tenant");
    state.query_grid.set_find_query("tenant".into());
    state
}

fn state_query_explain() -> State {
    let mut state = state_query_results();
    let context = query::QueryContext {
        profile_id: "fixture-profile".into(),
        database: "fixture_database".into(),
        access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
    };
    let request = match state.query_model.controller.prepare_explain(
        &context,
        "SELECT c.id, c.email FROM customers c WHERE c.tenant_id = 7;".into(),
        false,
    ) {
        query::PrepareExplain::Dispatch(request) => request,
        other => panic!("expected an armed explain request, got {other:?}"),
    };
    let node = |id, operation: &str, detail: &str, children| my_dbms_ffi::ExplainPlanNode {
        id,
        operation: operation.into(),
        detail: Some(detail.into()),
        estimated_cost: Some(12.5),
        estimated_rows: Some(42.0),
        actual_rows: None,
        actual_time_ms: None,
        children,
    };
    let plan = my_dbms_ffi::ExplainPlan {
        root: Some(node(
            1,
            "QUERY_BLOCK",
            "customers · ref · idx_tenant_email",
            vec![
                node(
                    2,
                    "TABLE",
                    "customers · ALL · NULL",
                    vec![node(3, "FILTER", "tenant_id = 7", vec![])],
                ),
                node(4, "SORT", "Using filesort", vec![]),
            ],
        )),
        node_count: 4,
        truncated: false,
        analyze: false,
    };
    assert!(state
        .query_model
        .controller
        .accept_explain_result(request.generation, Ok(plan)));
    state.query_model.message = "Query plan ready.".into();
    state
}

fn state_query_inspector() -> State {
    let mut state = state_query_results();
    let page = large_query_page();
    let prepared = grid::prepare_page("synthetic-query-inspector", &page, None)
        .expect("inspector visual query fixture is valid");
    state.query_grid.install_page(prepared);
    state.query_model.result_rows = page.row_count as usize;
    state.query_inspector = query::query_view::capture_query_inspector(&state.query_grid, 0);
    assert!(state.query_inspector.is_some(), "query inspector captured");
    state
}

pub(crate) fn state_query_idle_for_test() -> State {
    state_query_idle()
}

pub(crate) fn state_query_large_find_for_test() -> State {
    state_query_large_find()
}

#[cfg(debug_assertions)]
pub(crate) fn state_query_running_for_test() -> State {
    state_query_running()
}

#[cfg(debug_assertions)]
pub(crate) fn state_query_error_for_test() -> State {
    state_query_error()
}

fn state_query_scratchpad() -> State {
    let mut state = state_query_results();
    crate::fixture_scratchpad_scene(&mut state);
    state.route = Route::Sql;
    state
}

fn state_settings_populated() -> State {
    let mut state = State::default();
    state.route = Route::Settings;
    let settings = crate::settings::AppSettings {
        startup_mode: crate::settings::StartupMode::Resume,
        default_timestamp_mode: crate::settings::TimestampDisplayMode::Local,
        theme_mode: crate::settings::ThemeMode::System,
        connect_timeout_seconds: Some(15),
        query_timeout_seconds: Some(120),
    };
    state.settings.settings = settings;
    state.settings.connect_timeout = TextEdit::new("15");
    state.settings.query_timeout = TextEdit::new("120");
    state.settings.accent_input = TextEdit::new("#3b82f6");
    state.settings.accent_applied = Some("#3b82f6".into());
    state.settings.accent_customized = true;
    state.settings.loading = false;
    state.settings.saving = false;
    state.settings.message = "Settings are stored on this Mac.".into();
    state.settings.error = None;
    state.settings_loaded = true;
    state
}

fn state_settings_loading() -> State {
    let mut state = State::default();
    state.route = Route::Settings;
    state.settings.begin_load();
    state
}

fn state_settings_save_failure() -> State {
    let mut state = state_settings_populated();
    if let Ok(crate::settings_view::SettingsAction::Save { generation, .. }) =
        state.settings.begin_save()
    {
        state.settings.accept_save(
            generation,
            Err::<(), _>("synthetic settings storage failure"),
        );
    }
    state
}

fn state_overview() -> State {
    let mut state = State::default();
    crate::fixture_grid_scene(&mut state);
    state.route = Route::Overview;
    state.overview.loading = false;
    state.overview.error = None;
    state.overview.data = Some(my_dbms_ffi::TableOverviewRecord {
        columns: state.grid.column_metadata().to_vec(),
        indexes: vec![],
        stats: my_dbms_ffi::TableStatsRecord {
            engine: Some("InnoDB".into()),
            collation: Some("utf8mb4_0900_ai_ci".into()),
            comment: Some("Synthetic metadata only".into()),
            estimated_rows: Some(1200),
            data_length: Some(16384),
            index_length: Some(8192),
            created_at: None,
            updated_at: None,
            data_free: Some(0),
            avg_row_length: Some(42),
            row_format: Some("Dynamic".into()),
            charset: Some("utf8mb4".into()),
            auto_increment_next: Some(1201),
        },
    });
    state
}

/// Two open tabs showing the same table name from different databases, so the
/// tab strip appends each database and draws the profile colour cap.
fn state_tabs_name_clash() -> State {
    let mut state = State::default();
    crate::fixture_grid_scene(&mut state);
    state
        .color_tags
        .insert("fixture-profile".into(), "blue".into());
    if let Some(workspace) = state.tabs.as_mut() {
        workspace
            .add_blank(|| ("rune-tab-clash".into(), "rune-tab-clash-session".into()))
            .expect("a second context tab fits under the cap");
        workspace.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("fixture-profile".into()),
            database: Some("second_database".into()),
            table: Some("fixture_events".into()),
        };
        let _ = workspace.select(0);
    }
    tabs_host::refresh_presentations(&mut state);
    state
}

fn state_scratchpad() -> State {
    let mut state = State::default();
    crate::fixture_scratchpad_scene(&mut state);
    state
}

fn state_command_palette() -> State {
    let mut state = State::default();
    crate::fixture_grid_scene(&mut state);
    crate::navigation_host::show_palette(&mut state);
    state
}

/// The actions layer, so the grouped action list (Navigate · Table · Query ·
/// Connection · Diagnostics · App) is mounted.
fn state_command_palette_actions() -> State {
    let mut state = state_command_palette();
    state.palette_layer = command_palette::Layer::Actions;
    command_palette_view::CommandPaletteHost::palette_query_changed(&mut state);
    state
}

fn state_database_chooser_loading() -> State {
    let mut state = connections::fixture_state();
    state.database_select_open = true;
    state.database_catalog_loading = true;
    state.database_catalog_error = None;
    state.databases = Vec::new();
    state.database = None;
    state.database_chooser_highlight = None;
    state
}

fn state_database_chooser_error() -> State {
    let mut state = connections::fixture_state();
    state.database_select_open = true;
    state.database_catalog_loading = false;
    state.database_catalog_error = Some("Could not load databases.".into());
    state.databases = Vec::new();
    state.database = None;
    state.database_chooser_highlight = None;
    state
}

fn state_database_chooser_ready() -> State {
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    state.database_select_open = true;
    state.database_catalog_loading = false;
    state.database_catalog_error = None;
    state.databases = (1..=12).map(|i| format!("tenant_{i:02}")).collect();
    state.database = Some("tenant_01".into());
    state.database_chooser_highlight = Some("tenant_03".into());
    state
}

fn state_database_chooser_search_results() -> State {
    let mut state = state_database_chooser_ready();
    state.database_search = TextEdit::new("tenant_0");
    state.database_chooser_highlight = Some("tenant_03".into());
    state
}

fn state_database_chooser_recent() -> State {
    let mut state = state_database_chooser_ready();
    state.recent_databases = vec!["tenant_07".into(), "tenant_03".into()];
    state.database_chooser_highlight = Some("tenant_07".into());
    state
}

#[test]
fn visual_qa_snapshot_query_idle() {
    assert_element_tree_snapshot(
        "query-idle-snapshot",
        &mount_snapshot_runtime(state_query_idle()),
    );
}

#[test]
fn visual_qa_snapshot_query_results() {
    assert_element_tree_snapshot(
        "query-results-snapshot",
        &mount_snapshot_runtime(state_query_results()),
    );
}

#[test]
fn visual_qa_snapshot_command_palette() {
    assert_element_tree_snapshot(
        "command-palette-snapshot",
        &mount_snapshot_runtime(state_command_palette()),
    );
}

#[test]
fn visual_qa_tree_query_toolbar_has_exactly_its_keyed_controls() {
    let runtime = mount_snapshot_runtime(state_query_idle());
    let elements = runtime.elements();
    let toolbar_path = elements
        .iter()
        .find(|element| element.key.as_deref() == Some("query-toolbar"))
        .expect("query toolbar")
        .path
        .clone();
    let prefix = format!("{toolbar_path}/");
    let mut controls = elements
        .iter()
        .filter(|element| {
            let Some(key) = element.key.as_deref() else {
                return false;
            };
            key != "query-toolbar"
                && element.path.starts_with(&prefix)
                // Unkeyed flex rows sit between the toolbar and its controls;
                // any keyed element in between would make this a nested control.
                && !elements.iter().any(|other| {
                    other.key.is_some()
                        && other.path.starts_with(&prefix)
                        && element.path.starts_with(&format!("{}/", other.path))
                })
        })
        .map(|element| element.key.as_deref().unwrap().to_owned())
        .collect::<Vec<_>>();
    controls.sort();
    assert_eq!(
        controls,
        vec![
            "query-editor-tools-trigger",
            "query-explain",
            "query-explain-menu-trigger",
            "query-export",
            "query-export-menu-trigger",
            "query-format",
            "query-goto-line",
            "query-run-current",
            "query-run-menu-trigger",
        ]
    );
}

#[test]
fn visual_qa_tree_query_toolbar_shows_cancel_only_while_running() {
    let keys = |state: State| {
        let runtime = mount_snapshot_runtime(state);
        let mut keys = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect::<Vec<_>>();
        keys.sort();
        keys
    };
    assert!(!keys(state_query_idle())
        .iter()
        .any(|key| key == "query-stop"));
    assert!(keys(state_query_running())
        .iter()
        .any(|key| key == "query-stop"));
}

#[test]
fn visual_qa_tree_command_palette_result_keys_are_unique() {
    let runtime = mount_snapshot_runtime(state_command_palette());
    let mut keys = runtime
        .elements()
        .iter()
        .filter_map(|element| {
            element
                .key
                .as_deref()
                .filter(|key| key.starts_with("command-palette-result:"))
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(!keys.is_empty(), "command palette must mount result rows");
    let count = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), count, "duplicate command palette result key");
}

#[test]
fn palette_last_result_is_reachable_by_wheel_in_full_window() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut rt = rune::Runtime::new(
            state_command_palette(),
            crate::view,
            size,
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let viewport = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("command-palette-results"))
            .unwrap()
            .rect;
        let key = elements
            .iter()
            .filter_map(|e| e.key.as_deref())
            .filter(|k| k.starts_with("command-palette-result:"))
            .last()
            .unwrap()
            .to_owned();
        let before = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&key))
            .unwrap()
            .rect;
        rt.wheel(viewport[0] + 20.0, viewport[1] + 20.0, -100000.0);
        for n in 1..12 {
            rt.frame(n as f64 / 60.0);
        }
        let elements = rt.elements();
        let last = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&key))
            .unwrap();
        assert!(
            last.rect[1] < before[1],
            "last result did not scroll at {size:?}"
        );
        assert!(
            last.visible[2] + 1.0 >= last.rect[2] && last.visible[3] + 1.0 >= last.rect[3],
            "last result is clipped at {size:?}: {last:?}"
        );
        assert!(
            last.rect[1] >= viewport[1] - 1.0
                && last.rect[1] + last.rect[3] <= viewport[1] + viewport[3] + 1.0
        );
    }
}

// The initial unfocused completion popup overlays the editor's left edge. Use
// its measured right edge so the click reaches the actual Rune text input.
fn completion_focus_point(runtime: &rune::Runtime<State>) -> (f32, f32) {
    let editor = runtime
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sql-editor"))
        .expect("query editor")
        .rect;
    (editor[0] + editor[2] - 4.0, editor[1] + editor[3] / 2.0)
}

#[test]
fn query_fixtures_are_consistent_and_completion_focus_uses_real_caret() {
    let error = state_query_error();
    assert_eq!(error.query_model.editor.text, "SELEC id FROM customers;");
    assert!(error.query_model.error.is_some());
    let running = state_query_running();
    assert!(!running.query_model.editor.text.trim().is_empty());
    assert!(running.query_model.active_token.is_some());
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut runtime = rune::Runtime::new(
            state_query_completion(),
            crate::view,
            size,
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let (x, y) = completion_focus_point(&runtime);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        runtime.frame(1.0 / 60.0);
        let elements = runtime.elements();
        let editor = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("sql-editor"))
            .unwrap();
        let caret = editor.caret.expect("focused editor has a shaped caret");
        let popup = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-completion-popup"))
            .expect("completion popup");
        assert!(editor.focused, "editor focused at {size:?}");
        assert!(
            popup.rect[1] >= caret[1] + caret[3] - 1.0,
            "popup {:?} must follow caret {caret:?}",
            popup.rect
        );
        let completion_rows: Vec<_> = elements
            .iter()
            .filter(|element| {
                element.key.as_deref().is_some_and(|key| {
                    key.strip_prefix("query-completion-").is_some_and(|index| {
                        !index.is_empty() && index.chars().all(|ch| ch.is_ascii_digit())
                    })
                })
            })
            .collect();
        assert_eq!(
            completion_rows.len(),
            3,
            "every suggestion mounts a row at {size:?}"
        );
        for row in completion_rows {
            assert!(
                row.rect[0] >= popup.rect[0] - 0.5
                    && row.rect[0] + row.rect[2] <= popup.rect[0] + popup.rect[2] + 0.5
                    && row.rect[1] >= popup.rect[1] - 0.5
                    && row.rect[1] + row.rect[3] <= popup.rect[1] + popup.rect[3] + 0.5,
                "completion row {:?} is clipped by popup {:?} at {size:?}",
                row.rect,
                popup.rect
            );
        }
    }
}

#[test]
fn query_completion_headless_capture_focuses_the_editor() {
    use rune::tooling::{headless, Args};
    let dir = std::env::temp_dir().join(format!("mydbms-query-completion-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (width, height) in [(900u32, 620u32), (1280, 800)] {
        let mut runtime = rune::Runtime::new(
            state_query_completion(),
            crate::view,
            (width as f32, height as f32),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let (x, y) = completion_focus_point(&runtime);
        let script = dir.join(format!("{width}.json"));
        let tree = dir.join(format!("{width}-tree.json"));
        std::fs::write(
            &script,
            serde_json::json!([{"t":0.15,"type":"click","x":x,"y":y}]).to_string(),
        )
        .unwrap();
        let spec = rune::AppSpec::new(
            "Query completion",
            (width as f32, height as f32),
            state_query_completion,
            crate::view,
        );
        headless(
            rune::App::new(spec).windowless(),
            Args::parse_from(vec![
                "rune".into(),
                "--script".into(),
                script.to_string_lossy().into_owned(),
                "--tree".into(),
                tree.to_string_lossy().into_owned(),
                "--at".into(),
                "0.5".into(),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
            ]),
        );
        let snapshot: serde_json::Value =
            serde_json::from_slice(&std::fs::read(tree).unwrap()).unwrap();
        let elements = snapshot["elements"].as_array().unwrap();
        let editor = elements.iter().find(|e| e["key"] == "sql-editor").unwrap();
        assert_eq!(editor["focused"], true);
        assert!(elements
            .iter()
            .any(|e| e["key"] == "query-completion-popup"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explain_plan_is_a_bounded_sibling_that_never_overlaps_the_grid() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut runtime = rune::Runtime::new(
            state_query_explain(),
            crate::view,
            size,
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let find = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key} at {size:?}"))
                .rect
        };
        let grid = find("query-grid");
        let pane = find("query-plan-pane");
        let plan = find("explain-plan");
        assert!(
            grid[3] <= 1.0 || plan[1] >= grid[1] + grid[3] - 1.0,
            "the plan must sit below the grid, not over it: grid {grid:?}, plan {plan:?}"
        );
        assert!(
            plan[1] + plan[3] <= pane[1] + pane[3] + 1.0,
            "the plan must stay inside its bounded pane: {plan:?} vs {pane:?}"
        );
        assert!(
            plan[1] + plan[3] <= size.1 + 1.0,
            "the plan must stay inside the window: {plan:?}"
        );
    }
}

#[test]
fn visual_qa_tree_query_results_get_half_height_at_900() {
    for (label, state) in [
        ("remembered height", state_query_results()),
        ("dragged to minimum", state_query_editor_min()),
    ] {
        let mut runtime = rune::Runtime::new(
            state,
            crate::view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let find = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key} ({label})"))
                .rect
        };
        let workspace = find("sql-workspace");
        let editor = find("query-console");
        let splitter = find("sql-results-splitter");
        let results = find("sql-results");
        let toolbar = find("query-toolbar");
        assert!(
            editor[3] >= theme::size::query_editor_min - 1.0,
            "the editor keeps its minimum height ({label}): {editor:?}"
        );
        assert!(
            toolbar[1] + toolbar[3] <= editor[1] + editor[3] + 1.0,
            "the toolbar stays inside the editor pane ({label}): toolbar {toolbar:?}, editor {editor:?}"
        );
        assert!(
            editor[1] + editor[3] <= splitter[1] + 1.0,
            "the splitter follows the editor ({label}): editor {editor:?}, splitter {splitter:?}"
        );
        assert!(
            splitter[1] + splitter[3] <= results[1] + 1.0,
            "the results start below the splitter ({label}): splitter {splitter:?}, results {results:?}"
        );
        assert!(
            results[3] >= workspace[3] * 0.5 - 1.0,
            "the results keep at least half the workspace height ({label}): results {results:?}, workspace {workspace:?}"
        );
        assert!(
            results[1] + results[3] <= workspace[1] + workspace[3] + 1.0,
            "the results stay inside the workspace ({label}): results {results:?}, workspace {workspace:?}"
        );
    }
}

#[test]
fn query_toolbar_menus_open_above_the_results_splitter() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        for (slug, open) in [
            (
                "query-run-menu",
                (|state: &mut State| state.query_model.run_menu_open = true) as fn(&mut State),
            ),
            (
                "query-explain-menu",
                (|state: &mut State| state.query_model.explain_menu_open = true) as fn(&mut State),
            ),
            (
                "query-export-menu",
                (|state: &mut State| state.query_model.export_menu_open = true) as fn(&mut State),
            ),
        ] {
            let mut state = state_query_results();
            open(&mut state);
            let mut runtime =
                rune::Runtime::new(state, crate::view, size, rune::Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let find = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} for {slug} at {size:?}"))
                    .rect
            };
            let splitter = find("sql-results-splitter");
            let menu = find(&format!("{slug}-menu"));
            assert!(
                menu[1] + menu[3] <= splitter[1] + 1.0,
                "{slug} crosses the results splitter at {size:?}: menu {menu:?}, splitter {splitter:?}"
            );
            let item = find(&format!("{slug}-item0"));
            assert!(
                item[1] >= menu[1] - 1.0 && item[1] + item[3] <= menu[1] + menu[3] + 1.0,
                "{slug} item 0 is clipped by its menu at {size:?}: item {item:?}, menu {menu:?}"
            );
        }
    }
}

#[test]
fn visual_qa_workspace_capture() {
    use rune::tooling::{headless, Args};

    let artifact_dir = capture_dir().join("flow-review");
    std::fs::create_dir_all(&artifact_dir).unwrap();

    let scenarios: &[(&str, fn() -> State)] = &[
        ("query-idle", state_query_idle),
        ("query-multi-statement", state_query_multi_statement),
        ("query-results", state_query_results),
        ("query-run-menu", state_query_run_menu),
        ("query-large-find", state_query_large_find),
        ("query-completion", state_query_completion),
        ("query-error", state_query_error),
        ("query-running", state_query_running),
        ("query-explain", state_query_explain),
        ("query-inspector", state_query_inspector),
        ("query-scratchpad", state_query_scratchpad),
        ("settings-populated", state_settings_populated),
        ("settings-loading", state_settings_loading),
        ("settings-save-failure", state_settings_save_failure),
        ("overview", state_overview),
        ("tabs-name-clash", state_tabs_name_clash),
        ("scratchpad", state_scratchpad),
        ("command-palette", state_command_palette),
        ("command-palette-actions", state_command_palette_actions),
        ("database-chooser-loading", state_database_chooser_loading),
        ("database-chooser-error", state_database_chooser_error),
        ("database-chooser-ready", state_database_chooser_ready),
        (
            "database-chooser-search-results",
            state_database_chooser_search_results,
        ),
        ("database-chooser-recent", state_database_chooser_recent),
    ];

    for (width, height) in [(900u32, 620u32), (1280u32, 800u32)] {
        for (slug, factory) in scenarios {
            let state = factory();
            let mut runtime = rune::Runtime::new(
                state,
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();

            match *slug {
                "query-idle"
                | "query-multi-statement"
                | "query-results"
                | "query-run-menu"
                | "query-large-find"
                | "query-completion"
                | "query-error"
                | "query-running"
                | "query-explain"
                | "query-inspector"
                | "query-scratchpad" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("query-console"))
                        .expect("query console");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    assert!(node.rect[0] + node.rect[2] <= width as f32 + 1.0);
                    assert!(node.rect[1] + node.rect[3] <= height as f32 + 1.0);
                    let key = match *slug {
                        "query-large-find" => Some("query-grid-find"),
                        "query-explain" => Some("explain-plan"),
                        "query-inspector" => Some("query-inspector"),
                        "query-scratchpad" => Some("scratchpad-panel"),
                        _ => None,
                    };
                    if let Some(key) = key {
                        assert!(
                            elements.iter().any(|e| e.key.as_deref() == Some(key)),
                            "{key} must be mounted for {slug} at {width}x{height}"
                        );
                    }
                }
                "settings-populated" | "settings-loading" | "settings-save-failure" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("settings-panel"))
                        .expect("settings panel");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                }
                "overview" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("refresh-table-overview"))
                        .expect("overview refresh control");
                    assert!(node.rect[2] > 0.0);
                }
                "tabs-name-clash" => {
                    let labels: Vec<&str> =
                        elements.iter().filter_map(|e| e.label.as_deref()).collect();
                    for suffix in [
                        "fixture_events · fixture_database",
                        "fixture_events · second_database",
                    ] {
                        assert!(
                            labels.iter().any(|label| label.contains(suffix)),
                            "the clashing tab labels carry their database ({suffix}): {labels:?}"
                        );
                    }
                    for id in ["rune-tab-1", "rune-tab-clash"] {
                        let cap = format!("context-tab-color-cap-{id}");
                        assert!(
                            elements
                                .iter()
                                .any(|e| e.key.as_deref() == Some(cap.as_str())),
                            "the profile colour cap is mounted for {id}"
                        );
                    }
                    let active_close = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("context-tab-close-rune-tab-1"))
                        .expect("active tab close button");
                    assert!(active_close.focusable);
                }
                "scratchpad" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("scratchpad-panel"))
                        .expect("scratchpad panel");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                }
                "command-palette" | "command-palette-actions" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("command-palette-card"))
                        .expect("command palette card");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    if *slug == "command-palette-actions" {
                        for group in [
                            "navigate",
                            "table",
                            "query",
                            "connection",
                            "diagnostics",
                            "app",
                        ] {
                            let prefix = format!("command-palette-group-{group}-");
                            assert!(
                                elements.iter().any(|e| e
                                    .key
                                    .as_deref()
                                    .is_some_and(|key| key.starts_with(&prefix))),
                                "missing group header {group}"
                            );
                        }
                    }
                    if *slug == "command-palette" && width == 1280 {
                        let viewport = elements
                            .iter()
                            .find(|e| e.key.as_deref() == Some("command-palette-results"))
                            .expect("command palette results viewport")
                            .rect;
                        let visible = elements
                            .iter()
                            .filter(|e| {
                                e.key
                                    .as_deref()
                                    .is_some_and(|key| key.starts_with("command-palette-result:"))
                                    && e.rect[1] >= viewport[1] - 1.0
                                    && e.rect[1] + e.rect[3] <= viewport[1] + viewport[3] + 1.0
                            })
                            .count();
                        assert!(
                            visible >= 12,
                            "only {visible} palette rows fit at {width}x{height}"
                        );
                    }
                }
                "database-chooser-loading" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("database-chooser-list"))
                        .expect("database chooser list");
                    assert!(node.rect[2] > 0.0);
                }
                "database-chooser-error" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("database-chooser-reload"))
                        .expect("single database chooser reload action");
                    assert!(node.rect[2] > 0.0);
                    assert!(!elements
                        .iter()
                        .any(|e| e.key.as_deref() == Some("database-chooser-retry")));
                }
                "database-chooser-ready"
                | "database-chooser-search-results"
                | "database-chooser-recent" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("database-chooser-list"))
                        .expect("database chooser list");
                    assert!(node.rect[2] > 0.0);
                    let rows = elements
                        .iter()
                        .filter(|e| {
                            e.key
                                .as_deref()
                                .is_some_and(|key| key.starts_with("database-row-"))
                        })
                        .count();
                    assert!(rows > 0, "database chooser should show synthetic results");
                    if *slug == "database-chooser-recent" {
                        assert!(elements
                            .iter()
                            .any(|e| e.text.as_deref() == Some("Recently used")));
                    }
                }
                _ => {}
            }

            let tree = elements
                .iter()
                .map(|element| format!("{:?} {:?} {:?}", element.key, element.text, element.rect))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(
                artifact_dir.join(format!("{slug}-{width}x{height}.tree.txt")),
                &tree,
            )
            .unwrap();

            let png_path = artifact_dir.join(format!("{slug}-{width}x{height}.png"));
            let spec = rune::AppSpec::new(
                "MyDBMS Rune visual QA",
                (width as f32, height as f32),
                *factory,
                crate::view,
            );
            let mut argv = vec![
                "rune".into(),
                "--snap".into(),
                png_path.to_string_lossy().into_owned(),
                "--tree".into(),
                artifact_dir
                    .join(format!("{slug}-{width}x{height}.tree.txt"))
                    .to_string_lossy()
                    .into_owned(),
                "--size".into(),
                format!("{width}x{height}"),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
            ];
            let script = if *slug == "query-completion" {
                let (x, y) = completion_focus_point(&runtime);
                let path = artifact_dir.join(format!(".query-completion-{width}x{height}.json"));
                std::fs::write(
                    &path,
                    serde_json::json!([{"t":0.15,"type":"click","x":x,"y":y}]).to_string(),
                )
                .unwrap();
                argv.extend([
                    "--script".into(),
                    path.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0.5".into(),
                ]);
                Some(path)
            } else {
                None
            };
            headless(rune::App::new(spec).windowless(), Args::parse_from(argv));
            if let Some(path) = script {
                std::fs::remove_file(path).unwrap();
            }
            let png = std::fs::read(&png_path).expect("visual qa PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }
}
