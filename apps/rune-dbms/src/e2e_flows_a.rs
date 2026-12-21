//! Chained UI E2E flows driven through mounted Rune elements.
//! State assertions and element assertions are deliberately paired at every
//! step: a handler that changed state but stopped mounting its surface fails.

use super::e2e_harness::{complete_preview, page, Harness};
use crate::*;
use my_dbms_ffi::GuardedCellWriteOutcome;
use rune::{Key, Mods};
use std::time::Duration;

const ALL_EVENTS: &[&str] = &[
    "invoice.created",
    "payment.authorized",
    "customer.updated",
    "invoice.sent",
    "payment.captured",
    "subscription.renewed",
    "invoice.paid",
    "payment.refunded",
    "customer.created",
    "invoice.overdue",
    "payment.failed",
    "subscription.cancelled",
];

/// Runs one shell poll at `now`: a due auto-refresh tick requests exactly one
/// page, mirroring `shell_poll`. The clock is caller-supplied so the cadence is
/// deterministic instead of racing the real monotonic clock.
fn advance_auto_refresh(h: &mut Harness, now: Duration) -> bool {
    let due = browse_refresh_host::poll_at(&mut h.rt.state, now);
    if due && h.rt.state.route == Route::Browse && h.rt.state.has_page && !h.rt.state.loading {
        request_auto_refresh_page(&mut h.rt.state);
    }
    h.invalidate();
    h.frame(1.0 / 60.0);
    due
}

/// Secondary-press a mounted sidebar row, exactly as a right click arrives.
fn right_click_table(h: &mut Harness, table: &str) {
    // Virtual rows settle reorder and scroll offsets over frames; press only
    // once the row's rect is final.
    h.settle(10);
    let point = Harness::center(&h.find(table));
    h.rt.pointer_move(point.0, point.1);
    h.frame(1.0 / 60.0);
    h.rt.secondary_down(point.0, point.1);
    h.rt.secondary_up(point.0, point.1);
    h.frame(1.0 / 60.0);
}

/// The UI fixture keeps profiles in `State` only; pin preferences reference a
/// persisted profile, so write the visible one into the isolated engine first.
fn persist_fixture_profile(h: &Harness) {
    let profile = h.rt.state.profiles[0].clone();
    h.rt.state
        .engine
        .as_ref()
        .expect("fixture engine")
        .save_profile(my_dbms_ffi::ConnectionProfileInput {
            id: profile.id,
            name: profile.name,
            host: profile.host,
            port: profile.port,
            username: profile.username,
            password: String::new(),
            replace_saved_password: true,
            access_mode: profile.access_mode,
            tls_mode: profile.tls_mode,
            default_database: profile.default_database,
            folder: profile.folder,
            engine: profile.engine,
            d1_account_id: profile.d1_account_id,
        })
        .expect("fixture profile persisted");
}

#[test]
fn e2e_connect_profile_to_browse_via_clicks() {
    let mut h = Harness::empty();
    assert!(h.rt.state.profile.is_none(), "startup has no connection");
    assert!(h.rt.state.database.is_none());
    assert!(!h.has("browse-grid"), "startup has no table page");
    h.assert_mounted("connection-profile-fixture-profile-01", "button");

    h.click_key("connection-profile-fixture-profile-01");
    assert_eq!(h.rt.state.profile.as_deref(), Some("fixture-profile-01"));
    let catalog_generation = h.rt.state.database_catalog_generation;

    complete_database_catalog_load(
        &mut h.rt.state,
        "fixture-profile-01",
        catalog_generation,
        Ok(vec!["tenant_01".into(), "tenant_02".into()]),
        Vec::new(),
    );
    h.invalidate();
    h.frame(0.0);
    h.settle(4);
    assert_eq!(h.rt.state.connection_status, ConnectionStatus::Connected);
    assert_eq!(h.rt.state.databases, ["tenant_01", "tenant_02"]);
    let dialog = h.assert_mounted("database-chooser-dialog", "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Choose database"));
    let list = h.assert_mounted("database-chooser-list", "listbox");
    assert_eq!(list.label.as_deref(), Some("Databases"));
    h.assert_mounted("database-row-0", "option");

    h.click_key("database-row-0");
    assert_eq!(h.rt.state.database.as_deref(), Some("tenant_01"));
    assert!(h.rt.state.table.is_none());
    assert!(!h.rt.state.has_page);
    h.install_table_catalog(&["orders", "events"]);
    h.frame(0.0);
    assert!(h.has("table-sidebar-list"), "table catalog is mounted");
    assert!(h.has("orders"), "table row is mounted");

    let page_generation = h.rt.state.page_generation;
    h.click_key("table-search");
    h.type_text("orders");
    h.key(Key::Down);
    assert_eq!(
        h.rt.state.table_sidebar_highlight.as_deref(),
        Some("orders")
    );
    h.key(Key::Enter);
    assert_eq!(h.rt.state.table.as_deref(), Some("orders"));
    assert!(
        h.rt.state.page_generation > page_generation,
        "table selection requested a page"
    );
    assert!(
        !h.rt.state.has_page,
        "page is not installed before the reply"
    );

    h.complete_page(page(
        &["invoice.created", "payment.authorized"],
        0,
        25,
        false,
    ));
    assert!(h.rt.state.has_page, "table page installed");
    assert_eq!(h.rt.state.connection_status, ConnectionStatus::Connected);
    assert_eq!(h.rt.state.grid.visible_row_count(), 2);
    assert!(h.has("browse-grid"), "browse grid mounted after connect");
    let event_key = h.rt.state.grid.column_identity_at(1).unwrap().to_owned();
    h.assert_first_cell(&event_key, "invoice.created");
}

