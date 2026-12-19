use super::*;

fn table() -> State {
    let mut s = State::default();
    fixture_grid_scene(&mut s);
    // The product rests on the compact chip bar; the filter fixtures that need
    // the full editor set this back to true themselves.
    s.filter_editor_expanded = false;
    s
}
fn inspector() -> State {
    let mut s = table();
    s.inspector = grid::inspector::inspect_row(&s.grid, 0);
    // A real open follows a press on the row, which selects it first; mirror
    // that here so the capture shows the selected-row treatment.
    if let Some(id) = s.grid.visible_row_identity_at(0).map(str::to_owned) {
        s.grid.table_state_mut().select(id);
    }
    s
}
fn scrolled_inspector() -> State {
    let mut s = large_json();
    s.inspector_filter = TextEdit::new(String::new());
    s
}
fn large_json() -> State {
    let mut s = inspector();
    let cell = &mut s.inspector.as_mut().unwrap().cells[4];
    cell.value=Some(serde_json::json!({"long_property_name_for_layout_review":"synthetic value ".repeat(40),"nested":{"unbroken":"synthetic".repeat(50),"items":[1,2,3]}}).to_string());
    cell.rendered_value = None;
    s.inspector_filter = TextEdit::new("payload");
    s
}
fn header() -> State {
    let mut s = table();
    s.grid.visual_review_menu(true);
    s
}
fn cell() -> State {
    let mut s = table();
    s.grid.visual_review_menu(false);
    s
}
fn actions_menu() -> State {
    let mut s = table();
    s.browse_actions_menu = true;
    s
}
/// Footer auto-refresh menu open with a cadence armed: shows the checked item
/// and the live dot next to the trigger.
fn auto_refresh_menu() -> State {
    let mut s = table();
    browse_refresh_host::poll_at(&mut s, browse_refresh_host::monotonic_now());
    s.browse_refresh
        .set_interval(Some(auto_refresh::AutoRefreshInterval::FiveSeconds));
    s.auto_refresh_menu_open = true;
    s
}
/// Sidebar with a pinned section above the rest of the catalog.
fn sidebar_pinned() -> State {
    let mut s = table();
    s.tables = vec![
        "fixture_events".into(),
        "audit_log".into(),
        "customers".into(),
        "invoices".into(),
        "orders".into(),
    ];
    s.pinned_tables = ["audit_log", "orders"]
        .into_iter()
        .map(|table| my_dbms_ffi::PinnedTableRecord {
            profile_id: "fixture-profile".into(),
            database_name: "fixture_database".into(),
            table_name: table.into(),
        })
        .collect();
    s
}
fn search_empty() -> State {
    let mut s = table();
    s.table_search = TextEdit::new("no_synthetic_match");
    s
}
fn find() -> State {
    let mut s = table();
    s.grid_find_text = TextEdit::new("payment");
    s.grid.set_find_query("payment".into());
    s
}
fn disconnected() -> State {
    let mut s = table();
    s.has_page = false;
    s.status = "Not connected · choose a connection to continue".into();
    s
}
fn failed() -> State {
    let mut s = table();
    s.has_page = false;
    s.loading = false;
    s.status = "Browse failed".into();
    s.error = Some("database connection failed".into());
    s.browse.filters = vec![TableFilterInput {
        column: "tenant_id".into(),
        operator: TableFilterOperator::Equal,
        value: Some("42".into()),
        second_value: None,
    }];
    s
}
/// A loaded page whose filters match nothing: the empty state must name the
/// filter count and offer Clear filters.
fn filtered_empty() -> State {
    let mut s = table();
    let filters = vec![TableFilterInput {
        column: "event".into(),
        operator: TableFilterOperator::Equal,
        value: Some("no_such_event".into()),
        second_value: None,
    }];
    s.browse.filters = filters.clone();
    s.filter_editor
        .install_applied(&s.grid.column_metadata(), &filters);
    let identities: Vec<String> = (0..s.grid.row_count())
        .filter_map(|index| s.grid.row_identity_at(index).map(str::to_owned))
        .collect();
    s.grid.remove_rows_by_identity(&identities);
    s.status = "No rows on this page".into();
    s
}
/// No table chosen yet, with three recent tables so the pane can show chips.
fn no_table_selected() -> State {
    let mut s = table();
    s.table = None;
    s.has_page = false;
    s.tables = vec![
        "fixture_events".into(),
        "customers".into(),
        "orders".into(),
        "invoices".into(),
    ];
    for table in ["fixture_events", "customers", "orders"] {
        crate::startup_host::record_recent_visited_table(
            &mut s,
            "fixture-profile",
            "fixture_database",
            table,
        );
    }
    s
}
/// One row where `note` is SQL NULL and `memo` is the empty string, plus rows
/// that swap them and one literal "NULL" text, so the markers can be compared
/// in the grid and in the inspector.
fn null_empty() -> State {
    let mut s = table();
    let columns = vec![
        TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        },
        TableColumnRecord {
            name: "note".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "memo".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        },
    ];
    let chunk = |kind, ints: Vec<i64>, strings: Vec<String>, nulls: Vec<u8>| ColumnChunk {
        kind,
        null_bitmap: nulls,
        int64_values: ints,
        float64_values: Vec::new(),
        string_values: strings,
        binary_values: Vec::new(),
        truncated_bitmap: Vec::new(),
    };
    let page = TablePageRecord {
        columns: Some(columns),
        column_chunks: vec![
            chunk(
                ColumnKind::SignedInteger,
                vec![1, 2, 3],
                Vec::new(),
                Vec::new(),
            ),
            // note: NULL, "", "present"
            chunk(
                ColumnKind::Text,
                Vec::new(),
                vec!["".into(), "present".into()],
                vec![0b0000_0101],
            ),
            // memo: "", literal "NULL", NULL
            chunk(
                ColumnKind::Text,
                Vec::new(),
                vec!["".into(), "NULL".into()],
                vec![0b0000_0100],
            ),
        ],
        offset: 0,
        page_size: 25,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 3,
        column_count: 3,
        schema_generation: 1,
        effective_sort: None,
    };
    let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
    s.grid
        .install_page(grid::prepare_page(key.clone(), &page, None).expect("null/empty fixture"));
    s.grid_key = Some(key);
    s.filter_editor_key = None;
    s.inspector = grid::inspector::inspect_row(&s.grid, 0);
    s
}
/// The cell editor on the empty-string cell: its placeholder must read `""`,
/// never the "Cell value" hint or the NULL placeholder.
fn null_empty_editor() -> State {
    let mut s = null_empty();
    cell_host::open(&mut s, 0, 2);
    s
}
fn slow_filters() -> State {
    let mut s = table();
    s.has_page = false;
    s.loading = true;
    s.table_load_elapsed_secs = 10;
    s.browse.filters = vec![
        TableFilterInput {
            column: "tenant_id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("42".into()),
            second_value: None,
        },
        TableFilterInput {
            column: "event".into(),
            operator: TableFilterOperator::Contains,
            value: Some("signup_completed".into()),
            second_value: None,
        },
    ];
    s.browse.sort = Some(TableSortInput {
        column: "created_at".into(),
        direction: TableSortDirection::Descending,
    });
    s
}
fn filters() -> State {
    let mut s = table();
    s.filter_editor_expanded = true;
    for _ in 0..7 {
        s.filter_editor.add_row(&s.grid.column_metadata());
    }
    s
}
/// The collapsed chip bar with three applied filters: the resting filter
/// surface a browsed table actually shows.
fn applied_filters() -> State {
    let mut s = table();
    let filters = vec![
        TableFilterInput {
            column: "event".into(),
            operator: TableFilterOperator::Equal,
            value: Some("created".into()),
            second_value: None,
        },
        TableFilterInput {
            column: "tenant_id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("42".into()),
            second_value: None,
        },
    ];
    s.browse.filters = filters.clone();
    s.filter_editor
        .install_applied(&s.grid.column_metadata(), &filters);
    s
}
fn sorted() -> State {
    let mut s = table();
    s.browse.local_sort_enabled = true;
    s.browse.local_sort = Some(TableSortInput {
        column: "event".into(),
        direction: TableSortDirection::Ascending,
    });
    s.grid.set_local_sort_enabled(true);
    assert!(s.grid.apply_local_sort("event", SortDir::Ascending));
    s
}
fn later_page() -> State {
    let mut s = table();
    s.browse.offset = 25;
    s
}
fn loading_page() -> State {
    let mut s = table();
    s.loading = true;
    s.status = "Loading page".into();
    s
}
/// Same synthetic page as `table-browse`, with the active profile switched to
/// read-write so the warning badge and the safety hairline are captured.
fn read_write() -> State {
    let mut s = table();
    let active = s.profile.clone();
    if let Some(profile) = s
        .profiles
        .iter_mut()
        .find(|profile| Some(profile.id.as_str()) == active.as_deref())
    {
        profile.access_mode = ProfileAccessMode::ReadWrite;
    }
    s
}

