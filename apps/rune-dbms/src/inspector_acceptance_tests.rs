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
