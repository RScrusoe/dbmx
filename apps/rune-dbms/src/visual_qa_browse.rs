use super::*;

fn table() -> State {
    let mut s = State::default();
    fixture_grid_scene(&mut s);
    s
}
fn inspector() -> State {
    let mut s = table();
    s.inspector = grid::inspector::inspect_row(&s.grid, 0);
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
    for _ in 0..7 {
        s.filter_editor.add_row(&s.grid.column_metadata());
    }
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
fn visual_qa_browse_capture() {
    use rune::tooling::{headless, Args};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("visual-qa/flow-review");
    std::fs::create_dir_all(&dir).unwrap();
    for (slug, init) in [
        ("table-browse", table as fn() -> State),
        ("table-inspector", inspector),
        ("table-inspector-large-json", large_json),
        ("table-header-menu", header),
        ("table-cell-menu", cell),
        ("table-search-empty", search_empty),
        ("table-find", find),
        ("table-disconnected", disconnected),
        ("table-failed", failed),
        ("table-slow-filters", slow_filters),
        ("table-multiple-filters", filters),
        ("table-sorted-on-page", sorted),
        ("table-later-page", later_page),
        ("table-loading-page", loading_page),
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