pub(crate) fn inspector_state_for_snapshot() -> State {
    inspector()
}

#[test]
fn visual_qa_snapshot_browse_table() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "browse-table-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(table()),
    );
}

#[test]
fn visual_qa_snapshot_browse_inspector() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "browse-inspector-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(inspector()),
    );
}

#[test]
fn visual_qa_tree_row_inspector_stays_inside_the_window() {
    let runtime =
        crate::visual_qa_workspace::mount_snapshot_runtime(inspector_state_for_snapshot());
    let (width, height) = crate::visual_qa_workspace::SNAPSHOT_SIZE;
    let inspector = runtime
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("row-inspector"))
        .expect("row inspector");
    let rect = inspector.rect;
    assert!(
        rect[0] >= 0.0,
        "inspector starts left of the window: {rect:?}"
    );
    assert!(
        rect[1] >= 0.0,
        "inspector starts above the window: {rect:?}"
    );
    assert!(
        rect[0] + rect[2] <= width + 1.0,
        "inspector overflows the right edge: {rect:?}"
    );
    assert!(
        rect[1] + rect[3] <= height + 1.0,
        "inspector overflows the bottom edge: {rect:?}"
    );
}

#[test]
fn visual_qa_tree_grid_starts_within_130_when_unfiltered() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut rt = rune::Runtime::new(table(), view, size, rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let grid = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-grid"))
            .expect("browse grid");
        assert!(
            grid.rect[1] <= 130.0,
            "the collapsed filter bar must leave the grid at y <= 130, got {} at {size:?}",
            grid.rect[1]
        );
    }
}