#[test]
fn e2e_stale_database_catalog_is_fenced_by_a_profile_switch() {
    let mut h = Harness::empty();
    // Keep the real dispatch lifecycle: with the sink installed, each profile
    // click stays Connecting while its catalog worker is outstanding.
    let previous_handle = h.activate_handle();
    h.click_key("connection-profile-fixture-profile-01");
    assert_eq!(h.rt.state.profile.as_deref(), Some("fixture-profile-01"));
    assert_eq!(h.rt.state.connection_status, ConnectionStatus::Connecting);
    let first_generation = h.rt.state.database_catalog_generation;

    // Switch profiles before the first catalog arrives.
    h.click_key("connection-profile-fixture-profile-02");
    assert_eq!(h.rt.state.profile.as_deref(), Some("fixture-profile-02"));
    let second_generation = h.rt.state.database_catalog_generation;
    assert!(
        second_generation > first_generation,
        "switching connections bumps the catalog generation"
    );
    h.restore_handle(previous_handle);

    // The first profile's catalog completes late: it must install nothing,
    // not even clear the new profile's loading flag.
    complete_database_catalog_load(
        &mut h.rt.state,
        "fixture-profile-01",
        first_generation,
        Ok(vec!["tenant_01".into()]),
        Vec::new(),
    );
    h.invalidate();
    h.settle(4);
    assert_eq!(h.rt.state.profile.as_deref(), Some("fixture-profile-02"));
    assert!(
        h.rt.state.databases.is_empty(),
        "a stale catalog cannot replace the switched profile's empty list"
    );
    assert!(
        h.rt.state.database_catalog_loading,
        "the stale reply cannot settle the new profile's load"
    );
    assert_eq!(h.rt.state.connection_status, ConnectionStatus::Connecting);
    assert!(!h
        .rt
        .state
        .palette_database_catalogs
        .contains_key("fixture-profile-01"));
    assert!(
        !h.elements().iter().any(|element| {
            element.text.as_deref() == Some("tenant_01")
                || element.label.as_deref() == Some("tenant_01")
        }),
        "tenant_01 never mounts after the switch"
    );

    complete_database_catalog_load(
        &mut h.rt.state,
        "fixture-profile-02",
        second_generation,
        Ok(vec!["tenant_02".into()]),
        Vec::new(),
    );
    h.invalidate();
    h.frame(0.0);
    h.settle(4);
    assert_eq!(h.rt.state.connection_status, ConnectionStatus::Connected);
    assert_eq!(h.rt.state.databases, ["tenant_02"]);
    assert!(!h.rt.state.database_catalog_loading);
    let dialog = h.assert_mounted("database-chooser-dialog", "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Choose database"));
    let option = h.assert_mounted("database-row-0", "option");
    assert_eq!(option.label.as_deref(), Some("tenant_02"));

    h.click_key("database-row-0");
    assert_eq!(h.rt.state.database.as_deref(), Some("tenant_02"));
    h.install_table_catalog(&["events"]);
    h.frame(0.0);
    assert!(h.has("table-sidebar-list"), "table catalog is mounted");
    h.click_key("events");
    assert_eq!(h.rt.state.table.as_deref(), Some("events"));
    h.complete_page(page(&["invoice.created"], 0, 25, false));
    assert!(h.rt.state.has_page);
    assert_eq!(h.rt.state.grid.visible_row_count(), 1);
    assert!(h.has("browse-grid"));
    let event_key = h.rt.state.grid.column_identity_at(1).unwrap().to_owned();
    h.assert_first_cell(&event_key, "invoice.created");
}

