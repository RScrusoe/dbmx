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
    // Hover-only field actions reveal on the next frame; click what is now visible.
    rt.frame(1.0 / 60.0);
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
    state
}

fn element(rt: &rune::Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing mounted element {key}"))
}

/// Labels of the Raw | JSON segmented control for one field, in order.
fn mode_labels(rt: &rune::Runtime<State>, column: usize) -> Vec<String> {
    let field = format!("row-inspector-field-{column}");
    let mut segments = rt
        .elements()
        .into_iter()
        .filter(|e| {
            !e.exiting
                && e.path.contains(&field)
                && matches!(e.key.as_deref(), Some("segment0") | Some("segment1"))
        })
        .map(|e| (e.key.unwrap_or_default(), e.label.unwrap_or_default()))
        .collect::<Vec<_>>();
    segments.sort();
    segments.into_iter().map(|(_, label)| label).collect()
}

fn pick_mode(rt: &mut rune::Runtime<State>, column: usize, label: &str) {
    let field = format!("row-inspector-field-{column}");
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.path.contains(&field) && e.label.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing {label} segment in {field}"))
        .rect;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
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
fn mounted_pointer_drag_selects_formatted_json_value() {
    let mut state = resolved_fixture();
    state.inspector.as_mut().unwrap().cells[4].refresh_caches();
    let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    let rect = rect_of(&rt, "row-inspector-json-text-4");
    rt.pointer_move(rect[0] + 2.0, rect[1] + 2.0);
    rt.pointer_down(rect[0] + 2.0, rect[1] + 2.0);
    rt.pointer_move(rect[0] + rect[2] - 2.0, rect[1] + rect[3] - 2.0);
    rt.pointer_up(rect[0] + rect[2] - 2.0, rect[1] + rect[3] - 2.0);
    rt.frame(1.0 / 60.0);
    let selected = rt.selected_text().unwrap_or_default();
    assert!(
        selected.contains('a') && selected.contains('1'),
        "drag did not select formatted JSON text: {selected:?}"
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
fn formatted_json_is_presentation_only_and_keeps_the_raw_copy_source() {
    let mut state = resolved_fixture();
    state.inspector.as_mut().unwrap().cells[4].refresh_caches();
    let raw = state.inspector.as_ref().unwrap().cells[4].value.clone();
    let kit = rune_kit::Kit::neutral(true);
    let (pretty, spans) =
        grid::inspector::json::formatted_json(raw.as_deref().unwrap(), &kit).expect("formatted");
    assert!(pretty.contains('\n'));
    assert!(!spans.is_empty());
    assert_eq!(
        state.inspector.as_ref().unwrap().cells[4].value,
        raw,
        "formatting must never mutate the canonical copy source"
    );
    assert_eq!(
        inspector_field_copy_value(state.inspector.as_ref().unwrap().cells.get(4).unwrap()),
        raw.as_deref().map(|raw| canonicalize_copy_value(raw))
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
                // The Raw | JSON mode control legitimately reads "JSON"; it is
                // a format switch, not a data-type chip.
                e.path.contains("row-inspector-tree-toggle-")
                    || !e.path.contains("row-inspector-field-")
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
    assert_eq!(mode_labels(&rt, 4), ["Raw", "JSON"]);
    assert_eq!(
        element(&rt, "row-inspector-tree-toggle-2-4")
            .label
            .as_deref(),
        Some("Value format"),
        "the segmented control names what it chooses"
    );
    pick_mode(&mut rt, 4, "Raw");
    assert!(rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("row-inspector-value-4")));
    pick_mode(&mut rt, 4, "JSON");
    assert!(rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("row-inspector-json-text-4")));
    assert!(
        rt.elements().iter().all(|e| {
            !e.path.contains("row-inspector-field-")
                || !matches!(e.label.as_deref(), Some("Tree") | Some("Text"))
        }),
        "no third mode label may appear in the inspector"
    );
}

#[test]
fn mounted_formatted_json_is_multiline_selectable_and_keeps_syntax_spans() {
    let mut rt = rune::Runtime::new(
        json_string_fixture(),
        view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let body = element(&rt, "row-inspector-json-text-4");
    let shown = body.text.clone().unwrap_or_default();
    for token in ["\"name\"", "\"US\"", "7", "null", "\"nested\""] {
        assert!(
            shown.contains(token),
            "formatted JSON must show {token}: {shown}"
        );
    }
    assert!(shown.contains('\n'), "formatted JSON is pretty-printed");
    assert!(!rt.elements().iter().any(|e| e
        .key
        .as_deref()
        .is_some_and(|k| k.starts_with("row-inspector-json-node-"))));
    let rect = body.rect;
    rt.pointer_move(rect[0] + 2.0, rect[1] + 2.0);
    rt.pointer_down(rect[0] + 2.0, rect[1] + 2.0);
    rt.pointer_move(rect[0] + rect[2] - 2.0, rect[1] + rect[3] - 2.0);
    rt.pointer_up(rect[0] + rect[2] - 2.0, rect[1] + rect[3] - 2.0);
    rt.frame(1.0 / 60.0);
    let selected = rt.selected_text().unwrap_or_default();
    assert!(
        selected.contains("name") && selected.contains("US"),
        "a drag must span the formatted JSON: {selected:?}"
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
    let json_mounted = |rt: &rune::Runtime<State>| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-inspector-json-text-4") && !e.exiting)
    };

    assert_eq!(mode_labels(&rt, 4), ["Raw", "JSON"]);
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
    assert!(json_mounted(&rt));

    pick_mode(&mut rt, 4, "Raw");
    assert!(rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("row-inspector-value-4")));
    assert!(!json_mounted(&rt));

    pick_mode(&mut rt, 4, "JSON");
    let body = element(&rt, "row-inspector-json-text-4").rect;
    rt.pointer_move(body[0] + 2.0, body[1] + 2.0);
    rt.pointer_down(body[0] + 2.0, body[1] + 2.0);
    rt.pointer_move(body[0] + body[2] - 2.0, body[1] + body[3] - 2.0);
    rt.pointer_up(body[0] + body[2] - 2.0, body[1] + body[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.selected_text()
            .as_deref()
            .is_some_and(|s| s.contains("name") && s.contains("US")),
        "a drag must span the formatted JSON keys and values"
    );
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
        copied.contains("name") && copied.contains("US"),
        "Cmd+C must copy the selected formatted JSON: {copied:?}"
    );

    pick_mode(&mut rt, 4, "Raw");
    assert!(!json_mounted(&rt));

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

#[test]
fn keyboard_focus_reveals_field_actions_and_keeps_their_labels() {
    let mut state = State::default();
    fixture_inspector_scene(&mut state);
    let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    let resting = rt
        .elements()
        .into_iter()
        .find_map(|e| e.key.filter(|k| k.starts_with("row-inspector-copy-")))
        .expect("copy action mounted");
    assert!(
        element(&rt, &resting).opacity >= 0.3,
        "a resting action stays faintly visible so it is never hidden"
    );
    // The field row is the Tab stop; its pointer-only actions reveal with it.
    let mut field_path = None;
    for _ in 0..400 {
        rt.key(rune::KeyEvent {
            key: rune::Key::Tab,
            mods: rune::Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        if let Some(field) = rt.elements().into_iter().find(|e| {
            e.focused
                && e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("row-inspector-field-"))
        }) {
            field_path = Some(field.path);
            break;
        }
    }
    let field_path = field_path.expect("Tab must reach a field row");
    let action = rt
        .elements()
        .into_iter()
        .find(|e| {
            !e.exiting
                && e.path.starts_with(&field_path)
                && e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("row-inspector-copy-"))
        })
        .expect("the focused field's copy action is mounted");
    assert_eq!(
        action.opacity, 1.0,
        "keyboard focus on the field reveals its actions"
    );
    let tree = rt.accessibility_json().to_string();
    assert!(
        tree.contains("Copy value"),
        "the a11y tree keeps the action's label"
    );
}
