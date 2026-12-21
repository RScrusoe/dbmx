//! Chained UI-click flows for the cell-menu → filter-editor, scratchpad return,
//! selected JSON export, diagnostics SQL copy, and SQL console run/inspector
//! paths. Every step drives the mounted Rune tree with Runtime pointer/key
//! events and checks both `State` invariants and the mounted element tree.

use super::e2e_harness::{page, Harness};
use super::*;
use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
use rune::{Env, Key, KeyEvent, Runtime};

type Rt = Runtime<State>;

fn synthetic_engine(label: &str) -> Arc<ExplorerEngine> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "mydbms-e2e-b-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("isolated engine directory");
    ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
        .expect("synthetic test engine opens")
}

fn active_key(rt: &Rt, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| element.key.as_deref() == Some(key) && !element.exiting)
}

fn has_role(rt: &Rt, role: &str) -> bool {
    rt.elements().iter().any(|element| element.role == role)
}

fn mounted_text_contains(rt: &Rt, fragment: &str) -> bool {
    rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains(fragment))
    })
}

fn center(rect: [f32; 4]) -> (f32, f32) {
    (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0)
}

fn press_at(rt: &mut Rt, point: (f32, f32)) {
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn click_key(rt: &mut Rt, key: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected mounted control {key}"))
        .rect;
    press_at(rt, center(rect));
}

fn click_role_label(rt: &mut Rt, role: &str, label: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| {
            element.role == role
                && (element.label.as_deref() == Some(label)
                    || element.text.as_deref() == Some(label))
        })
        .unwrap_or_else(|| panic!("expected mounted {role} {label}"))
        .rect;
    press_at(rt, center(rect));
}

fn click_labeled_in(rt: &mut Rt, label: &str, path_fragment: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| {
            element.role == "button"
                && (element.label.as_deref() == Some(label)
                    || element.text.as_deref() == Some(label))
                && element.path.contains(path_fragment)
        })
        .unwrap_or_else(|| panic!("expected {label} button in {path_fragment}"))
        .rect;
    press_at(rt, center(rect));
}

fn cell_rect(rt: &mut Rt, column_identity: &str, last_row: bool) -> [f32; 4] {
    rt.frame(0.0);
    let cells = rt
        .elements()
        .into_iter()
        .filter(|element| element.role == "gridcell" && element.path.contains(column_identity));
    if last_row {
        cells
            .max_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("grid cell is mounted")
            .rect
    } else {
        cells
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("grid cell is mounted")
            .rect
    }
}

fn click_cell(rt: &mut Rt, column_identity: &str, last_row: bool) {
    let point = center(cell_rect(rt, column_identity, last_row));
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    press_at(rt, point);
}

fn right_click_cell(rt: &mut Rt, column_identity: &str, last_row: bool) {
    let point = center(cell_rect(rt, column_identity, last_row));
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.secondary_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Rt, text: &str) {
    for (index, ch) in text.chars().enumerate() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Default::default(),
        });
        rt.frame((index + 1) as f64 / 60.0);
    }
}

fn cmd_enter(rt: &mut Rt) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn press_escape(rt: &mut Rt) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(1.0 / 60.0);
}

/// Hover-revealed actions are invisible at rest, so reveal them on a frame
/// before pressing exactly as a person would.
fn hover_click_key(rt: &mut Rt, key: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected mounted control {key}"))
        .rect;
    let point = center(rect);
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    click_key(rt, key);
}

fn settle_until(rt: &mut Rt, what: &str, predicate: impl Fn(&Rt) -> bool) {
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
        if predicate(rt) {
            return;
        }
    }
    panic!("timed out waiting for {what}");
}

fn scratchpad_count(rt: &Rt) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("scratchpad-count"))
        .and_then(|element| element.text)
}

/// Press Explain through the real dispatch path. The harness sink owns the
/// queued worker completion, then the handle is restored so the synchronous
/// copy-prompt path is not queued into the same undrained sink.
fn dispatch_explain(h: &mut Harness) {
    let previous = h.activate_handle();
    h.click_key("query-explain");
    h.restore_handle(previous);
}

/// Deliver a synthetic plan for the Explain request the click prepared.
fn complete_explain(h: &mut Harness, plan: ExplainPlan) {
    let generation = h.rt.state.query_model.controller.generation();
    query::query_view::explain_completed(&mut h.rt.state, generation, Ok(plan));
    h.invalidate();
    h.settle(4);
}

fn one_row_page(
    _key: String,
    columns: Vec<TableColumnRecord>,
    values: Vec<String>,
) -> TablePageRecord {
    let chunks = columns
        .iter()
        .zip(values)
        .map(|(column, value)| ColumnChunk {
            kind: if column.data_type.starts_with("BIGINT") {
                ColumnKind::SignedInteger
            } else if column.data_type.eq_ignore_ascii_case("JSON") {
                ColumnKind::Json
            } else if column.data_type.starts_with("DATETIME") {
                ColumnKind::DateTime
            } else {
                ColumnKind::Text
            },
            null_bitmap: Vec::new(),
            int64_values: if column.data_type.starts_with("BIGINT") {
                vec![value.parse::<i64>().expect("numeric fixture value")]
            } else {
                Vec::new()
            },
            float64_values: Vec::new(),
            string_values: if column.data_type.starts_with("BIGINT") {
                Vec::new()
            } else {
                vec![value]
            },
            binary_values: Vec::new(),
            truncated_bitmap: Vec::new(),
        })
        .collect();
    let column_count = columns.len() as u32;
    TablePageRecord {
        columns: Some(columns),
        column_chunks: chunks,
        offset: 0,
        page_size: 25,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 1,
        column_count,
        schema_generation: 1,
        effective_sort: None,
    }
}