#[test]
fn e2e_auto_refresh_arm_tick_complete_and_stop() {
    let mut h = Harness::fixture();
    assert!(h.rt.state.browse_refresh.interval().is_none());
    assert!(!h.has("browse-auto-refresh-live"));
    assert!(!h.has("browse-auto-refresh-stop"));
    let clock = browse_refresh_host::monotonic_now();
    // The running shell polls every frame, so the controller already knows the
    // selected table before the user arms a cadence.
    assert!(!advance_auto_refresh(&mut h, clock));

    // The default 1280pt test window shows the footer controls directly; the
    // compact overflow menu is only for windows narrower than 1000pt.
    h.click_key("browse-auto-refresh");
    h.assert_mounted("browse-auto-refresh-menu-menu", "menu");
    h.click_label("5 seconds", "menuitemcheckbox");
    assert_eq!(
        h.rt.state.browse_refresh.interval(),
        Some(auto_refresh::AutoRefreshInterval::FiveSeconds)
    );
    assert!(h.rt.state.browse_refresh.is_on());
    h.frame(0.0);
    h.assert_mounted("browse-auto-refresh-live", "group");
    h.assert_mounted("browse-auto-refresh-stop", "button");
    assert_eq!(
        h.find("browse-auto-refresh").label.as_deref(),
        Some("Auto: 5s")
    );

    let generation = h.rt.state.page_generation;
    assert!(advance_auto_refresh(&mut h, clock + Duration::from_secs(6)));
    assert_eq!(
        h.rt.state.page_generation,
        generation + 1,
        "one due tick requests exactly one page"
    );
    assert_eq!(h.rt.state.auto_refresh_pending, Some(generation + 1));

    h.complete_page(page(ALL_EVENTS, 0, 25, false));
    assert!(
        h.rt.state.auto_refresh_pending.is_none(),
        "the page completion clears its pending flag"
    );
    assert!(h.rt.state.page_loaded_at.is_some());
    assert_eq!(
        h.rt.state.page_freshness_label,
        freshness_label_for(Duration::ZERO),
        "the installed page resets its freshness label"
    );
    assert_eq!(h.rt.state.grid.visible_row_count(), ALL_EVENTS.len());

    h.click_key("browse-auto-refresh-stop");
    assert!(h.rt.state.browse_refresh.interval().is_none());
    h.frame(0.0);
    assert!(!h.has("browse-auto-refresh-live"));
    assert!(!h.has("browse-auto-refresh-stop"));
    assert_eq!(
        h.find("browse-auto-refresh").label.as_deref(),
        Some("Auto: Off")
    );

    // The next cadence boundary would tick if the interval survived; stopped,
    // it does nothing.
    let generation = h.rt.state.page_generation;
    assert!(!advance_auto_refresh(
        &mut h,
        clock + Duration::from_secs(12)
    ));
    assert_eq!(h.rt.state.page_generation, generation);
}

#[test]
fn e2e_choosing_table_from_search_focuses_the_grid() {
    let mut h = Harness::fixture();
    h.rt.on_key = Some(copy_shortcut);
    h.chord(
        Key::Command('l'),
        Mods {
            cmd: true,
            logo: true,
            ..Mods::default()
        },
    );
    assert!(h.rt.state.table_search.focused);
    h.type_text("fixture_events");
    h.key(Key::Down);
    h.key(Key::Enter);
    assert_eq!(h.rt.state.table.as_deref(), Some("fixture_events"));
    assert!(
        !h.rt.state.table_search.focused,
        "choosing a table releases the sidebar search"
    );
    assert!(
        h.find("browse-grid").focused,
        "the grid owns the keyboard after choosing"
    );
    let before = h.rt.state.grid.selected_row_indices();
    h.key(Key::Down);
    assert_ne!(
        before,
        h.rt.state.grid.selected_row_indices(),
        "Down moves the grid selection"
    );
}