#[test]
fn visual_qa_tree_applied_filter_chips_stay_above_the_grid() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut rt = rune::Runtime::new(applied_filters(), view, size, rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let bar = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("browse-filter-editor"))
            .expect("filter bar")
            .rect;
        for index in 0..2 {
            let chip = elements
                .iter()
                .find(|element| {
                    element.key.as_deref() == Some(format!("filter-chip-{index}").as_str())
                })
                .unwrap_or_else(|| panic!("chip {index} is mounted at {size:?}"));
            assert!(
                chip.visible[2] > 0.0 && chip.visible[3] > 0.0,
                "chip {index} is clipped at {size:?}: {chip:?}"
            );
            assert!(
                chip.rect[0] >= bar[0] - 1.0
                    && chip.rect[0] + chip.rect[2] <= bar[0] + bar[2] + 1.0,
                "chip {index} lies outside the filter bar at {size:?}: {:?} in {bar:?}",
                chip.rect
            );
        }
        let grid = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("browse-grid"))
            .expect("browse grid");
        assert!(grid.rect[1] <= 130.0, "grid y {} at {size:?}", grid.rect[1]);
    }
}

#[test]
fn visual_qa_tree_grid_header_aligns_with_cells() {
    let runtime =
        crate::visual_qa_workspace::mount_snapshot_runtime(inspector_state_for_snapshot());
    let elements = runtime.elements();
    let inside = |outer: [f32; 4], inner: [f32; 4]| {
        inner[0] >= outer[0] - 0.5
            && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
            && inner[1] >= outer[1] - 0.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
    };
    let header_text = |label: &str| {
        let header = elements
            .iter()
            .find(|element| {
                element.role == "columnheader" && element.label.as_deref() == Some(label)
            })
            .unwrap_or_else(|| panic!("{label} header"));
        elements
            .iter()
            .find(|element| element.role == "text" && inside(header.rect, element.rect))
            .unwrap_or_else(|| panic!("{label} header text"))
            .rect
    };
    let cell_text = |column: usize| {
        let key = format!("grid-cell-0-{column}");
        elements
            .iter()
            .find(|element| element.role == "text" && element.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("first-row cell {column}"))
            .rect
    };

    // Column 0 is BIGINT: the header label and the value share a right edge.
    let header_id = header_text("id");
    let cell_id = cell_text(0);
    let header_right = header_id[0] + header_id[2];
    let cell_right = cell_id[0] + cell_id[2];
    assert!(
        (header_right - cell_right).abs() <= 1.0,
        "numeric column header right edge {header_right} vs cell {cell_right}: header {header_id:?} cell {cell_id:?}"
    );

    // Column 2 is text: they share a left edge.
    let header_state = header_text("state");
    let cell_state = cell_text(2);
    assert!(
        (header_state[0] - cell_state[0]).abs() <= 1.0,
        "text column header left edge {} vs cell {}: header {header_state:?} cell {cell_state:?}",
        header_state[0],
        cell_state[0]
    );
}