#[test]
fn e2e_filter_clause_to_filter_editor_and_apply() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.engine = Some(synthetic_engine("filter-clause"));
    let clipboard = rune::clipboard::memory();
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.use_clipboard(&clipboard);
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    assert!(active_key(&rt, "browse-grid"));
    assert!(has_role(&rt, "gridcell"));

    let column = rt
        .state
        .grid
        .column_identity_at(1)
        .expect("event column identity")
        .to_owned();
    right_click_cell(&mut rt, &column, false);
    assert!(has_role(&rt, "menuitem"), "cell menu is mounted");
    click_role_label(&mut rt, "menuitem", "Copy as filter clause");
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("`event` = 'invoice.created'")
    );
    assert_eq!(rt.state.status, "Filter clause copied");

    right_click_cell(&mut rt, &column, false);
    click_role_label(&mut rt, "menuitem", "Filter = value");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.browse.filters.len(), 1);
    assert_eq!(rt.state.browse.filters[0].column, "event");
    assert_eq!(
        rt.state.browse.filters[0].value.as_deref(),
        Some("invoice.created")
    );
    let drafts = rt.state.filter_editor.draft_rows();
    assert!(drafts
        .iter()
        .any(|draft| draft.column == "event" && draft.value == "invoice.created"));
    assert!(active_key(&rt, "filter-editor-apply"));
    assert!(active_key(&rt, "filter-value"));
    assert!(active_key(&rt, "browse-grid"));

    click_key(&mut rt, "filter-editor-apply");
    assert_eq!(rt.state.status, filter_host::FILTER_APPLIED_STATUS);
    assert_eq!(rt.state.filter_editor.applied, rt.state.browse.filters);
    assert_eq!(rt.state.browse.offset, 0);

    let generation = rt.state.page_generation;
    let tab_id = tabs_host::active_tab_id(&rt.state);
    let session_id = tabs_host::active_session_id(&rt.state);
    let key = rt.state.grid_key.clone().expect("browse key");
    let profile = rt.state.profile.clone().expect("profile");
    let database = rt.state.database.clone().expect("database");
    let table = rt.state.table.clone().expect("table");
    let presentation_key = tabs_host::contextual_ui_key(&rt.state, &profile, &database, &table);
    let applied_filters = rt.state.browse.filters.clone();
    let app = App::new(AppSpec::new(
        "filter e2e sink",
        (100.0, 100.0),
        State::default,
        view,
    ));
    let handle = app.handle();
    let page = one_row_page(
        key.clone(),
        rt.state.grid.column_metadata(),
        vec![
            "1001".into(),
            "invoice.created".into(),
            "queued".into(),
            "2026-01-18 09:00:00".into(),
            "{\"source\":\"fixture\"}".into(),
        ],
    );
    let prepared = grid::prepare_page(key.clone(), &page, None).expect("filtered page");
    complete_table_page(
        &mut rt.state,
        PageCompletion {
            profile,
            database,
            table,
            tab_id,
            session_id,
            generation,
            key,
            presentation_key,
            displayed_request: TableBrowseInput {
                offset: 0,
                page_size: BrowsePageSize::TwentyFive,
                filters: applied_filters,
                sort: None,
                default_sort: None,
            },
            result: Ok((prepared, false, false, 1, 0, None, None)),
            timestamp_handle: handle,
            refresh_status: None,
        },
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.grid.row_count(),
        1,
        "only the matching row is shown"
    );
    assert_eq!(rt.state.grid.raw_cell_value(0, 1), Some("invoice.created"));
    assert!(active_key(&rt, "browse-grid"));
    assert!(has_role(&rt, "gridcell"));
    assert!(active_key(&rt, "filter-editor-apply"));
    drop(app);
}