#[test]
fn e2e_choose_database_and_table_by_pointer() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.database = None;
    state.table = None;
    state.has_page = false;
    state.databases = vec!["tenant_01".into(), "tenant_02".into(), "tenant_03".into()];
    state.tables = vec!["orders".into(), "events".into()];
    let mut h = Harness::new(state);
    assert!(!h.has("database-chooser-dialog"));
    h.assert_mounted("database-select-trigger", "button");

    h.click_key("database-select-trigger");
    assert!(h.rt.state.database_select_open);
    let dialog = h.assert_mounted("database-chooser-dialog", "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Choose database"));
    h.assert_mounted("database-chooser-list", "listbox");
    let option = h.assert_mounted("database-row-1", "option");
    assert_eq!(option.label.as_deref(), Some("tenant_02"));

    h.click_key("database-row-1");
    assert_eq!(h.rt.state.database.as_deref(), Some("tenant_02"));
    assert!(h.rt.state.table.is_none());
    assert!(
        h.rt.state.tables.is_empty(),
        "old table catalog was dropped"
    );
    assert!(!h.rt.state.database_select_open, "chooser closed on pick");
    h.install_table_catalog(&["orders", "events", "audit_log"]);
    h.frame(0.0);
    h.settle(4);
    assert!(!h.has("database-chooser-dialog"), "chooser unmounted");
    assert_eq!(h.rt.state.tables, ["orders", "events", "audit_log"]);
    assert!(h.has("table-sidebar-list"));
    assert!(h.has("events"));

    let generation = h.rt.state.page_generation;
    h.click_key("events");
    assert_eq!(h.rt.state.table.as_deref(), Some("events"));
    assert!(h.rt.state.page_generation > generation);

    h.complete_page(page(&["invoice.created", "invoice.sent"], 0, 25, false));
    assert!(h.rt.state.has_page);
    assert_eq!(h.rt.state.grid.visible_row_count(), 2);
    assert!(h.has("browse-grid"));
    assert!(h.has("browse-filter-editor"));
    assert_eq!(
        h.find("table-context-database").text.as_deref(),
        Some("tenant_02")
    );
}

#[test]
fn e2e_add_filter_apply_and_clear() {
    let mut h = Harness::fixture();
    assert_eq!(h.rt.state.grid.visible_row_count(), 12);
    assert!(h.rt.state.browse.filters.is_empty());
    h.assert_mounted("filter-editor-add", "button");

    h.click_key("filter-editor-add");
    assert_eq!(h.rt.state.filter_editor.rows.len(), 2);
    let row = h.rt.state.filter_editor.rows.last().unwrap();
    assert_eq!(row.column, "event");
    assert!(row.enabled);
    let value_key = format!("filter-value-{}", row.id);
    h.assert_mounted(&value_key, "textbox");
    h.assert_mounted("filter-editor-apply", "button");

    h.click_key(&value_key);
    h.type_text("invoice.created");
    assert_eq!(
        h.rt.state
            .filter_editor
            .rows
            .last()
            .unwrap()
            .value_edit
            .text,
        "invoice.created"
    );
    assert!(
        h.rt.state.browse.filters.is_empty(),
        "draft is not applied yet"
    );

    let generation = h.rt.state.page_generation;
    h.click_key("filter-editor-apply");
    assert_eq!(h.rt.state.browse.filters.len(), 1);
    assert_eq!(h.rt.state.browse.filters[0].column, "event");
    assert_eq!(
        h.rt.state.browse.filters[0].value.as_deref(),
        Some("invoice.created")
    );
    assert_eq!(h.rt.state.filter_editor.applied, h.rt.state.browse.filters);
    assert_eq!(h.rt.state.status, filter_host::FILTER_APPLIED_STATUS);
    assert!(h.rt.state.page_generation > generation);
    assert!(h.has("filter-loading-progress") || h.has("filter-loading-progress-static"));

    h.complete_page(page(&["invoice.created"], 0, 25, false));
    assert_eq!(h.rt.state.grid.visible_row_count(), 1);
    assert!(!h.rt.state.browse.filter_loading);
    assert!(h.has("browse-grid"));
    let event_key = h.rt.state.grid.column_identity_at(1).unwrap().to_owned();
    h.assert_first_cell(&event_key, "invoice.created");

    // The editor stays mounted after Apply, so Clear is immediately reachable.
    h.click_key("filter-editor-clear");
    assert!(h.rt.state.browse.filters.is_empty());
    assert!(h.rt.state.filter_editor.applied.is_empty());
    assert_eq!(
        h.rt.state.filter_editor.rows.len(),
        1,
        "default row restored"
    );
    h.complete_page(page(ALL_EVENTS, 0, 25, false));
    assert_eq!(h.rt.state.grid.visible_row_count(), 12, "all rows are back");
    assert!(h.has("browse-filter-editor"));
    assert!(h.has("browse-grid"));
}

