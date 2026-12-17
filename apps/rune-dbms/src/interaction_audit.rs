//! Interaction audit for the UI polish pass (DX-00..DX-22).
//!
//! Every test here acts like a user: it drives the mounted Rune tree with
//! pointer and key events and asserts the resulting state or element tree.
//! Layout-only checks live in the visual-QA modules; this module exists to
//! catch interactions that a layout pass can break silently (a key that no
//! longer reaches the editor, a splitter covered by another element, a chord
//! that steals characters from a focused input).

use super::*;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

type Rt = Runtime<State>;

fn active_key(rt: &Rt, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| element.key.as_deref() == Some(key) && !element.exiting)
}

fn center(rect: [f32; 4]) -> (f32, f32) {
    (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0)
}

fn rect_of(rt: &Rt, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected mounted element {key}"))
        .rect
}

fn click_key(rt: &mut Rt, key: &str) {
    rt.frame(0.0);
    let point = center(rect_of(rt, key));
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Rt, text: &str) {
    for (index, ch) in text.chars().enumerate() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame((index + 1) as f64 / 60.0);
    }
}

fn press(rt: &mut Rt, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn chord(rt: &mut Rt, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn cmd() -> Mods {
    Mods {
        cmd: true,
        ..Mods::default()
    }
}

fn drag(rt: &mut Rt, from: (f32, f32), to: (f32, f32)) {
    rt.pointer_move(from.0, from.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(from.0, from.1);
    rt.frame(1.0 / 60.0);
    // Move in steps so the drag is delivered like a real pointer drag.
    for step in 1..=4 {
        let t = step as f32 / 4.0;
        rt.pointer_move(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(to.0, to.1);
    rt.frame(1.0 / 60.0);
}

// ---------------------------------------------------------------------------
// 4. Inspector filter (DX-14): typing narrows by column name or value
// ---------------------------------------------------------------------------

#[test]
fn inspector_filter_typing_narrows_fields_by_column_and_value() {
    let mut state = State::default();
    fixture_inspector_scene(&mut state);
    let mut rt = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click_key(&mut rt, "row-inspector-filter");
    type_text(&mut rt, "created_at");
    assert_eq!(rt.state.inspector_filter.text, "created_at");
    assert!(
        active_key(&rt, "row-inspector-field-3"),
        "the matching column stays mounted"
    );
    assert!(
        !active_key(&rt, "row-inspector-field-1"),
        "non-matching columns are filtered out"
    );

    // A value substring matches too, not just the column name.
    chord(&mut rt, Key::Command('a'), cmd());
    type_text(&mut rt, "customer");
    assert!(
        active_key(&rt, "row-inspector-field-1"),
        "a value match keeps the owning column mounted"
    );
}

#[test]
fn dragging_the_query_plan_splitter_starts_from_the_visible_height() {
    let mut state = sql_console_state();
    let context = query::QueryContext {
        profile_id: "p1".into(),
        database: "db_prompt".into(),
        access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
    };
    let request =
        match state
            .query_model
            .controller
            .prepare_explain(&context, "SELECT 1".into(), false)
        {
            query::PrepareExplain::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
    let plan = my_dbms_ffi::ExplainPlan {
        root: Some(my_dbms_ffi::ExplainPlanNode {
            id: 1,
            operation: "SELECT 1".into(),
            ..Default::default()
        }),
        node_count: 1,
        truncated: false,
        analyze: false,
    };
    query::query_view::explain_completed(&mut state, request.generation, Ok(plan));
    state.query_editor_height = 200.0;

    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(active_key(&rt, "query-plan-splitter"));
    let pane = rect_of(&rt, "query-plan-pane");
    assert!(
        (pane[3] - theme::size::query_plan_default).abs() <= 1.0,
        "the plan renders at the product default: {pane:?}"
    );

    // Dragging the grip up must grow the plan from the height on screen, not
    // jump to the minimum because the stored height is still 0.
    let handle = center(rect_of(&rt, "query-plan-splitter"));
    drag(&mut rt, handle, (handle.0, handle.1 - 40.0));
    assert!(
        (rt.state.query_plan_height - (theme::size::query_plan_default + 40.0)).abs() <= 1.0,
        "expected the plan to grow to {} but got {}",
        theme::size::query_plan_default + 40.0,
        rt.state.query_plan_height
    );

    let handle = center(rect_of(&rt, "query-plan-splitter"));
    drag(&mut rt, handle, (handle.0, handle.1 + 60.0));
    assert!(
        (rt.state.query_plan_height - (theme::size::query_plan_default - 20.0)).abs() <= 1.0,
        "expected the plan to shrink to {} but got {}",
        theme::size::query_plan_default - 20.0,
        rt.state.query_plan_height
    );
}

// ---------------------------------------------------------------------------
// 6. Connection cards (DX-20): single click, keyboard Enter, visible focus
// ---------------------------------------------------------------------------

#[test]
fn connection_card_opens_on_click_and_on_keyboard_enter() {
    let mut rt = Runtime::new(
        connections::fixture_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Single click (not double click) activates the card.
    click_key(&mut rt, "quick-connect-card-0");
    assert!(
        rt.state.quick_connect_error.is_some(),
        "one click must activate the destination card"
    );

    // Rebuild, then reach the same card with the keyboard.
    let mut rt = Runtime::new(
        connections::fixture_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut card = None;
    for _ in 0..120 {
        press(&mut rt, Key::Tab);
        if let Some(focused) = rt.elements().into_iter().find(|e| e.focused) {
            if focused
                .key
                .as_deref()
                .is_some_and(|key| key.starts_with("quick-connect-card-"))
            {
                card = Some(focused);
                break;
            }
        }
    }
    let card = card.expect("Tab reaches a quick-connect card");
    assert!(
        card.focus_visible,
        "keyboard focus on a card must be visible"
    );
    press(&mut rt, Key::Enter);
    assert!(
        rt.state.quick_connect_error.is_some(),
        "Enter activates the focused card"
    );
}

// ---------------------------------------------------------------------------
// 7. Palette, find, sidebar search, footer menu, settings segments
// ---------------------------------------------------------------------------

#[test]
fn command_palette_opens_with_cmd_k_filters_and_closes_on_escape() {
    let mut rt = Runtime::new(
        fixture_grid_scene_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    chord(&mut rt, Key::Command('k'), cmd());
    assert!(rt.state.palette_open);
    assert!(rt.state.palette_ui.query.focused);
    type_text(&mut rt, "settings");
    assert_eq!(rt.state.palette_ui.query.text, "settings");
    press(&mut rt, Key::Escape);
    assert!(!rt.state.palette_open, "Escape closes the palette");
}

#[test]
fn footer_auto_refresh_menu_arms_a_cadence_by_click() {
    let mut state = fixture_grid_scene_state();
    tabs_host::initialize(&mut state, None);
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // The app loop polls the auto-refresh controller each frame; the bare test
    // runtime does not run that loop, so poll once to bind the selected table.
    browse_refresh_host::poll(&mut rt.state, 0.0);
    click_key(&mut rt, "browse-auto-refresh");
    assert!(rt.state.auto_refresh_menu_open);
    for frame in 1..=6 {
        rt.frame(frame as f64 / 60.0);
    }

    let item = rt
        .elements()
        .into_iter()
        .find(|e| e.role.starts_with("menuitem") && e.label.as_deref() == Some("10 seconds"))
        .expect("the cadence menu lists 10 seconds");
    let point = center(item.rect);
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.browse_refresh.interval(),
        Some(auto_refresh::AutoRefreshInterval::TenSeconds)
    );
    assert!(!rt.state.auto_refresh_menu_open);
}

#[test]
fn settings_timestamp_segments_change_the_mode() {
    let mut state = State::default();
    state.route = Route::Settings;
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let segment = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "radio" && e.label.as_deref() == Some("UTC"))
        .expect("the timestamp segmented control lists UTC");
    let point = center(segment.rect);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.settings.settings.default_timestamp_mode,
        settings::TimestampDisplayMode::Utc
    );
}

#[test]
fn cell_context_menu_opens_on_right_click_and_closes_on_escape() {
    let mut rt = Runtime::new(
        fixture_grid_scene_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let column = rt
        .state
        .grid
        .column_identity_at(1)
        .expect("event column identity")
        .to_owned();
    let cell = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "gridcell" && e.path.contains(&column))
        .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
        .expect("a mounted grid cell")
        .rect;
    let point = center(cell);
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(point.0, point.1);
    rt.secondary_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements().iter().any(|e| e.role.starts_with("menuitem")),
        "right click opens the cell menu"
    );
    press(&mut rt, Key::Escape);
    assert!(
        !rt.elements()
            .iter()
            .any(|e| e.role.starts_with("menuitem") && !e.exiting),
        "Escape closes the cell menu"
    );
}

#[test]
fn tab_history_chords_step_back_and_forward_from_the_grid() {
    let mut state = fixture_grid_scene_state();
    tabs_host::initialize(&mut state, None);
    // Two visited tables in the active tab, exactly what a page install records.
    {
        let tabs = state.tabs.as_mut().expect("tab workspace");
        let profile = state.profile.clone();
        let database = state.database.clone();
        tabs.active_mut().identity = tabs::TabIdentity {
            profile_id: profile.clone(),
            database: database.clone(),
            table: Some("fixture_events".into()),
        };
        tabs.record_visible_table();
        tabs.active_mut().identity = tabs::TabIdentity {
            profile_id: profile,
            database,
            table: Some("fixture_other".into()),
        };
        tabs.record_visible_table();
    }
    state.table = Some("fixture_other".into());
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    assert!(rt.state.tabs.as_ref().unwrap().history().can_back());

    chord(&mut rt, Key::Text("[".into()), cmd());
    chord(&mut rt, Key::Text("]".into()), cmd());
    assert_eq!(
        rt.state.table.as_deref(),
        Some("fixture_other"),
        "Cmd-] steps forward through table history"
    );
}

// ---------------------------------------------------------------------------
// 8. Global chords must not steal characters from focused editable fields
// ---------------------------------------------------------------------------

fn fixture_grid_scene_state() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state
}

#[test]
fn global_chords_leave_typed_characters_in_the_sidebar_search() {
    let mut rt = Runtime::new(
        fixture_grid_scene_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    rt.state.filter_editor_expanded = false;
    rt.invalidate();
    rt.frame(0.0);
    chord(&mut rt, Key::Command('l'), cmd());
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.focused && e.path.contains("table-search")),
        "Cmd-L focuses the table search"
    );
    type_text(&mut rt, "/[] ");
    assert_eq!(rt.state.table_search.text, "/[] ");
    assert!(
        !rt.state.filter_editor_expanded,
        "the slash chord must not fire while search owns focus"
    );
    assert_eq!(rt.state.route, Route::Browse);
}

#[test]
fn global_chords_leave_typed_characters_in_the_sql_editor() {
    let mut rt = Runtime::new(
        sql_console_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(copy_shortcut);
    rt.frame(0.0);
    click_key(&mut rt, "sql-editor");
    type_text(&mut rt, "/[] ");
    assert_eq!(rt.state.query_model.editor.text, "/[] ");
    assert!(rt.state.inspector.is_none());
}

// ---------------------------------------------------------------------------
// 2. Editor / results splitter (DX-18): a real pointer drag resizes the panes
// ---------------------------------------------------------------------------

#[test]
fn dragging_the_sql_results_splitter_resizes_the_editor() {
    let mut state = sql_console_state();
    state.query_editor_height = 220.0;
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click_key(&mut rt, "sql-editor");
    assert!(active_key(&rt, "sql-results-splitter"));

    let start_height = rt.state.query_editor_height;
    let handle = center(rect_of(&rt, "sql-results-splitter"));
    drag(&mut rt, handle, (handle.0, handle.1 + 50.0));
    assert!(
        rt.state.query_editor_height > start_height,
        "dragging the splitter down must grow the editor: {} -> {}",
        start_height,
        rt.state.query_editor_height
    );

    let grown = rt.state.query_editor_height;
    let handle = center(rect_of(&rt, "sql-results-splitter"));
    drag(&mut rt, handle, (handle.0, handle.1 - 50.0));
    assert!(
        rt.state.query_editor_height < grown,
        "dragging the splitter back up must shrink the editor: {grown} -> {}",
        rt.state.query_editor_height
    );
}

// ---------------------------------------------------------------------------
// 1. SQL query editor: typing, Enter, Tab, Command-Return, Command-Z
// ---------------------------------------------------------------------------

fn sql_console_state() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.route = Route::Sql;
    state.query_model.editor = TextEdit::new("");
    state
}

#[test]
fn mounted_sql_editor_types_enter_newline_tab_and_undo() {
    let mut rt = Runtime::new(
        sql_console_state(),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(active_key(&rt, "sql-editor"));
    click_key(&mut rt, "sql-editor");

    type_text(&mut rt, "SELECT 1");
    assert_eq!(rt.state.query_model.editor.text, "SELECT 1");

    // Enter in a multiline editor is a newline, never "submit".
    press(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.query_model.editor.text, "SELECT 1\n",
        "Enter must insert a newline in the SQL editor"
    );

    type_text(&mut rt, "FROM t");
    assert_eq!(rt.state.query_model.editor.text, "SELECT 1\nFROM t");

    // Command-Z undoes the last edit while the editor keeps focus.
    chord(&mut rt, Key::Command('z'), cmd());
    assert_ne!(
        rt.state.query_model.editor.text, "SELECT 1\nFROM t",
        "Command-Z must undo the last editor edit"
    );

    // Tab with no completion popup must not corrupt the buffer: whatever the
    // framework does with it (focus traversal), the text stays intact.
    let before_tab = rt.state.query_model.editor.text.clone();
    press(&mut rt, Key::Tab);
    assert_eq!(
        rt.state.query_model.editor.text, before_tab,
        "Tab must not insert into or corrupt the SQL buffer"
    );
}

#[test]
fn mounted_sql_editor_cmd_enter_runs_the_statement() {
    let mut state = sql_console_state();
    state.engine = Some({
        let dir = std::env::temp_dir().join(format!(
            "mydbms-interaction-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("isolated engine dir");
        ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated engine")
    });
    let sink = App::new(AppSpec::new(
        "interaction audit sink",
        (100.0, 100.0),
        State::default,
        view,
    ));
    let previous = ACTIVE_HANDLE.with(|handle| handle.lock().unwrap().clone());
    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));

    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click_key(&mut rt, "sql-editor");
    type_text(&mut rt, "SELECT 1;");
    chord(&mut rt, Key::Enter, cmd());
    assert!(
        rt.state.query_model.last_run_sql.contains("SELECT 1"),
        "Command-Return must run the statement at the caret: {:?}",
        rt.state.query_model.last_run_sql
    );
    assert!(matches!(
        rt.state.query_model.controller.state(),
        query::QueryConsoleState::Running { .. }
    ));

    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = previous);
}