#[test]
fn visual_qa_tree_selected_row_is_tinted_with_the_accent() {
    let runtime =
        crate::visual_qa_workspace::mount_snapshot_runtime(inspector_state_for_snapshot());
    let row_id = runtime
        .state
        .grid
        .visible_row_identity_at(0)
        .expect("first row")
        .to_owned();
    let elements = runtime.elements();
    let row = elements
        .iter()
        .find(|element| element.role == "row" && element.key.as_deref() == Some(row_id.as_str()))
        .expect("selected row element");
    let zebra = elements
        .iter()
        .find(|element| element.role == "row" && element.key.as_deref() != Some(row_id.as_str()))
        .expect("another row");
    let kit = crate::app_kit(&runtime.state, true);
    let expected = kit.alpha(kit.c.text_accent, crate::theme::grid::SELECTED_ALPHA);
    assert_eq!(
        row.fill.hex().get(..7),
        expected.hex().get(..7),
        "selected row is painted in the accent, not the zebra tint"
    );
    assert!(row.fill.a > 0.0, "selected row has a visible wash");
    assert_ne!(row.fill, zebra.fill, "selection is distinct from zebra");
}

#[test]
fn fourth_filter_and_remove_are_reachable_by_wheel_in_full_window() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let state = filters();
        let id = state.filter_editor.rows[7].id;
        let mut rt = rune::Runtime::new(state, crate::view, size, rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let viewport = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("browse-filter-editor"))
            .unwrap()
            .rect;
        let row_key = format!("filter-row-{id}");
        let remove_key = format!("filter-remove-{id}");
        let before = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&row_key))
            .unwrap()
            .rect;
        rt.wheel(viewport[0] + 20.0, viewport[1] + 20.0, -100000.0);
        for n in 1..12 {
            rt.frame(n as f64 / 60.0);
        }
        let elements = rt.elements();
        let row_viewport = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&format!("filter-row-scroll-{id}")))
            .unwrap()
            .rect;
        let remove_rect = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&remove_key))
            .unwrap()
            .rect;
        let overflow = remove_rect[0] + remove_rect[2] - (row_viewport[0] + row_viewport[2]) + 10.0;
        if overflow > 0.0 {
            rt.wheel_xy(
                row_viewport[0] + row_viewport[2] - 10.0,
                row_viewport[1] + row_viewport[3] / 2.0,
                -overflow,
                0.0,
            );
            rt.frame(0.1);
        }
        let elements = rt.elements();
        for key in [&row_key, &remove_key] {
            let node = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap();
            assert!(
                node.visible[3] + 1.0 >= node.rect[3] && node.visible[2] > 0.0,
                "{key} clipped vertically at {size:?}: {node:?}"
            );
            assert!(
                node.rect[1] >= viewport[1] - 1.0
                    && node.rect[1] + node.rect[3] <= viewport[1] + viewport[3] + 1.0
            );
        }
        assert!(
            row_viewport[0] >= viewport[0] - 1.0
                && row_viewport[0] + row_viewport[2] <= viewport[0] + viewport[2] + 1.0,
            "filter row viewport overflows the editor at {size:?}: {row_viewport:?} / {viewport:?}"
        );
        let after = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&row_key))
            .unwrap()
            .rect;
        assert!(
            after[1] < before[1],
            "filter row did not scroll at {size:?}"
        );

        assert_eq!(rt.state.filter_editor.rows.len(), 8);
        let remove = elements
            .iter()
            .find(|node| node.key.as_deref() == Some(&remove_key))
            .expect("scrolled fourth filter Remove button")
            .rect;
        let x = remove[0] + remove[2] / 2.0;
        let y = remove[1] + remove[3] / 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);

        assert_eq!(rt.state.filter_editor.rows.len(), 7);
        assert!(
            rt.state.filter_editor.rows.iter().all(|row| row.id != id),
            "removed filter row {id} remains in the model at {size:?}"
        );
    }
}