#[test]
fn e2e_filter_slash_enter_remove_and_clear() {
    let mut h = Harness::fixture();
    h.rt.on_key = Some(copy_shortcut);
    // Rest the filter area as the compact chip bar first.
    h.rt.state.filter_editor_expanded = false;
    h.invalidate();
    h.frame(0.0);
    assert!(h.has("filter-add"));

    // "/" opens the editor and focuses the selected row's value field.
    h.key(Key::Text("/".into()));
    assert!(h.rt.state.filter_editor_expanded);
    let id = h.rt.state.filter_editor.rows[0].id;
    assert!(
        h.rt.elements().into_iter().any(|e| e.focused
            && e.role == "textbox"
            && e.path.contains(&format!("filter-value-{id}"))),
        "/ must focus the selected filter value"
    );
    h.assert_mounted(&format!("filter-value-{id}"), "textbox");

    // Typing "/" into the value field inserts the character; the global chord
    // must not fire again while an editable field owns focus.
    h.type_text("/");
    assert_eq!(h.rt.state.filter_editor.rows[0].value_edit.text, "/");
    assert!(
        h.rt.state.filter_editor_expanded,
        "typing must not toggle the filter editor"
    );
    h.type_text("invoice");

    // Enter applies the draft and the editor stays mounted on the table.
    h.key(Key::Enter);
    assert!(h.rt.state.filter_editor_expanded);
    assert_eq!(h.rt.state.browse.filters.len(), 1);
    assert_eq!(
        h.rt.state.browse.filters[0].value.as_deref(),
        Some("/invoice")
    );
    h.complete_page(page(&["invoice.created"], 0, 25, false));
    h.assert_mounted(&format!("filter-remove-{id}"), "button");

    // The row's × removes just that filter and refetches.
    h.click_key(&format!("filter-remove-{id}"));
    assert!(h.rt.state.browse.filters.is_empty());
    h.complete_page(page(ALL_EVENTS, 0, 25, false));
    assert_eq!(h.rt.state.grid.visible_row_count(), 12);
}

#[test]
fn e2e_filter_shift_cmd_l_opens_and_cmd_backspace_clears() {
    let mut h = Harness::fixture();
    h.rt.on_key = Some(copy_shortcut);
    h.click_key("filter-editor-add");
    let id = h.rt.state.filter_editor.rows.last().unwrap().id;
    h.click_key(&format!("filter-value-{id}"));
    h.type_text("invoice");
    h.key(Key::Enter);
    assert_eq!(h.rt.state.browse.filters.len(), 1);
    h.complete_page(page(&["invoice.created"], 0, 25, false));
    assert!(h.has(&format!("filter-remove-{id}")));

    // Shift-Cmd-L is the filter-editor chord and reopens it.
    h.chord(
        Key::Command('l'),
        Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    );
    assert!(h.rt.state.filter_editor_expanded);

    // Cmd-Backspace clears every applied filter from inside the filter field.
    h.chord(
        Key::Backspace,
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    assert!(h.rt.state.browse.filters.is_empty());
    assert!(
        h.rt.state.filter_editor_expanded,
        "clearing keeps the filter editor mounted"
    );
    h.complete_page(page(ALL_EVENTS, 0, 25, false));
    assert_eq!(h.rt.state.grid.visible_row_count(), 12);
}

#[test]
fn e2e_header_sort_then_page_next_and_back() {
    let mut h = Harness::fixture();
    h.rt.state.grid_has_more = true;
    h.frame(0.0);
    let header_key = h.rt.state.grid.column_identity_at(0).unwrap().to_owned();
    assert_eq!(
        h.assert_mounted(&header_key, "columnheader").role,
        "columnheader"
    );
    h.assert_mounted("browse-page-next", "button");

    let header = Harness::center(&h.find(&header_key));
    h.rt.pointer_move(header.0, header.1);
    h.rt.secondary_down(header.0, header.1);
    h.rt.secondary_up(header.0, header.1);
    h.frame(1.0 / 60.0);
    h.assert_mounted("grid-column-header-menu", "menu");
    let item = h
        .elements()
        .into_iter()
        .find(|element| {
            element.label.as_deref() == Some("Sort Database Ascending")
                && element.role.starts_with("menuitem")
        })
        .expect("sort menu item mounted");
    let point = Harness::center(&item);
    let generation = h.rt.state.page_generation;
    h.click_point(point.0, point.1);
    assert_eq!(
        h.rt.state.browse.sort,
        Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Ascending,
        })
    );
    assert!(h.rt.state.page_generation > generation);
    assert!(!h.has("grid-column-header-menu"), "menu closed on pick");
    h.complete_page(page(ALL_EVENTS, 0, 25, true));
    assert!(h.has("browse-grid"));

    let generation = h.rt.state.page_generation;
    h.click_key("browse-page-next");
    assert_eq!(h.rt.state.browse.offset, 25);
    assert_eq!(h.rt.state.browse.fetch_mode, browse::PageFetchMode::Offset);
    assert!(h.rt.state.page_generation > generation);
    h.complete_page(page(&["invoice.paid", "payment.refunded"], 25, 25, true));
    assert_eq!(h.rt.state.browse.offset, 25);
    assert!(h.rt.state.grid_has_more);
    assert!(h.has("browse-page-previous"));
    let event_key = h.rt.state.grid.column_identity_at(1).unwrap().to_owned();
    h.assert_first_cell(&event_key, "invoice.paid");

    let generation = h.rt.state.page_generation;
    h.click_key("browse-page-previous");
    assert_eq!(h.rt.state.browse.offset, 0);
    assert!(h.rt.state.page_generation > generation);
    h.complete_page(page(ALL_EVENTS, 0, 25, true));
    assert_eq!(h.rt.state.browse.offset, 0);
    assert!(h.rt.state.has_page);
    assert!(h.rt.state.browse.sort.is_some(), "sort survived paging");
    assert_eq!(h.rt.state.grid.visible_row_count(), 12);
    h.assert_mounted("browse-page-next", "button");
    h.assert_mounted("browse-page-previous", "button");
}