#[test]
fn e2e_copy_cell_to_scratchpad_and_return() {
    let mut state = State::default();
    fixture_null_scratchpad_scene(&mut state);
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    assert!(active_key(&rt, "browse-grid"));
    assert!(active_key(&rt, "toggle-scratchpad"));
    assert!(!rt.state.scratchpad_open);

    let column = rt
        .state
        .grid
        .column_identity_at(2)
        .expect("note column identity")
        .to_owned();
    right_click_cell(&mut rt, &column, true);
    click_role_label(&mut rt, "menuitem", "Add to scratchpad");
    assert_eq!(rt.state.scratchpad.len(), 1);
    let entry = rt.state.scratchpad.entries()[0].clone();
    assert_eq!(entry.column_name, "note");
    assert!(entry.is_null_value);
    assert_eq!(
        entry
            .provenance
            .primary_key_values
            .iter()
            .map(|key| (key.column.as_str(), key.value.as_str()))
            .collect::<Vec<_>>(),
        [("id", "3"), ("event", "invoice.created")]
    );

    let expected_identity = rt
        .state
        .grid
        .row_identity_at(2)
        .expect("row identity")
        .to_owned();
    rt.update(|state, _| state.inspector = None);
    click_key(&mut rt, "toggle-scratchpad");
    assert!(rt.state.scratchpad_open);
    let entry_key = format!("scratchpad-entry-{:?}", entry.id);
    assert!(active_key(&rt, "scratchpad-panel"));
    assert!(active_key(&rt, &entry_key));
    assert!(has_role(&rt, "button"));
    settle_until(&mut rt, "the scratchpad panel to finish appearing", |rt| {
        rt.elements()
            .iter()
            .find(|element| element.key.as_deref() == Some(&entry_key))
            .is_some_and(|element| element.opacity > 0.9)
    });

    click_key(&mut rt, &entry_key);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![2]);
    assert_eq!(rt.state.status, "Returned to captured row in retained page");
    let inspector = rt.state.inspector.as_ref().expect("row reopened");
    assert_eq!(inspector.row_index, 2);
    assert_eq!(inspector.row_identity, expected_identity);
    assert!(active_key(&rt, "browse-grid-inspector"));
    assert!(active_key(&rt, "row-inspector-header"));
    assert!(active_key(&rt, "browse-grid"));
}

#[test]
fn e2e_selected_export_json_with_save_dialog() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "mydbms-e2e-b-export-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("export directory");
    let path = dir.join("rows.json");

    let mut state = State::default();
    fixture_grid_scene(&mut state);
    let generation = state.page_generation;
    let offset = state.browse.offset;
    let filters = state.browse.filters.clone();
    let route = state.route;
    let key = state.grid_key.clone();
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);

    let column = rt
        .state
        .grid
        .column_identity_at(1)
        .expect("event column identity")
        .to_owned();
    click_cell(&mut rt, &column, false);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![0]);
    assert!(active_key(&rt, "browse-grid"));
    assert!(active_key(&rt, "browse-actions-trigger"));

    click_key(&mut rt, "browse-actions-trigger");
    click_role_label(&mut rt, "menuitem", "Export selected…");
    assert!(rt.state.export_open);
    assert!(active_key(&rt, "export-title"));
    assert!(active_key(&rt, "export-save-json"));
    assert!(mounted_text_contains(&rt, "Export 1 selected row"));
    assert!(has_role(&rt, "button"));

    click_key(&mut rt, "export-save-json");
    assert!(
        rt.file_dialog().is_some(),
        "JSON format opens the native save dialog"
    );
    rt.resolve_file_dialog(Some(path.clone()))
        .expect("save dialog resolves");
    rt.frame(1.0 / 60.0);

    let content = std::fs::read_to_string(&path).expect("selected JSON file written");
    assert!(content.contains("invoice.created"));
    assert!(!content.contains("payment.authorized"));
    assert_eq!(rt.state.status, "Selected rows exported");
    assert!(rt.state.error.is_none());
    assert!(rt.file_dialog().is_none());

    assert_eq!(rt.state.page_generation, generation);
    assert_eq!(rt.state.browse.offset, offset);
    assert_eq!(rt.state.browse.filters, filters);
    assert_eq!(rt.state.route, route);
    assert_eq!(rt.state.grid_key, key);
    assert_eq!(rt.state.grid.row_count(), 12);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![0]);
    assert!(!rt.state.export_open);
    assert!(active_key(&rt, "browse-grid"));

    std::fs::remove_dir_all(&dir).expect("remove export fixture");
}

