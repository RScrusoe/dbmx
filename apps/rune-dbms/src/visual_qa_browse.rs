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
fn filters() -> State {
    let mut s = table();
    for _ in 0..3 {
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

#[test]
fn fourth_filter_and_remove_are_reachable_by_wheel_in_full_window() {
    for size in [(900.0, 620.0), (1280.0, 800.0)] {
        let state = filters();
        let id = state.filter_editor.rows[3].id;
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
        for key in [&row_key, &remove_key] {
            let node = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap();
            assert!(
                node.visible[2] + 1.0 >= node.rect[2] && node.visible[3] + 1.0 >= node.rect[3],
                "{key} clipped at {size:?}: {node:?}"
            );
            assert!(
                node.rect[1] >= viewport[1] - 1.0
                    && node.rect[1] + node.rect[3] <= viewport[1] + viewport[3] + 1.0
            );
        }
        let after = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&row_key))
            .unwrap()
            .rect;
        assert!(
            after[1] < before[1],
            "filter row did not scroll at {size:?}"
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
                assert!(t.contains("Rows 26–37"));
            }
            if slug == "table-loading-page" {
                assert!(t.contains("Loading page"));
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