#[test]
fn e2e_cell_double_click_edit_confirm_writeback() {
    let mut h = Harness::fixture();
    h.rt.state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
    h.frame(0.0);
    let column_key = h.rt.state.grid.column_identity_at(1).unwrap().to_owned();
    let cell = h.cell_rect(&column_key);
    h.double_click_point(cell[0] + 20.0, cell[1] + cell[3] / 2.0);
    h.settle(4);

    {
        let editor = h.rt.state.cell_editor.as_ref().expect("editor opened");
        assert!(!editor.read_only);
        assert_eq!(editor.target.as_ref().unwrap().target_column, "event");
    }
    h.assert_mounted("cell-editor-modal-content", "group");
    h.assert_mounted("cell-editor-text", "textbox");
    h.assert_mounted("cell-editor-status", "text");

    h.click_key("cell-editor-text");
    h.chord(
        Key::Command('a'),
        Mods {
            cmd: true,
            ..Default::default()
        },
    );
    h.type_text("invoice.updated");
    assert_eq!(
        h.rt.state.cell_editor.as_ref().unwrap().editor.text,
        "invoice.updated"
    );

    h.click_label("Preview update", "button");
    complete_preview(&mut h);
    assert!(h
        .rt
        .state
        .cell_editor
        .as_ref()
        .unwrap()
        .confirmation
        .is_some());
    h.assert_mounted("cell-editor-confirmation", "group");
    h.find_labeled("Save", "button");

    h.click_label("Save", "button");
    assert!(
        h.rt.state.cell_editor.as_ref().unwrap().error.is_some(),
        "Save dispatched the write through the unavailable-worker guard"
    );
    cell_editor_view::guarded_update_completed(
        &mut h.rt.state,
        Ok(GuardedCellWriteOutcome::Written),
    );
    let editor = h.rt.state.cell_editor.as_mut().unwrap();
    assert!(editor.closed);
    assert_eq!(editor.message, "Updated event.");
    h.rt.state.cell_editor = None;
    h.rt.state.cell_editor_session = h.rt.state.cell_editor_session.wrapping_add(1);
    h.rt.state.pending_refresh_status = Some("Updated event.".into());
    h.invalidate();
    h.frame(0.0);

    let mut events: Vec<&str> = ALL_EVENTS.to_vec();
    events[0] = "invoice.updated";
    h.complete_page(page(&events, 0, 25, false));
    assert_eq!(h.rt.state.grid.visible_row_count(), 12);
    assert_eq!(h.rt.state.status, "Updated event.");
    assert!(!h.has("cell-editor-text"), "editor closed after writeback");
    assert!(h.has("browse-grid"));
    h.assert_first_cell(&column_key, "invoice.updated");
}