#[test]
fn e2e_diagnostics_open_filter_copy_close() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(copy_shortcut);
    rt.poll = Some(diagnostics_dispatch::poll);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);
    click_role_label(&mut rt, "button", "Diagnostics");
    assert_eq!(rt.state.route, Route::Diagnostics);
    assert!(rt.state.diagnostics.visible);
    assert!(active_key(&rt, "diagnostics-workspace"));

    const FAILED_SQL: &str = "SELECT id FROM orders WHERE customer_id = 1842";
    rt.update(|state, _| {
        state.diagnostics.model.state = diagnostics::CaptureState::Paused;
        state.diagnostics.model.events = vec![
            diagnostics::Event {
                id: 1,
                timestamp_ms: 1_794_147_600_000,
                operation: "execute_query".into(),
                database: Some("fixture_tenant".into()),
                table: Some("orders".into()),
                sql: "SELECT id FROM orders WHERE id = 1".into(),
                parameters: Vec::new(),
                outcome: "Success".into(),
                duration_us: 18_400,
                rows: Some(1),
                columns: Some(2),
                bytes: Some(64),
                error: None,
                cache: None,
                explorer_reused: None,
            },
            diagnostics::Event {
                id: 2,
                timestamp_ms: 1_794_147_600_100,
                operation: "execute_query".into(),
                database: Some("fixture_tenant".into()),
                table: Some("orders".into()),
                sql: FAILED_SQL.into(),
                parameters: vec!["customer-1842".into()],
                outcome: "Failure".into(),
                duration_us: 22_000,
                rows: None,
                columns: None,
                bytes: None,
                error: Some("Timeout".into()),
                cache: None,
                explorer_reused: None,
            },
        ];
        state.diagnostics.model.select(None);
    });
    rt.frame(1.0 / 60.0);
    assert!(active_key(&rt, "diagnostics-search"));

    click_role_label(&mut rt, "button", "Failures");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.diagnostics.model.filter.failures_only);
    assert!(active_key(&rt, "diagnostics-filter-summary"));
    assert!(mounted_text_contains(&rt, "showing 1 of 2"));
    assert!(active_key(&rt, "diag-event-2"));
    assert!(rt
        .elements()
        .iter()
        .any(|element| element.key.as_deref() == Some("diag-event-2") && element.role == "option"));

    click_labeled_in(&mut rt, "Select event", "diag-event-2");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diagnostics.model.selected, Some(2));
    assert!(active_key(&rt, "diagnostics-detail-header"));
    assert!(rt.elements().iter().any(|element| {
        element.role == "region"
            && element
                .label
                .as_deref()
                .is_some_and(|label| label.contains("event 2"))
    }));

    click_role_label(&mut rt, "button", "Copy Raw SQL…");
    assert!(active_key(&rt, "diagnostics-confirmation-dialog"));
    assert!(active_key(&rt, "diagnostics-confirm-approve"));
    click_key(&mut rt, "diagnostics-confirm-approve");
    settle_until(&mut rt, "confirmed SQL reaches the clipboard", |_rt| {
        clipboard.text().as_deref().map(String::as_str) == Some(FAILED_SQL)
    });
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some(FAILED_SQL)
    );
    assert!(rt.state.diagnostics.confirmation.is_none());

    click_role_label(&mut rt, "button", "Close Diagnostics");
    assert_eq!(rt.state.route, Route::Browse);
    assert!(!rt.state.diagnostics.visible);
    assert!(!active_key(&rt, "diagnostics-workspace"));
    assert!(active_key(&rt, "browse-grid"));
}

#[test]
fn e2e_query_type_cmd_enter_results_inspector() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.route = Route::Sql;
    state.query_model.editor = TextEdit::new("");
    state.engine = Some(synthetic_engine("query-cmd-enter"));
    let sink = App::new(AppSpec::new(
        "query e2e sink",
        (100.0, 100.0),
        State::default,
        view,
    ));
    let previous_handle = ACTIVE_HANDLE.with(|handle| handle.lock().unwrap().clone());
    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));

    let clipboard = rune::clipboard::memory();
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(copy_shortcut);
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);
    assert!(active_key(&rt, "sql-editor"));
    assert!(active_key(&rt, "query-console"));

    click_key(&mut rt, "sql-editor");
    type_text(&mut rt, "SELECT email FROM customers;");
    assert_eq!(
        rt.state.query_model.editor.text,
        "SELECT email FROM customers;"
    );
    cmd_enter(&mut rt);
    assert!(rt
        .state
        .query_model
        .last_run_sql
        .contains("SELECT email FROM customers"));
    assert!(matches!(
        rt.state.query_model.controller.state(),
        query::QueryConsoleState::Running { .. }
    ));

    let generation = rt.state.query_model.controller.generation();
    let page = one_row_page(
        "query:e2e-b:results".into(),
        vec![TableColumnRecord {
            name: "email".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }],
        vec!["synthetic@example.test".into()],
    );
    let prepared = grid::prepare_page("query:e2e-b:results".to_owned(), &page, None)
        .expect("synthetic query page");
    rt.state.query_prepared = Some(prepared);
    query_completed_guarded(
        &mut rt.state,
        generation,
        Ok(query::QueryRunResult {
            page,
            statements_completed: 1,
            continuation_guard: None,
            rerun_notice: None,
        }),
    );
    rt.invalidate();
    settle_until(&mut rt, "the installed query result", |rt| {
        active_key(rt, "query-grid") && rt.state.query_grid.row_count() == 1
    });
    assert!(matches!(
        rt.state.query_model.controller.state(),
        query::QueryConsoleState::Succeeded { .. }
    ));
    assert!(rt.state.query_model.error.is_none());
    assert_eq!(rt.state.query_model.result_rows, 1);
    assert!(active_key(&rt, "sql-editor"));

    let column = rt
        .state
        .query_grid
        .column_identity_at(0)
        .expect("email column identity")
        .to_owned();
    click_cell(&mut rt, &column, false);
    rt.pointer_move(1.0, 1.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Default::default(),
    });
    rt.frame(1.0 / 60.0);
    let inspector = rt
        .state
        .query_inspector
        .as_ref()
        .expect("row opened through the query grid");
    assert_eq!(inspector.row_index, 0);
    assert_eq!(inspector.fields[0].column_name, "email");
    assert_eq!(
        inspector.fields[0].value.as_deref(),
        Some("synthetic@example.test")
    );
    settle_until(&mut rt, "the query inspector to finish appearing", |rt| {
        active_key(rt, "query-inspector-field-0") && active_key(rt, "query-inspector-copy-0")
    });
    assert!(active_key(&rt, "query-inspector"));
    assert!(active_key(&rt, "query-inspector-field-0"));
    assert!(active_key(&rt, "query-inspector-copy-0"));
    assert!(has_role(&rt, "gridcell"));

    click_key(&mut rt, "query-inspector-copy-0");
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("synthetic@example.test")
    );
    assert!(active_key(&rt, "query-inspector"));

    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = previous_handle);
    drop(sink);
}

