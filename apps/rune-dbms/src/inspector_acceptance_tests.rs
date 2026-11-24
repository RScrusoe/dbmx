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

fn plain_value_fixture() -> State {
    let mut state = resolved_fixture();
    let cell = &mut state.inspector.as_mut().unwrap().cells[4];
    cell.value = Some("plain   text".into());
    cell.rendered_value = cell.value.clone();
    cell.truncated = false;
    cell.refresh_caches();
    state
}

fn json_string_fixture() -> State {
    let mut state = resolved_fixture();
    let cell = &mut state.inspector.as_mut().unwrap().cells[4];
    cell.value =
        Some(r#"{"name":"US","count":7,"missing":null,"flag":true,"nested":{"k":"v"}}"#.into());
    cell.rendered_value = None;
    cell.truncated = false;
    cell.refresh_caches();
    inspector_dispatch::sync_json_trees(&mut state);
    state
}

fn element(rt: &rune::Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing mounted element {key}"))
}

fn toggle_label(rt: &rune::Runtime<State>) -> Option<String> {
    let toggle = rt.elements().into_iter().find(|e| {
        e.key
            .as_deref()
            .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
    })?;
    toggle.label
}

fn rect_of(rt: &rune::Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap()
        .rect
}

#[test]
fn mounted_inspector_has_no_select_text_button() {
    let mut rt = rune::Runtime::new(
        resolved_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.elements().iter().all(|e| !e
            .key
            .as_deref()
            .is_some_and(|key| key.starts_with("row-inspector-select-text-"))),
        "the select-text button must be gone; value text is drag-selectable"
    );
}

#[test]
fn mounted_inspector_field_label_is_readable_at_narrow_width() {
    let mut rt = rune::Runtime::new(
        resolved_fixture(),
        view,
        (900.0, 620.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let label = rect_of(&rt, "row-inspector-column-name-4");
    assert!(label[2] >= 120.0, "column name collapsed: {label:?}");
    assert!(
        label[3] <= 48.0,
        "column name wrapped to too many lines: {label:?}"
    );
    for key in ["row-inspector-capture-2-4", "row-inspector-copy-2-4"] {
        let rect = rect_of(&rt, key);
        assert!(
            rect[2] > 0.0 && rect[3] > 0.0,
            "{key} unreachable: {rect:?}"
        );
    }
}

#[test]
fn mounted_pointer_drag_selects_json_tree_value() {
    let mut state = resolved_fixture();
    state.inspector.as_mut().unwrap().cells[4].refresh_caches();
    inspector_dispatch::sync_json_trees(&mut state);
    let mut rt = rune::Runtime::new(
        state,
        tree_test_view,
        (600.0, 240.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..20 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let rect = rect_of(&rt, "row-inspector-json-node-$/a");
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_down(rect[0] + 16.0, y);
    rt.pointer_move(rect[0] + rect[2] - 2.0, y);
    rt.pointer_up(rect[0] + rect[2] - 2.0, y);
    rt.frame(0.0);
    let selected = rt.selected_text().unwrap_or_default();
    assert!(
        selected.contains('a') || selected.contains('1'),
        "drag did not select tree value text: {selected:?}"
    );
}

#[test]
fn mounted_pointer_drag_selects_raw_inspector_value() {
    let mut rt = rune::Runtime::new(
        plain_value_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let rect = rect_of(&rt, "row-inspector-value-text-4");
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_down(rect[0] + 2.0, y);
    rt.pointer_move(rect[0] + rect[2] - 2.0, y);
    rt.pointer_up(rect[0] + rect[2] - 2.0, y);
    rt.frame(0.0);
    let selected = rt.selected_text().unwrap_or_default();
    assert!(
        selected.contains("plain"),
        "drag did not select value text: {selected:?}"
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

#[test]
fn mounted_inspector_header_has_no_visible_data_type_chip() {
    let mut state = json_string_fixture();
    state.inspector_filter = TextEdit::new("");
    let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    let elements = rt.elements();
    for column in 0..5 {
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some(format!("row-inspector-type-{column}").as_str())),
            "data type chip must not mount for column {column}"
        );
    }
    for data_type in ["BIGINT", "VARCHAR(128)", "VARCHAR(24)", "DATETIME", "JSON"] {
        assert!(
            elements.iter().all(|e| {
                !e.path.contains("row-inspector-field-")
                    || (e.text.as_deref() != Some(data_type)
                        && e.label.as_deref() != Some(data_type))
            }),
            "visible data type text {data_type} still appears in the inspector header"
        );
    }
}

#[test]
fn mounted_mode_control_requires_a_json_parsable_string() {
    for (fixture, expected) in [
        (json_string_fixture() as State, true),
        (plain_value_fixture(), false),
        {
            let mut numeric = resolved_fixture();
            let cell = &mut numeric.inspector.as_mut().unwrap().cells[4];
            cell.data_type = "BIGINT".into();
            cell.value = Some("42".into());
            cell.rendered_value = cell.value.clone();
            cell.refresh_caches();
            (numeric, false)
        },
        {
            let mut null = resolved_fixture();
            let cell = &mut null.inspector.as_mut().unwrap().cells[4];
            cell.value = None;
            cell.rendered_value = None;
            cell.refresh_caches();
            (null, false)
        },
    ] {
        let mut rt = rune::Runtime::new(fixture, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let has_toggle = rt.elements().iter().any(|e| {
            e.key
                .as_deref()
                .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
        });
        assert_eq!(has_toggle, expected, "wrong mode-control visibility");
    }
}

#[test]
fn mounted_mode_control_has_exactly_two_states_raw_and_json() {
    let mut rt = rune::Runtime::new(
        json_string_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let modes = |rt: &rune::Runtime<State>| {
        rt.elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
            })
            .map(|e| e.label.clone().unwrap_or_default())
            .collect::<Vec<_>>()
    };
    assert_eq!(modes(&rt), ["Raw"]);
    assert_eq!(
        element(&rt, "row-inspector-tree-toggle-2-4")
            .help
            .as_deref(),
        Some("Switch between the raw value and the JSON view")
    );
    click(&mut rt, "row-inspector-tree-toggle-2-4");
    assert_eq!(modes(&rt), ["JSON"]);
    click(&mut rt, "row-inspector-tree-toggle-2-4");
    assert_eq!(modes(&rt), ["Raw"]);
    assert!(
        rt.elements().iter().all(|e| {
            !e.path.contains("row-inspector-field-")
                || !matches!(e.label.as_deref(), Some("Tree") | Some("Text"))
        }),
        "no third mode label may appear in the inspector"
    );
}

#[test]
fn mounted_json_tree_rows_have_muted_keys_syntax_colours_and_grouped_selection() {
    let mut rt = rune::Runtime::new(
        json_string_fixture(),
        tree_test_view,
        (600.0, 240.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let kit = app_kit(&rt.state, true);
    let elements = rt.elements();
    let color = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .text_color
    };
    let shown = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .text
            .clone()
    };

    assert_eq!(
        shown("row-inspector-json-node-$/name-key").as_deref(),
        Some("name")
    );
    assert_eq!(
        shown("row-inspector-json-node-$/name-value").as_deref(),
        Some("\"US\"")
    );
    assert_eq!(
        shown("row-inspector-json-node-$/count-value").as_deref(),
        Some("7")
    );
    assert_eq!(
        shown("row-inspector-json-node-$/missing-value").as_deref(),
        Some("null")
    );
    assert_eq!(
        shown("row-inspector-json-node-$/nested-value").as_deref(),
        Some("{1}")
    );
    assert_eq!(
        shown("row-inspector-json-node-$-disclosure").as_deref(),
        Some("⊟")
    );

    assert_eq!(
        color("row-inspector-json-node-$/name-key"),
        Some(kit.c.text_muted)
    );
    assert_eq!(
        color("row-inspector-json-node-$/name-value"),
        Some(kit.c.success.fg)
    );
    assert_eq!(
        color("row-inspector-json-node-$/count-value"),
        Some(kit.c.warning.fg)
    );
    assert_eq!(
        color("row-inspector-json-node-$/missing-value"),
        Some(kit.c.danger.fg)
    );
    assert_eq!(
        color("row-inspector-json-node-$/nested-value"),
        Some(kit.c.text_base)
    );

    click(&mut rt, "row-inspector-json-node-$/nested-disclosure");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("row-inspector-json-node-$/nested/k") && !e.exiting
        }),
        "collapsing a path must hide its children"
    );
    click(&mut rt, "row-inspector-json-node-$/nested-disclosure");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("row-inspector-json-node-$/nested/k") && !e.exiting
        }),
        "expanding a path must restore its children"
    );

    let a = element(&rt, "row-inspector-json-node-$/name-key").rect;
    let v = element(&rt, "row-inspector-json-node-$/name-value").rect;
    rt.pointer_move(a[0] + 1.0, a[1] + a[3] / 2.0);
    rt.pointer_down(a[0] + 1.0, a[1] + a[3] / 2.0);
    rt.pointer_move(v[0] + v[2] - 4.0, a[1] + a[3] / 2.0);
    rt.pointer_up(v[0] + v[2] - 4.0, a[1] + a[3] / 2.0);
    rt.frame(1.0 / 60.0);
    let selected = rt.selected_text().unwrap_or_default();
    assert!(
        selected.contains("name") && selected.contains("US"),
        "key and value must be one selectable group: {selected:?}"
    );
    let b = element(&rt, "row-inspector-json-node-$/count-value").rect;
    let c = element(&rt, "row-inspector-json-node-$/flag-value").rect;
    rt.pointer_move(b[0] + 1.0, b[1] + b[3] / 2.0);
    rt.pointer_down(b[0] + 1.0, b[1] + b[3] / 2.0);
    rt.pointer_move(c[0] + 1.0, c[1] + c[3] / 2.0);
    rt.pointer_up(c[0] + 1.0, c[1] + c[3] / 2.0);
    rt.frame(1.0 / 60.0);
    let across_lines = rt.selected_text().unwrap_or_default();
    assert!(
        across_lines.contains('7') && across_lines.contains("flag"),
        "the tree's outer selection group must span lines: {across_lines:?}"
    );
}

