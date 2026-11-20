use super::*;

fn resolved_fixture() -> State {
    let mut state = State::default();
    fixture_inspector_scene(&mut state);
    inspector_dispatch::poll(&mut state);
    let cell = &mut state.inspector.as_mut().unwrap().cells[4];
    cell.value = Some(" {\"b\": 2, \"a\": 1} ".into());
    cell.rendered_value = cell.value.clone();
    cell.truncated = false;
    state.inspector_filter = TextEdit::new("payload");
    state
}

fn click(rt: &mut rune::Runtime<State>, key: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap()
        .rect;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn mounted_resolved_add_captures_raw_value_and_rejects_stale_row() {
    for stale in [false, true] {
        let mut state = resolved_fixture();
        let preview = state.grid.raw_cell_value(2, 4).map(str::to_owned);
        if stale {
            state.inspector.as_mut().unwrap().row_identity = "stale-row".into();
        }
        let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
        click(&mut rt, "row-inspector-capture-2-4");
        if stale {
            assert!(rt.state.scratchpad.is_empty());
        } else {
            let entry = &rt.state.scratchpad.entries()[0];
            assert_eq!(entry.value, " {\"b\": 2, \"a\": 1} ");
            assert!(!entry.is_null_value);
        }
        assert_eq!(rt.state.grid.raw_cell_value(2, 4), preview.as_deref());
        assert!(rt.state.grid.cell_is_truncated(2, 4));
    }
}

fn tree_test_view(s: &State, cx: &mut Cx<State>) -> El {
    let kit = app_kit(s, cx.system_dark());
    col()
        .key("tree-test-root")
        .w(600.0)
        .h(240.0)
        .child(grid::inspector::json::virtualized_json_tree(s, 4, &kit))
}

fn select_test_view(s: &State, cx: &mut Cx<State>) -> El {
    let kit = app_kit(s, cx.system_dark());
    col()
        .key("select-test-root")
        .child(grid::inspector::select_text_button(2, 4, &kit))
}

#[test]
fn select_text_button_copies_exact_canonical_bytes_for_json_and_plain_fields() {
    let mut state = resolved_fixture();
    let clipboard = rune::clipboard::memory();
    let mut runtime = rune::Runtime::new(
        state,
        select_test_view,
        (900.0, 620.0),
        rune::Env::new(true, 1.0),
    );
    runtime.use_clipboard(&clipboard);
    click(&mut runtime, "row-inspector-select-text-2-4");
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("{\"b\":2,\"a\":1}")
    );

    let mut plain = resolved_fixture();
    plain.inspector.as_mut().unwrap().cells[4].value = Some("plain   text".into());
    let plain_clipboard = rune::clipboard::memory();
    let mut runtime = rune::Runtime::new(
        plain,
        select_test_view,
        (900.0, 620.0),
        rune::Env::new(true, 1.0),
    );
    runtime.use_clipboard(&plain_clipboard);
    click(&mut runtime, "row-inspector-select-text-2-4");
    assert_eq!(
        plain_clipboard.text().as_deref().map(String::as_str),
        Some("plain   text")
    );
}

#[test]
fn virtualized_tree_preserves_previous_node_keys_labels_and_values() {
    let mut state = resolved_fixture();
    state.inspector.as_mut().unwrap().cells[4].refresh_caches();
    let raw = state.inspector.as_ref().unwrap().cells[4].value.clone();
    inspector_dispatch::sync_json_trees(&mut state);
    let model = state
        .inspector_values
        .json_trees
        .get(&4)
        .expect("resolved JSON cell has a tree model");

    assert_eq!(model.visible_len(), 3);
    assert_eq!(model.visible_id(0), Some("row-inspector-json-node-$"));
    assert_eq!(model.visible_id(1), Some("row-inspector-json-node-$/a"));
    assert_eq!(model.visible_id(2), Some("row-inspector-json-node-$/b"));
    let (node, row_state) = model.row(1).unwrap();
    assert_eq!(node.label, "a");
    assert_eq!(node.leaf_value, "1");
    assert_eq!(row_state.depth, 1);

    // Building and reading the tree is presentation only: the canonical copy source
    // (the raw cell string) is unchanged and still canonicalizes identically.
    assert_eq!(state.inspector_values.json_trees.len(), 1);
    assert_eq!(
        state.inspector.as_ref().unwrap().cells[4].value,
        raw,
        "the tree must never mutate the canonical copy source"
    );
    assert_eq!(
        inspector_field_copy_value(state.inspector.as_ref().unwrap().cells.get(4).unwrap()),
        raw.as_deref().map(|raw| canonicalize_copy_value(raw))
    );
}

#[test]
fn virtualized_tree_filter_and_close_resets_row_scoped_model() {
    let mut state = resolved_fixture();
    inspector_dispatch::poll(&mut state);
    assert!(state.inspector_values.json_trees.contains_key(&4));

    state.inspector_filter = TextEdit::new("absent");
    inspector_dispatch::poll(&mut state);
    assert!(
        state.inspector_values.json_trees.contains_key(&4),
        "the column filter must not disturb the JSON tree model"
    );

    state.inspector = None;
    inspector_dispatch::poll(&mut state);
    assert!(
        state.inspector_values.json_trees.is_empty(),
        "closing the inspector must drop its row-scoped tree models"
    );
}

#[test]
fn mounted_huge_json_tree_only_builds_rows_inside_the_viewport() {
    let mut state = resolved_fixture();
    let cell = &mut state.inspector.as_mut().unwrap().cells[4];
    let members = (0..5_000)
        .map(|i| format!("\"k{i}\":{i}"))
        .collect::<Vec<_>>()
        .join(",");
    cell.value = Some(format!("{{{members}}}"));
    cell.rendered_value = cell.value.clone();
    cell.refresh_caches();
    inspector_dispatch::sync_json_trees(&mut state);
    assert_eq!(
        state.inspector_values.json_trees.get(&4).unwrap().len(),
        1_000
    );

    let mut runtime = rune::Runtime::new(
        state,
        tree_test_view,
        (600.0, 240.0),
        rune::Env::new(true, 1.0),
    );
    runtime.frame(0.0);
    let mounted = runtime
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("row-inspector-json-node-"))
        })
        .count();
    assert!(mounted > 0, "at least one JSON row must be mounted");
    assert!(
        mounted < 200,
        "only viewport rows may mount, got {mounted} for 1000 nodes"
    );
}

#[test]
fn mounted_inspector_divider_drag_changes_and_clamps_width() {
    let mut rt = rune::Runtime::new(
        resolved_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let rect = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("row-inspector-divider"))
        .unwrap()
        .rect;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    let original = inspector_width(rt.state.inspector_width);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x - 100.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inspector_width, (original + 100.0).min(520.0));
    rt.pointer_move(x - 1000.0, y);
    rt.pointer_up(x - 1000.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inspector_width, 520.0);
}