#[test]
fn e2e_inspector_walk_filter_copy_and_escape() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    let clipboard = rune::clipboard::memory();
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.use_clipboard(&clipboard);
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    assert!(active_key(&rt, "browse-grid"));

    let column = rt
        .state
        .grid
        .column_identity_at(1)
        .expect("event column identity")
        .to_owned();
    click_cell(&mut rt, &column, false);
    settle_until(&mut rt, "the row inspector to appear", |rt| {
        active_key(rt, "row-inspector") && active_key(rt, "row-inspector-footer-walk-next")
    });
    let inspector = rt
        .state
        .inspector
        .as_ref()
        .expect("a cell click inspects the row");
    assert_eq!(inspector.row_index, 0);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![0]);

    click_key(&mut rt, "row-inspector-footer-walk-next");
    assert_eq!(rt.state.inspector.as_ref().unwrap().row_index, 1);
    assert_eq!(
        rt.state.grid.selected_row_indices(),
        vec![1],
        "walking selects the inspected row in the grid"
    );
    click_key(&mut rt, "row-inspector-footer-walk-next");
    assert_eq!(rt.state.inspector.as_ref().unwrap().row_index, 2);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![2]);
    click_key(&mut rt, "row-inspector-footer-walk-previous");
    assert_eq!(rt.state.inspector.as_ref().unwrap().row_index, 1);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![1]);

    // The inspector reveals with a bottom-edge transition: its filter only
    // takes presses once the reveal has uncovered its full height.
    settle_until(
        &mut rt,
        "the inspector filter to be fully on screen",
        |rt| {
            rt.elements().iter().any(|element| {
                element.key.as_deref() == Some("row-inspector-filter")
                    && element.visible[3] >= element.rect[3] - 0.5
            })
        },
    );
    click_key(&mut rt, "row-inspector-filter");
    assert!(rt
        .elements()
        .iter()
        .any(|element| element.focused && element.role == "textbox"));
    type_text(&mut rt, "payload");
    assert_eq!(rt.state.inspector_filter.text, "payload");
    settle_until(&mut rt, "the filtered inspector fields", |rt| {
        active_key(rt, "row-inspector-field-4")
            && (0..4).all(|column| !active_key(rt, &format!("row-inspector-field-{column}")))
    });
    assert_eq!(rt.state.inspector.as_ref().unwrap().cells.len(), 5);

    hover_click_key(&mut rt, "row-inspector-copy-1-4");
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some(r#"{"source":"fixture","event":"payment.authorized","sequence":1002}"#),
        "the field copy is the compact JSON of the inspected row"
    );
    assert_eq!(rt.state.status, "Field copied");

    let last = rt.state.grid.row_count() - 1;
    while rt.state.inspector.as_ref().unwrap().row_index < last {
        click_key(&mut rt, "row-inspector-footer-walk-next");
    }
    assert_eq!(rt.state.inspector.as_ref().unwrap().row_index, last);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![last]);
    let next = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("row-inspector-footer-walk-next"))
        .expect("footer next is mounted");
    assert!(!next.focusable, "next is disabled on the last row");
    click_key(&mut rt, "row-inspector-footer-walk-next");
    assert_eq!(
        rt.state.inspector.as_ref().unwrap().row_index,
        last,
        "a disabled next cannot move past the last row"
    );

    // First Escape clears the column filter, the second closes the panel and
    // returns focus to the grid.
    click_key(&mut rt, "row-inspector-filter");
    press_escape(&mut rt);
    assert!(rt.state.inspector.is_some());
    assert!(rt.state.inspector_filter.text.is_empty());
    press_escape(&mut rt);
    assert!(rt.state.inspector.is_none());
    assert!(!active_key(&rt, "row-inspector"));
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.focused && element.key.as_deref() == Some("browse-grid")),
        "closing the inspector returns focus to the grid"
    );
}