#[test]
fn visual_qa_inspector_scrolled_capture() {
    use rune::tooling::{headless, Args};
    let dir = crate::visual_qa_workspace::capture_dir().join("flow-review");
    std::fs::create_dir_all(&dir).unwrap();
    for (w, h) in [(900u32, 620u32), (1280, 800)] {
        // Inside the payload JSON viewport at both sizes, clear of the titlebar inset.
        let (x, y) = (w as f32 - 180.0, 300.0);
        let script = dir.join(format!("inspector-scroll-{w}x{h}.script.json"));
        std::fs::write(
            &script,
            format!(
                r#"{{"events":[{{"t":0.2,"type":"move","x":{x},"y":{y}}},{{"t":0.3,"type":"wheel","x":{x},"y":{y},"dy":-1600}},{{"t":0.5,"type":"wheel","x":{x},"y":{y},"dy":-1600}}]}}"#
            ),
        )
        .unwrap();
        let png = dir.join(format!("table-inspector-scrolled-{w}x{h}.png"));
        let tree = dir.join(format!("table-inspector-scrolled-{w}x{h}.tree.txt"));
        headless(
            App::new(AppSpec::new(
                "Synthetic full-window Browse review",
                (w as f32, h as f32),
                scrolled_inspector,
                view,
            ))
            .windowless(),
            Args::parse_from(vec![
                "--snap".into(),
                png.to_string_lossy().into_owned(),
                "--tree".into(),
                tree.to_string_lossy().into_owned(),
                "--script".into(),
                script.to_string_lossy().into_owned(),
                "--at".into(),
                "0.8".into(),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
            ]),
        );
        let bytes = std::fs::read(&png).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let tree: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&tree).unwrap()).unwrap();
        let rect = |key: &str| {
            tree["elements"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["key"].as_str() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .clone()
        };
        let fields = rect("row-inspector-fields")["rect"].clone();
        let first = rect("row-inspector-field-0")["rect"].clone();
        assert!(
            first[1].as_f64().unwrap() < fields[1].as_f64().unwrap(),
            "the wheel over a value must scroll the panel: field {first} in {fields}"
        );
    }
}