#[test]
fn mounted_inspector_two_mode_json_flow_keeps_selectable_copy_and_no_type_chip() {
    let mut rt = rune::Runtime::new(
        json_string_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);
    let tree_mounted = |rt: &rune::Runtime<State>| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-inspector-json-tree-4") && !e.exiting)
    };

    assert_eq!(toggle_label(&rt).as_deref(), Some("Raw"));
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|e| {
                !e.exiting
                    && e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
            })
            .count(),
        1
    );
    assert!(tree_mounted(&rt));

    click(&mut rt, "row-inspector-tree-toggle-2-4");
    assert_eq!(toggle_label(&rt).as_deref(), Some("JSON"));
    assert!(rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("row-inspector-value-4")));
    assert!(!tree_mounted(&rt));

    click(&mut rt, "row-inspector-tree-toggle-2-4");
    assert_eq!(toggle_label(&rt).as_deref(), Some("Raw"));
    let key_rect = element(&rt, "row-inspector-json-node-$/name-key").rect;
    let value_rect = element(&rt, "row-inspector-json-node-$/name-value").rect;
    rt.pointer_move(key_rect[0] + 1.0, key_rect[1] + key_rect[3] / 2.0);
    rt.pointer_down(key_rect[0] + 1.0, key_rect[1] + key_rect[3] / 2.0);
    rt.pointer_move(
        value_rect[0] + value_rect[2] - 4.0,
        key_rect[1] + key_rect[3] / 2.0,
    );
    rt.pointer_up(
        value_rect[0] + value_rect[2] - 4.0,
        key_rect[1] + key_rect[3] / 2.0,
    );
    rt.frame(1.0 / 60.0);
    assert!(
        rt.selected_text()
            .as_deref()
            .is_some_and(|s| s.contains("name") && s.contains("US")),
        "a drag must span the muted key and the coloured value"
    );
    let first = element(&rt, "row-inspector-json-node-$/count-value").rect;
    let second = element(&rt, "row-inspector-json-node-$/flag-value").rect;
    rt.pointer_move(first[0] + 1.0, first[1] + first[3] / 2.0);
    rt.pointer_down(first[0] + 1.0, first[1] + first[3] / 2.0);
    rt.pointer_move(second[0] + 1.0, second[1] + second[3] / 2.0);
    rt.pointer_up(second[0] + 1.0, second[1] + second[3] / 2.0);
    rt.frame(1.0 / 60.0);
    rt.key(rune::KeyEvent {
        key: rune::Key::Command('c'),
        mods: rune::Mods {
            cmd: true,
            ..rune::Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let copied = clipboard
        .text()
        .map(|text| text.to_string())
        .unwrap_or_default();
    assert!(
        copied.contains('7') && copied.contains("flag"),
        "Cmd+C must copy the joined tree selection: {copied:?}"
    );

    click(&mut rt, "row-inspector-tree-toggle-2-4");
    assert_eq!(toggle_label(&rt).as_deref(), Some("JSON"));
    assert!(!tree_mounted(&rt));

    rt.update(|s, _| {
        s.inspector_filter = TextEdit::new("");
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().all(|e| !e
        .key
        .as_deref()
        .is_some_and(|key| key.starts_with("row-inspector-type-"))));
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|e| {
                !e.exiting
                    && e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
            })
            .count(),
        1,
        "only the JSON-parsable string field gets a mode control"
    );

    rt.update(|s, _| {
        let cell = &mut s.inspector.as_mut().unwrap().cells[4];
        cell.value = Some("plain   text".into());
        cell.rendered_value = cell.value.clone();
        cell.refresh_caches();
        inspector_dispatch::sync_json_trees(s);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|e| {
                !e.exiting
                    && e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("row-inspector-tree-toggle-"))
            })
            .count(),
        0,
        "a non-JSON field must have no mode control"
    );
    assert!(rt.elements().iter().all(|e| !e
        .key
        .as_deref()
        .is_some_and(|key| key.starts_with("row-inspector-type-"))));
}