#[test]
fn e2e_query_explain_plan_copy_prompt_hide_and_show() {
    let mut state = State::default();
    fixture_sql_scene(&mut state);
    let mut h = Harness::new(state);
    let clipboard = h.use_memory_clipboard();
    assert!(h.has("sql-editor"));

    dispatch_explain(&mut h);
    assert!(
        h.rt.state.query_model.controller.explain_running(),
        "clicking Explain starts the plan request"
    );
    assert_eq!(h.rt.state.query_model.message, "Building query plan…");

    complete_explain(
        &mut h,
        ExplainPlan {
            root: Some(ExplainPlanNode {
                id: 1,
                operation: "Index range scan".into(),
                detail: Some("customers · range · PRIMARY".into()),
                estimated_cost: Some(12.5),
                estimated_rows: Some(1.0),
                ..Default::default()
            }),
            node_count: 1,
            truncated: false,
            analyze: false,
        },
    );
    assert!(
        !h.rt.state.query_model.controller.explain_running(),
        "the plan completion settles the running state"
    );
    assert!(h.rt.state.query_model.controller.explain_plan().is_some());
    assert_eq!(h.rt.state.query_model.message, "Query plan ready.");
    h.assert_mounted("query-plan-pane", "group");
    assert!(h.has("explain-plan-tree"));
    assert!(h.has("explain-plan-evidence"));
    assert!(!h.has("explain-plan-error"));

    h.click_key("query-plan-copy-prompt");
    let prompt = clipboard
        .text()
        .expect("Copy prompt puts the composed prompt on the clipboard")
        .to_string();
    assert!(prompt.contains("customers"), "{prompt}");
    assert!(prompt.contains("plan evidence"), "{prompt}");
    assert!(prompt.contains("Index range scan"), "{prompt}");
    assert!(prompt.contains("optimizer estimates"), "{prompt}");
    assert_eq!(h.rt.state.status, "Query plan prompt copied");

    h.click_key("query-explain-menu-trigger");
    h.assert_mounted("query-explain-menu-menu", "menu");
    h.click_label("Hide plan", "menuitem");
    assert!(!h.rt.state.query_model.controller.explain_visible());
    assert!(!h.has("explain-plan-tree"));
    assert!(!h.has("query-plan-pane"));
    assert!(
        h.has("explain-plan-hidden"),
        "the hidden sentinel stays mounted in place of the tree"
    );

    h.click_key("query-explain-menu-trigger");
    h.click_label("Show plan", "menuitem");
    assert!(h.rt.state.query_model.controller.explain_visible());
    h.assert_mounted("query-plan-pane", "group");
    assert!(h.has("explain-plan-tree"));
}

#[test]
fn e2e_scratchpad_capture_select_copy_remove_clear_and_close() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    let clipboard = rune::clipboard::memory();
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.use_clipboard(&clipboard);
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    assert!(active_key(&rt, "browse-grid"));
    assert!(active_key(&rt, "toggle-scratchpad"));
    assert!(!rt.state.scratchpad_open);

    // Capture two cells from the same (last) row so the newest entry is first.
    let event_column = rt.state.grid.column_identity_at(1).unwrap().to_owned();
    let state_column = rt.state.grid.column_identity_at(2).unwrap().to_owned();
    right_click_cell(&mut rt, &event_column, true);
    click_role_label(&mut rt, "menuitem", "Add to scratchpad");
    right_click_cell(&mut rt, &state_column, true);
    click_role_label(&mut rt, "menuitem", "Add to scratchpad");
    assert_eq!(rt.state.scratchpad.len(), 2);
    let newest = rt.state.scratchpad.entries()[0].clone();
    let oldest = rt.state.scratchpad.entries()[1].clone();
    assert_eq!(
        (newest.column_name.as_str(), newest.value.as_str()),
        ("state", "complete")
    );
    assert_eq!(
        (oldest.column_name.as_str(), oldest.value.as_str()),
        ("event", "subscription.cancelled")
    );

    click_key(&mut rt, "toggle-scratchpad");
    assert!(rt.state.scratchpad_open);
    settle_until(&mut rt, "the scratchpad panel to appear", |rt| {
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("scratchpad-panel") && element.opacity > 0.9
        })
    });
    assert!(active_key(&rt, "scratchpad-panel"));
    assert_eq!(scratchpad_count(&rt).as_deref(), Some("2"));

    // Selecting the first entry restores the captured row and inspects it.
    let newest_key = format!("scratchpad-entry-{:?}", newest.id);
    click_key(&mut rt, &newest_key);
    assert_eq!(rt.state.scratchpad_ui.selected_entry_id, Some(newest.id));
    assert_eq!(rt.state.grid.selected_row_indices(), vec![11]);
    let inspector = rt.state.inspector.as_ref().expect("captured row inspected");
    assert_eq!(inspector.row_index, 11);
    let inspector_identity = inspector.row_identity.clone();

    click_key(&mut rt, &format!("scratchpad-copy-{:?}", newest.id));
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("complete"),
        "the entry copy is the exact captured value"
    );

    click_key(&mut rt, &format!("scratchpad-remove-{:?}", newest.id));
    assert_eq!(rt.state.scratchpad.len(), 1);
    assert!(
        rt.state.scratchpad_ui.selected_entry_id.is_none(),
        "removing the selected entry clears the selection"
    );
    assert!(!active_key(&rt, &newest_key));
    assert_eq!(scratchpad_count(&rt).as_deref(), Some("1"));

    // Clear is confirmed: the first press only asks, Cancel backs out, and a
    // second confirmed press empties the panel.
    click_key(&mut rt, "scratchpad-clear");
    assert!(rt.state.scratchpad_ui.clear_confirmation_open);
    assert_eq!(rt.state.scratchpad.len(), 1);
    assert!(active_key(&rt, "scratchpad-cancel-clear"));
    click_key(&mut rt, "scratchpad-cancel-clear");
    assert!(!rt.state.scratchpad_ui.clear_confirmation_open);
    assert_eq!(rt.state.scratchpad.len(), 1);
    click_key(&mut rt, "scratchpad-clear");
    assert!(rt.state.scratchpad_ui.clear_confirmation_open);
    click_key(&mut rt, "scratchpad-clear");
    assert!(rt.state.scratchpad.is_empty());
    assert!(!rt.state.scratchpad_ui.clear_confirmation_open);
    assert!(rt.state.scratchpad_ui.selected_entry_id.is_none());
    assert!(active_key(&rt, "scratchpad-empty"));
    assert_eq!(scratchpad_count(&rt).as_deref(), Some("0"));

    click_key(&mut rt, "scratchpad-close");
    assert!(!rt.state.scratchpad_open);
    settle_until(&mut rt, "the scratchpad panel to unmount", |rt| {
        !active_key(rt, "scratchpad-panel")
    });

    // None of the scratchpad housekeeping disturbed the grid or inspector.
    assert_eq!(rt.state.grid.row_count(), 12);
    assert_eq!(rt.state.grid.selected_row_indices(), vec![11]);
    assert!(active_key(&rt, "browse-grid"));
    let inspector = rt.state.inspector.as_ref().expect("inspector stays open");
    assert_eq!(inspector.row_index, 11);
    assert_eq!(inspector.row_identity, inspector_identity);
}