#[test]
fn access_mode_badge_stays_visible_in_the_breadcrumb_at_900() {
    for (label, state) in [("read-only", table()), ("read-write", read_write())] {
        let mut rt = rune::Runtime::new(state, view, (900.0, 620.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let badge = rt
            .elements()
            .into_iter()
            .find(|node| node.key.as_deref() == Some("access-mode-badge"))
            .unwrap_or_else(|| panic!("{label}: breadcrumb access badge is mounted"));
        assert!(
            badge.visible[2] > 0.0 && badge.visible[3] > 0.0,
            "{label}: badge is clipped: {badge:?}"
        );
        assert!(
            badge.rect[0] >= 0.0 && badge.rect[0] + badge.rect[2] <= 900.0 + 1.0,
            "{label}: badge lies outside the compact window: {:?}",
            badge.rect
        );
    }
}

#[test]
fn read_write_hairline_is_present_only_for_read_write() {
    let hairline = |state: State| {
        let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|node| node.key.as_deref() == Some("access-mode-hairline"))
    };
    assert!(
        hairline(read_write()).is_some(),
        "read-write must show the safety hairline"
    );
    assert!(
        hairline(table()).is_none(),
        "read-only must not show the warning hairline"
    );
}

#[test]
fn visual_qa_browse_capture() {
    use rune::tooling::{headless, Args};
    let dir = crate::visual_qa_workspace::capture_dir().join("flow-review");
    std::fs::create_dir_all(&dir).unwrap();
    for (slug, init) in [
        ("table-browse", table as fn() -> State),
        ("table-browse-read-write", read_write),
        ("table-inspector", inspector),
        ("table-inspector-large-json", large_json),
        ("table-header-menu", header),
        ("table-cell-menu", cell),
        ("table-actions-menu", actions_menu),
        ("table-auto-refresh-menu", auto_refresh_menu),
        ("sidebar-pinned", sidebar_pinned),
        ("table-search-empty", search_empty),
        ("table-find", find),
        ("table-disconnected", disconnected),
        ("table-failed", failed),
        ("table-slow-filters", slow_filters),
        ("table-multiple-filters", applied_filters),
        ("table-sorted-on-page", sorted),
        ("table-later-page", later_page),
        ("table-loading-page", loading_page),
        // Appended last: capture state builds a process-wide filter-row id
        // counter, so inserting a state earlier would renumber other captures.
        ("table-filtered-empty", filtered_empty),
        ("no-table-selected", no_table_selected),
        ("table-null-empty", null_empty),
        ("table-null-empty-editor", null_empty_editor),
    ] {
        for (w, h) in [(900, 620), (1280, 800)] {
            let png = dir.join(format!("{slug}-{w}x{h}.png"));
            let tree = dir.join(format!("{slug}-{w}x{h}.tree.txt"));
            headless(
                App::new(AppSpec::new(
                    "Synthetic full-window Browse review",
                    (w as f32, h as f32),
                    init,
                    view,
                ))
                .windowless(),
                Args::parse_from(vec![
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                    "--at".into(),
                    "0.5".into(),
                ]),
            );
            let bytes = std::fs::read(&png).unwrap();
            assert!(bytes.len() > 24);
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), w);
            assert_eq!(u32::from_be_bytes(bytes[20..24].try_into().unwrap()), h);
            let t = std::fs::read_to_string(tree).unwrap();
            assert!(t.contains("table-search"));
            if slug == "table-header-menu" {
                assert!(t.contains("Copy Column Name"));
            }
            if slug == "table-cell-menu" {
                assert!(t.contains("Copy as filter clause"));
            }
            if slug == "table-later-page" {
                // The status bar shows the range with an honest total marker,
                // never a duplicated "Rows 26–37 loaded" sentence.
                assert!(t.contains("26–37"), "missing the loaded row range");
                assert!(!t.contains("Rows 26–37 loaded"));
                assert!(!t.contains("of ~0"));
            }
            if slug == "table-loading-page" {
                assert!(t.contains("Loading…"), "loading state must be explicit");
                assert!(!t.contains("Loading page"), "old duplicated status is gone");
                assert!(!t.contains("of ~0"));
            }
        }
    }
}