#[test]
fn e2e_table_sidebar_context_menu_group_pin_query_and_copy() {
    let mut h = Harness::fixture();
    let catalog = [
        "orders",
        "events",
        "book_author",
        "book_publisher",
        "book_review",
    ];
    h.install_table_catalog(&catalog);
    h.frame(0.0);
    h.settle(2);
    let clipboard = h.use_memory_clipboard();
    let original_tab = tabs_host::active_tab_id(&h.rt.state);
    assert!(
        h.find("orders").rect[1] < h.find("events").rect[1],
        "the catalog order is the presentation before any pin"
    );

    // Group: the menu action folds shared prefixes into one header.
    assert!(!h.has("table-group-book_"));
    right_click_table(&mut h, "events");
    let menu = h.rt.popup_menu().expect("table context menu").clone();
    for id in [
        "copy-table-name",
        "toggle-pin-table",
        "toggle-table-grouping",
        "query-top-100-rows",
        "view-triggers",
    ] {
        assert!(menu.find(id).is_some(), "missing context action {id}");
    }
    for (id, title) in [
        ("toggle-table-grouping", "Group/Ungroup Table Names"),
        ("toggle-pin-table", "Pin/Unpin table"),
        ("query-top-100-rows", "Query Top 100 Rows"),
        ("copy-table-name", "Copy Table Name"),
    ] {
        assert_eq!(
            menu.find(id).map(|item| item.title()),
            Some(title),
            "mounted title for {id}"
        );
    }
    h.rt.resolve_popup(Some("toggle-table-grouping"))
        .expect("grouping action");
    h.frame(1.0 / 60.0);
    h.settle(2);
    assert!(table_sidebar_host::grouping_enabled(&h.rt.state));
    assert_eq!(h.rt.state.status, "Table names grouped by prefix");
    assert!(h.has("table-group-book_"));
    assert!(
        h.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("book  3")),
        "the group header counts its members"
    );

    // Pin: the worker persists the preference, then its queued UI update is
    // injected at the same completion boundary.
    persist_fixture_profile(&h);
    let previous_handle = h.activate_handle();
    right_click_table(&mut h, "events");
    h.rt.resolve_popup(Some("toggle-pin-table"))
        .expect("pin action");
    h.frame(1.0 / 60.0);
    h.settle_until("the pin worker to persist the preference", |h| {
        h.rt.state.engine.as_ref().is_some_and(|engine| {
            engine
                .pinned_tables("fixture-profile".into(), "fixture_database".into())
                .map(|pins| !pins.is_empty())
                .unwrap_or(false)
        })
    });
    let pins =
        h.rt.state
            .engine
            .as_ref()
            .expect("fixture engine")
            .pinned_tables("fixture-profile".into(), "fixture_database".into())
            .expect("pinned tables read");
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].table_name, "events");
    let target = table_sidebar_host::target(&h.rt.state, "events").expect("events target");
    let generation = h.rt.state.table_sidebar.generation;
    assert!(table_sidebar_host::apply_pin_result(
        &mut h.rt.state,
        &target,
        generation,
        false,
        Ok::<_, String>(()),
        Ok::<_, String>(pins),
    ));
    h.restore_handle(previous_handle);
    h.invalidate();
    h.settle(2);
    assert_eq!(h.rt.state.status, "Table pinned");
    assert_eq!(
        h.rt.state.tables.first().map(String::as_str),
        Some("events"),
        "a pin ranks its table first"
    );
    assert!(h.has("table-section-pinned"));
    assert!(
        h.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("PINNED  1")),
        "the pinned section header counts its rows"
    );
    h.settle_until("the pinned section to settle above the catalog", |h| {
        h.find("events").rect[1] < h.find("orders").rect[1]
    });
    assert!(
        h.find("events").rect[1] < h.find("orders").rect[1],
        "the pinned row moved above the rest of the catalog"
    );

    // Query top 100: a new SQL tab holds the exact statement, unrun.
    let tabs_before = h.rt.state.tabs.as_ref().expect("tabs").tabs().len();
    right_click_table(&mut h, "events");
    h.rt.resolve_popup(Some("query-top-100-rows"))
        .expect("query action");
    h.frame(1.0 / 60.0);
    h.settle(2);
    assert_eq!(h.rt.state.route, Route::Sql);
    assert_eq!(
        h.rt.state.tabs.as_ref().expect("tabs").tabs().len(),
        tabs_before + 1
    );
    let active = h.rt.state.tabs.as_ref().expect("tabs").active();
    assert_ne!(active.id, original_tab);
    assert_eq!(active.route, "sql");
    assert_eq!(
        h.rt.state.query_model.editor.text,
        "SELECT * FROM `fixture_database`.`events` LIMIT 100"
    );
    assert!(h.rt.state.query_model.last_run_sql.is_empty());
    assert!(h.rt.state.query_model.active_token.is_none());
    assert_eq!(h.rt.state.query_model.result_rows, 0);
    assert_eq!(
        h.rt.state.query_model.message,
        "Write a query and press Command-Return"
    );
    assert_eq!(h.rt.state.query_grid.row_count(), 0);
    assert!(
        h.has("sql-editor"),
        "the prefilled console mounts its editor"
    );

    // Copy table name: back on the browse tab the sidebar still targets the
    // clicked table, and the copied bytes are the canonical name.
    h.click_key(&format!("context-tab-{original_tab}"));
    h.frame(1.0 / 60.0);
    h.settle(2);
    h.install_table_catalog(&catalog);
    h.frame(0.0);
    right_click_table(&mut h, "events");
    h.rt.resolve_popup(Some("copy-table-name"))
        .expect("copy action");
    h.frame(1.0 / 60.0);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("events")
    );
}