#[test]
fn e2e_grid_arrow_navigation_mounts_the_selected_row_past_the_window() {
    let mut h = Harness::fixture();
    h.rt.on_key = Some(copy_shortcut);
    let events: Vec<String> = (0..200).map(|i| format!("event.{i}")).collect();
    let refs: Vec<&str> = events.iter().map(String::as_str).collect();
    h.complete_page(page(&refs, 0, 200, false));
    h.click_key("browse-grid");
    h.settle(4);
    for _ in 0..60 {
        h.key(Key::Down);
    }
    h.settle(8);
    let selected = h.rt.state.grid.selected_row_indices();
    assert_eq!(selected.len(), 1);
    let id =
        h.rt.state
            .grid
            .visible_row_identity_at(selected[0])
            .map(str::to_owned)
            .expect("selected identity");
    let row = h
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(id.as_str()))
        .unwrap_or_else(|| panic!("selected row {id} is not mounted"));
    assert!(
        row.visible[3] > 0.0,
        "selected row must be visible: {row:?}"
    );
}

#[test]
fn e2e_full_table_export_preflight_progress_completion_and_cancel() {
    let mut h = Harness::fixture();
    h.rt.on_key = Some(copy_shortcut);
    h.frame(0.0);
    let previous_handle = h.activate_handle();

    let offset = h.rt.state.browse.offset;
    let filters = h.rt.state.browse.filters.clone();
    let selection = h.rt.state.grid.selected_row_indices();
    let grid_key = h.rt.state.grid_key.clone();
    let page_generation = h.rt.state.page_generation;

    fn open_full_table_export(h: &mut Harness) {
        click_key(&mut h.rt, "browse-actions-trigger");
        click_role_label(&mut h.rt, "menuitem", "Export full table…");
        h.rt.frame(1.0 / 60.0);
    }

    open_full_table_export(&mut h);
    assert!(h.rt.state.complete_table_export_ui.open);
    assert!(active_key(&h.rt, "complete-table-export-modal"));
    assert!(active_key(&h.rt, "complete-export-format-csv"));
    assert!(mounted_text_contains(
        &h.rt,
        "Save every row from this table."
    ));

    // A preflight that cannot start keeps the modal open with an in-place retry.
    h.restore_handle(None);
    click_key(&mut h.rt, "complete-export-format-csv");
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        h.rt.state.status,
        "Unavailable: The app is not ready to export. Try again."
    );
    assert!(active_key(&h.rt, "complete-export-preflight-error"));
    assert!(active_key(&h.rt, "complete-export-preflight-retry"));
    click_key(&mut h.rt, "complete-table-export-close");
    h.rt.frame(1.0 / 60.0);
    assert!(!h.rt.state.complete_table_export_ui.open);
    assert!(!active_key(&h.rt, "complete-table-export-modal"));

    // The preflight itself is a mounted phase while the estimate is checked.
    open_full_table_export(&mut h);
    assert!(h.activate_handle().is_none());
    click_key(&mut h.rt, "complete-export-format-jsonl");
    h.rt.frame(1.0 / 60.0);
    assert!(active_key(&h.rt, "complete-table-export-preflight"));
    assert!(active_key(&h.rt, "complete-export-preflight-spinner"));
    click_key(&mut h.rt, "complete-table-export-close");
    h.rt.frame(1.0 / 60.0);
    assert!(!h.rt.state.complete_table_export_ui.open);

    // Preflight resolves to the native save dialog, then a large table asks
    // for confirmation before the worker starts.
    open_full_table_export(&mut h);
    h.rt.state.complete_table_export_ui.test_preflight_estimate = Some(Some(15_000));
    click_key(&mut h.rt, "complete-export-format-csv");
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        h.rt.state.complete_table_export.format(),
        complete_table_export_host::Format::Csv
    );
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::ChoosingDestination
    ));
    {
        let (_, options) = h.rt.file_dialog().expect("save dialog is open");
        assert_eq!(options.title, "Export full table");
        assert_eq!(options.file_name.as_deref(), Some("fixture_events.csv"));
    }
    let destination =
        std::env::temp_dir().join(format!("mydbms-e2e-full-table-{}.csv", std::process::id()));
    h.rt.resolve_file_dialog(Some(destination.clone()))
        .expect("save dialog resolves");
    h.rt.frame(1.0 / 60.0);
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::AwaitingLargeTableConfirmation { estimate: 15_000 }
    ));
    assert!(active_key(&h.rt, "complete-export-warning"));
    assert!(mounted_text_contains(
        &h.rt,
        "This table has approximately 15,000 rows. Exporting may take a while."
    ));
    assert!(
        !active_key(&h.rt, "complete-export-progress-text"),
        "no worker runs before the large-table confirmation"
    );
    click_key(&mut h.rt, "complete-export-confirm");
    h.rt.frame(1.0 / 60.0);
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::Running { .. }
    ));
    let cancellation =
        h.rt.state
            .complete_table_export
            .cancellation()
            .expect("running export owns a cancel flag");
    assert!(!cancellation.load(std::sync::atomic::Ordering::Acquire));
    assert!(active_key(&h.rt, "complete-export-progress-text"));
    assert!(active_key(&h.rt, "complete-export-cancel"));

    h.complete_full_table_export(
        &[complete_table_export::ExportProgress {
            rows: 200,
            pages: 2,
            elapsed_ms: 5_000,
        }],
        None,
    );
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::Running {
            rows: 200,
            pages: 2,
            elapsed_ms: 5_000,
        }
    ));
    assert!(mounted_text_contains(
        &h.rt,
        "Exporting · 200 rows · 2 pages · 0:05"
    ));

    let file_name = destination
        .file_name()
        .expect("destination name")
        .to_string_lossy()
        .into_owned();
    h.complete_full_table_export(&[], Some(Ok(200)));
    assert_eq!(
        h.rt.state.complete_table_export.phase(),
        &complete_table_export_host::Phase::Complete { rows: 200 }
    );
    assert!(mounted_text_contains(
        &h.rt,
        &format!("Exported 200 rows to {file_name}.")
    ));
    assert!(active_key(&h.rt, "complete-export-again"));
    assert!(h.rt.state.complete_table_export_ui.open);

    // The export never moves the browse page, filters, selection or sort.
    assert_eq!(h.rt.state.browse.offset, offset);
    assert_eq!(h.rt.state.browse.filters, filters);
    assert_eq!(h.rt.state.grid.selected_row_indices(), selection);
    assert_eq!(h.rt.state.grid_key, grid_key);
    assert_eq!(h.rt.state.page_generation, page_generation);
    assert!(active_key(&h.rt, "browse-grid"));

    // Cancel: a running export is stopped and its flag is signalled.
    click_key(&mut h.rt, "complete-export-again");
    h.rt.frame(1.0 / 60.0);
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::Idle
    ));
    h.rt.state.complete_table_export_ui.test_preflight_estimate = Some(Some(0));
    click_key(&mut h.rt, "complete-export-format-sql");
    h.rt.frame(1.0 / 60.0);
    let cancelled_destination = std::env::temp_dir().join(format!(
        "mydbms-e2e-full-table-cancel-{}.sql",
        std::process::id()
    ));
    h.rt.resolve_file_dialog(Some(cancelled_destination.clone()))
        .expect("second save dialog resolves");
    h.rt.frame(1.0 / 60.0);
    assert!(matches!(
        h.rt.state.complete_table_export.phase(),
        complete_table_export_host::Phase::Running { .. }
    ));
    let second_token = h.rt.state.complete_table_export.token();
    let cancellation =
        h.rt.state
            .complete_table_export
            .cancellation()
            .expect("second worker owns a cancel flag");
    h.complete_full_table_export(
        &[complete_table_export::ExportProgress {
            rows: 40,
            pages: 1,
            elapsed_ms: 1_000,
        }],
        None,
    );
    assert!(mounted_text_contains(
        &h.rt,
        "Exporting · 40 rows · 1 pages · 0:01"
    ));
    click_key(&mut h.rt, "complete-export-cancel");
    h.rt.frame(1.0 / 60.0);
    assert!(!h.rt.state.complete_table_export_ui.open);
    assert!(!active_key(&h.rt, "complete-table-export-modal"));
    assert_eq!(
        h.rt.state.complete_table_export.phase(),
        &complete_table_export_host::Phase::Idle
    );
    assert!(
        cancellation.load(std::sync::atomic::Ordering::Acquire),
        "cancel must signal the running worker"
    );
    let tab_id = tabs_host::active_tab_id(&h.rt.state);
    complete_table_export_dispatch::apply_finish(&mut h.rt.state, &tab_id, second_token, Ok(5));
    assert_eq!(
        h.rt.state.complete_table_export.phase(),
        &complete_table_export_host::Phase::Idle,
        "a late worker completion cannot revive the cancelled export"
    );

    let _ = std::fs::remove_file(&destination);
    let _ = std::fs::remove_file(&cancelled_destination);
    h.restore_handle(previous_handle);
}