#[test]
fn full_window_header_menu_remains_clickable_above_browse_footer() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut rt = rune::Runtime::new(header(), crate::view, size, rune::Env::new(true, 1.0));
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        let action = rt
            .elements()
            .into_iter()
            .find(|node| {
                node.label.as_deref() == Some("Copy Column Name") && node.role == "menuitem"
            })
            .expect("header copy action");
        assert!(action.visible[2] > 0.0 && action.visible[3] > 0.0);
        let x = action.rect[0] + action.rect[2] / 2.0;
        let y = action.rect[1] + action.rect[3] / 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("event")
        );
        assert!(!rt.elements().iter().any(|node| node.label.as_deref()
            == Some("Copy Column Name")
            && node.role == "menuitem"));
    }
}

#[test]
fn full_window_cell_menu_copy_value_is_reachable_by_wheel() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut rt = rune::Runtime::new(cell(), crate::view, size, rune::Env::new(true, 1.0));
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);

        let selection_before = rt.state.grid.selected_row_indices();
        assert_eq!(rt.state.grid.raw_cell_value(0, 1), Some("invoice.created"));

        let menu = rt
            .elements()
            .into_iter()
            .find(|node| node.key.as_deref() == Some("grid-cell-menu-scroll-area"))
            .expect("cell context menu scroll area");
        let wheel_point = (
            menu.rect[0] + menu.rect[2] / 2.0,
            menu.rect[1] + menu.rect[3] - 12.0,
        );

        let copy_value = |rt: &rune::Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|node| node.role == "menuitem" && node.label.as_deref() == Some("Copy value"))
                .expect("Copy value menu item")
        };
        for _ in 0..40 {
            let item = copy_value(&rt);
            if item.visible[2] + 1.0 >= item.rect[2] && item.visible[3] + 1.0 >= item.rect[3] {
                break;
            }
            rt.wheel(wheel_point.0, wheel_point.1, -80.0);
            rt.frame(0.1);
        }

        let item = copy_value(&rt);
        assert!(
            item.visible[2] + 1.0 >= item.rect[2] && item.visible[3] + 1.0 >= item.rect[3],
            "Copy value remains clipped at {size:?}: {item:?}"
        );
        assert!(
            item.rect[0] >= menu.rect[0] - 1.0
                && item.rect[0] + item.rect[2] <= menu.rect[0] + menu.rect[2] + 1.0,
            "Copy value lies outside the menu at {size:?}: {item:?}"
        );

        let x = item.rect[0] + item.rect[2] / 2.0;
        let y = item.rect[1] + item.rect[3] / 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);

        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("invoice.created")
        );
        assert_eq!(rt.state.grid.selected_row_indices(), selection_before);
        assert!(!rt
            .elements()
            .iter()
            .any(|node| node.key.as_deref() == Some("grid-cell-menu-scroll-area")));
    }
}

#[test]
fn loading_indicator_is_visible_without_scrolling_the_compact_toolbar() {
    for (w, h) in [(900.0, 620.0), (1280.0, 800.0)] {
        let mut state = table();
        state.table = Some("very_long_table_name_that_must_not_hide_the_loading_status".into());
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        // A filter apply uses the thin loader directly under the filter rows,
        // not a whole-page loading treatment.
        state.browse.filter_loading = true;
        state.loading = false;
        let mut rt = rune::Runtime::new(state, view, (w, h), rune::Env::new(true, 1.0));
        rt.frame(0.1);
        let elements = rt.elements();
        let progress = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("filter-loading-progress"))
            .expect("visible filter loading progress");
        assert!(progress.rect[0] >= 0.0 && progress.rect[0] + progress.rect[2] <= w);
        assert!(progress.rect[1] >= 0.0 && progress.rect[1] + progress.rect[3] <= h);
        assert!(progress.visible[2] + 1.0 >= progress.rect[2]);
        assert!(progress.visible[3] + 1.0 >= progress.rect[3]);
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("filter-loading-cancel")),
            "the filter loader must be cancellable"
        );
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-loading-indicator")),
            "a filter apply must not show the whole-page loader"
        );
        assert!(rt.state.browse.filter_loading);
    }
}