#[test]
fn clicking_behind_dialog_does_not_select_sidebar() {
    let mut state = connections::fixture_state();
    crate::open_new_profile(&mut state);
    let mut harness = Harness::new(state);
    harness.settle(2);
    harness.assert_mounted("profile-editor-panel", "dialog");
    let profile_before = harness.rt.state.profile.clone();
    let target = harness.find("connection-profile-fixture-profile-02");
    let (x, y) = Harness::center(&target);
    harness.click_point(x, y);
    harness.settle(2);
    assert_eq!(
        harness.rt.state.profile, profile_before,
        "a click behind the dialog must not select a sidebar connection"
    );
    harness.assert_mounted("profile-editor-panel", "dialog");
}

fn menu_items(h: &Harness) -> Vec<String> {
    h.elements()
        .into_iter()
        .filter(|element| element.role == "menuitem")
        .filter_map(|element| element.label)
        .collect()
}

#[test]
fn e2e_keyboard_context_menu_opens_the_grid_and_tab_menus() {
    let mut h = Harness::fixture();
    h.click_key("browse-grid");
    h.settle(2);
    assert!(h.find("browse-grid").focused, "the grid owns the keyboard");

    h.chord(
        Key::Function(10),
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    h.settle(2);
    assert!(
        !menu_items(&h).is_empty(),
        "Shift+F10 mounts the grid cell menu"
    );

    h.key(Key::Escape);
    h.settle(2);
    h.chord(Key::ContextMenu, Mods::default());
    h.settle(2);
    assert!(
        !menu_items(&h).is_empty(),
        "the Menu key mounts the grid cell menu"
    );

    h.key(Key::Escape);
    h.settle(2);
    let tab_id = tabs_host::active_tab_id(&h.rt.state);
    h.click_key(&format!("context-tab-{tab_id}"));
    h.settle(2);
    h.chord(Key::ContextMenu, Mods::default());
    h.settle(2);
    assert!(
        menu_items(&h).iter().any(|item| item == "Move Right"),
        "the Menu key mounts the focused tab's menu"
    );
}

#[test]
fn e2e_keyboard_context_menu_opens_the_connection_card_menu() {
    let mut state = connections::fixture_state();
    state.saved_session = None;
    let mut h = Harness::new(state);
    h.settle(2);
    assert!(h.has("quick-connect-card-0"));
    h.rt.update(|_, tx| tx.focus("quick-connect-card-0", true));
    h.settle(2);

    h.chord(
        Key::Function(10),
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    h.settle(2);

    assert!(
        menu_items(&h).iter().any(|item| item == "Edit Connection"),
        "Shift+F10 mounts the card's action menu: {:?}",
        menu_items(&h)
    );
}

#[test]
fn e2e_tab_reorder_chords_move_the_focused_tab() {
    let mut h = Harness::fixture();
    h.click_key("add-context-tab");
    h.settle(2);
    let before: Vec<String> =
        h.rt.state
            .tabs
            .as_ref()
            .expect("tabs")
            .tabs()
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
    assert!(before.len() >= 2, "two tabs to swap");
    h.click_key(&format!("context-tab-{}", before[0]));
    h.settle(2);

    h.chord(
        Key::Command(']'),
        Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    );
    h.settle(2);

    let after: Vec<String> =
        h.rt.state
            .tabs
            .as_ref()
            .expect("tabs")
            .tabs()
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
    assert_eq!(after[0], before[1], "Cmd-Shift-] moves the tab right");
    assert_eq!(after[1], before[0]);
}
