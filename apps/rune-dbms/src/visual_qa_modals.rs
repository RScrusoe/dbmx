use super::*;
use crate::cell_editor::PendingCellUpdate;
use crate::complete_table_export::ExportProgress;
use crate::complete_table_export_host::ExportContext;
use rune::TextEdit;
use std::path::PathBuf;

fn state_cell_editor_plain() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    cell_host::open(&mut state, 0, 1);
    state
}

fn state_cell_editor_large_json() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    cell_host::open(&mut state, 0, 4);
    if let Some(model) = state.cell_editor.as_mut() {
        let tags = (0..180)
            .map(|index| format!("\"synthetic-tag-{index}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let description = "synthetic large JSON value ".repeat(90);
        let json = format!(
            "{{\n  \"id\": 1001,\n  \"event\": \"invoice.created\",\n  \"metadata\": {{\n    \"tags\": [{tags}],\n    \"description\": \"{description}\"\n  }},\n  \"items\": [\n    {{ \"index\": 1, \"value\": \"synthetic\" }},\n    {{ \"index\": 2, \"value\": \"synthetic\" }},\n    {{ \"index\": 3, \"value\": \"synthetic\" }}\n  ]\n}}"
        );
        model.editor = TextEdit::new(json);
        model.is_null = false;
        model.truncated = false;
        model.loading = false;
        model.message = "Synthetic large JSON cell value".into();
    }
    state
}

fn state_cell_editor_default_json() -> State {
    let mut state = state_cell_editor_plain();
    let target = state
        .cell_editor
        .as_ref()
        .and_then(|model| model.target.clone());
    state.cell_editor = Some(cell_editor_view::CellEditorModel::new(
        target,
        cell_editor::CellValue::Text(r#"{"event":"invoice.created","items":[1,true,null],"metadata":{"source":"synthetic"}}"#.into()),
        false,
        false,
    ));
    state
}

const FIND_QUERY: &str = "candidate";

fn find_fixture_value() -> String {
    r#"{
  "candidate": {
    "id": 42,
    "name": "candidate-ali",
    "email": "candidate@example.com"
  },
  "event": "candidate.created",
  "notes": "candidate screening candidate pipeline",
  "related": [
    { "type": "candidate", "ref": 1 },
    { "type": "candidate", "ref": 2 }
  ]
}"#
    .into()
}

fn state_cell_editor_find() -> State {
    let mut state = state_cell_editor_plain();
    let target = state
        .cell_editor
        .as_ref()
        .and_then(|model| model.target.clone());
    let mut model = cell_editor_view::CellEditorModel::new(
        target,
        cell_editor::CellValue::Text(find_fixture_value()),
        false,
        false,
    );
    model.find = TextEdit::new(FIND_QUERY.to_owned());
    model.find.set_selection(0, FIND_QUERY.len());
    model.find.focused = true;
    model.find_current = 0;
    model.update_match_count();
    assert!(
        model.match_count >= 4,
        "Find fixture needs >=4 matches, got {}",
        model.match_count
    );
    let first = model.editor.text.to_lowercase().find(FIND_QUERY).unwrap();
    model.editor.set_selection(first, first + FIND_QUERY.len());
    state.cell_editor = Some(model);
    state
}

fn state_cell_editor_find_last_match() -> State {
    let mut state = state_cell_editor_find();
    let model = state.cell_editor.as_mut().unwrap();
    model.find_current = model.match_count - 1;
    let last = model.editor.text.to_lowercase().rfind(FIND_QUERY).unwrap();
    model.editor.set_selection(last, last + FIND_QUERY.len());
    state
}

#[test]
fn visual_qa_snapshot_cell_editor_default() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "cell-editor-default-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(state_cell_editor_default_json()),
    );
}

#[test]
fn visual_qa_snapshot_cell_editor_find_active() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "cell-editor-find-active-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(state_cell_editor_find()),
    );
}

const SELECTION_CONTRAST_QUERY: &str = "selected-text";

fn state_text_input_selection_contrast() -> State {
    let mut state = state_cell_editor_plain();
    if let Some(model) = state.cell_editor.as_mut() {
        let value_len = model.editor.text.len();
        model.editor.set_selection(0, value_len);
        model.find = TextEdit::new(SELECTION_CONTRAST_QUERY.to_owned());
        model.find.set_selection(0, SELECTION_CONTRAST_QUERY.len());
        model.find.focused = true;
        model.update_match_count();
    }
    state
}

fn state_cell_editor_loading() -> State {
    let mut state = state_cell_editor_plain();
    if let Some(model) = state.cell_editor.as_mut() {
        model.truncated = true;
        model.loading = true;
        model.message = "Loading complete value…".into();
    }
    state
}

fn state_cell_editor_sql_null() -> State {
    let mut state = State::default();
    fixture_null_scratchpad_scene(&mut state);
    cell_host::open(&mut state, 2, 2);
    state
}

fn state_cell_editor_long_sql() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    cell_host::open(&mut state, 0, 1);
    if let Some(model) = state.cell_editor.as_mut() {
        model.confirmation = Some(PendingCellUpdate {
            token: 1,
            sql: format!(
                "UPDATE `fixture_events`\nSET `event` = '{}'\n{}\nWHERE `id` = 1001; -- SQL_END",
                "synthetic preview value ".repeat(100),
                (0..150)
                    .map(|index| format!("-- synthetic confirmation line {index}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        });
        model.message = "Review the SQL, then confirm the update.".into();
    }
    state
}

fn state_selected_export_chooser() -> State {
    let mut state = State::default();
    fixture_export_scene(&mut state);
    state
}

fn state_selected_export_write_failure() -> State {
    let mut state = state_selected_export_chooser();
    state.selected_export_error =
        Some("Could not write export file: synthetic write failure".into());
    state
}

fn state_full_table_menu() -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    complete_table_export_dispatch::open(&mut state);
    state
}

fn state_full_table_confirmation() -> State {
    let mut state = state_full_table_menu();
    state.complete_table_export.set_context(Some(ExportContext {
        profile_id: "fixture-profile".into(),
        database: "fixture_database".into(),
        table: "fixture_events".into(),
        estimated_rows: Some(15_001),
    }));
    let token = state.complete_table_export.request().unwrap();
    let _ = state
        .complete_table_export
        .destination_selected(token, PathBuf::from("/tmp/synthetic-flow-review.csv"));
    state
}

fn state_full_table_progress() -> State {
    let mut state = state_full_table_menu();
    let token = state.complete_table_export.request().unwrap();
    let (token, _) = state
        .complete_table_export
        .destination_selected(token, PathBuf::from("/tmp/synthetic-flow-review.csv"))
        .unwrap();
    state.complete_table_export.begin_worker(token).unwrap();
    state.complete_table_export.progress(
        token,
        ExportProgress {
            rows: 200,
            ..Default::default()
        },
    );
    state
}

fn state_full_table_long_running() -> State {
    let mut state = state_full_table_menu();
    let token = state.complete_table_export.request().unwrap();
    let (token, _) = state
        .complete_table_export
        .destination_selected(token, PathBuf::from("/tmp/synthetic-flow-review.csv"))
        .unwrap();
    state.complete_table_export.begin_worker(token).unwrap();
    state.complete_table_export.progress(
        token,
        ExportProgress {
            rows: 1_200,
            pages: 6,
            elapsed_ms: 6_000,
        },
    );
    state.complete_table_export_ui.started_at =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(6));
    state
}

fn state_full_table_error() -> State {
    let mut state = state_full_table_menu();
    let token = state.complete_table_export.request().unwrap();
    let (token, _) = state
        .complete_table_export
        .destination_selected(token, PathBuf::from("/tmp/synthetic-flow-review.csv"))
        .unwrap();
    state.complete_table_export.begin_worker(token).unwrap();
    state.complete_table_export.progress(
        token,
        ExportProgress {
            rows: 200,
            ..Default::default()
        },
    );
    state.complete_table_export.finish(
        token,
        Err(crate::complete_table_export::CompleteTableExportError::WriteFailed),
    );
    state
}

fn state_full_table_cancel() -> State {
    let mut state = state_full_table_progress();
    complete_table_export_dispatch::cancel(&mut state);
    state
}

fn state_full_table_background() -> State {
    let mut state = state_full_table_progress();
    state.complete_table_export_ui.started_at =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(42));
    complete_table_export_dispatch::move_to_background(&mut state);
    state
}

#[test]
fn visual_qa_snapshot_full_table_export_background() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "full-table-export-background-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(state_full_table_background()),
    );
}

#[test]
fn visual_qa_modals_capture() {
    use rune::tooling::{headless, Args};

    let artifact_dir = crate::visual_qa_workspace::capture_dir().join("flow-review");
    std::fs::create_dir_all(&artifact_dir).unwrap();

    let scenarios: &[(&str, fn() -> State)] = &[
        ("cell-editor-plain", state_cell_editor_plain),
        ("cell-editor-large-json", state_cell_editor_large_json),
        ("cell-editor-large-json-end", state_cell_editor_large_json),
        ("cell-editor-default-json", state_cell_editor_default_json),
        ("cell-editor-find-first", state_cell_editor_find),
        ("cell-editor-find-last", state_cell_editor_find_last_match),
        (
            "text-input-selection-contrast",
            state_text_input_selection_contrast,
        ),
        ("cell-editor-loading", state_cell_editor_loading),
        ("cell-editor-sql-null", state_cell_editor_sql_null),
        ("cell-editor-long-sql", state_cell_editor_long_sql),
        ("cell-editor-long-sql-end", state_cell_editor_long_sql),
        ("selected-export-chooser", state_selected_export_chooser),
        (
            "selected-export-write-failure",
            state_selected_export_write_failure,
        ),
        ("full-table-export-menu", state_full_table_menu),
        (
            "full-table-export-confirmation",
            state_full_table_confirmation,
        ),
        ("full-table-export-progress", state_full_table_progress),
        (
            "full-table-export-long-running",
            state_full_table_long_running,
        ),
        ("full-table-export-error", state_full_table_error),
        ("full-table-export-cancel", state_full_table_cancel),
        ("full-table-export-background", state_full_table_background),
    ];

    for (width, height) in [(900u32, 620u32), (1280u32, 800u32)] {
        for (slug, factory) in scenarios {
            let state = factory();
            let mut runtime = rune::Runtime::new(
                state,
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();

            match *slug {
                "cell-editor-plain" => {
                    let node = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-modal-content"))
                        .expect("cell editor");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    assert!(node.rect[0] + node.rect[2] <= width as f32 + 1.0);
                    assert!(node.rect[1] + node.rect[3] <= height as f32 + 1.0);
                }
                "cell-editor-large-json" => {
                    let node = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-text"))
                        .expect("cell editor text");
                    assert!(node.rect[2] > 100.0 && node.rect[3] > 50.0);
                }
                "cell-editor-default-json" => {
                    let model = runtime.state.cell_editor.as_ref().unwrap();
                    assert!(
                        model.editor.text.contains('\n'),
                        "JSON opens pretty-printed"
                    );
                    assert!(elements
                        .iter()
                        .any(|element| element.key.as_deref() == Some("cell-editor-text")));
                    for label in ["JSON", "Text", "Expand All", "Collapse All"] {
                        assert!(!elements.iter().any(|element| {
                            element.role == "button" && element.label.as_deref() == Some(label)
                        }));
                    }
                    assert!(!elements.iter().any(|element| {
                        element
                            .key
                            .as_deref()
                            .is_some_and(|key| key.starts_with("cell-editor-json-"))
                    }));
                }
                "cell-editor-find-first" | "cell-editor-find-last" => {
                    let model = runtime.state.cell_editor.as_ref().unwrap();
                    assert_eq!(model.find.text, FIND_QUERY);
                    assert!(model.match_count >= 4);
                    assert!(
                        model.editor.text.contains('\n'),
                        "JSON opens pretty-printed"
                    );
                    assert_eq!(model.editor.selected(), FIND_QUERY);
                    let expected_current = if *slug == "cell-editor-find-first" {
                        0
                    } else {
                        model.match_count - 1
                    };
                    assert_eq!(model.find_current, expected_current);
                    let label = elements
                        .iter()
                        .find(|element| {
                            element.key.as_deref() == Some("cell-editor-find-match-count")
                        })
                        .expect("find match count");
                    assert!(label
                        .text
                        .as_deref()
                        .is_some_and(|text| text.contains("matches")));
                    let value = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-text"))
                        .expect("cell editor text");
                    assert!(value
                        .text
                        .as_deref()
                        .is_some_and(|text| text.contains(FIND_QUERY)));
                    let marks = elements
                        .iter()
                        .filter(|element| {
                            element.role == "mark"
                                && element
                                    .key
                                    .as_deref()
                                    .is_some_and(|key| key.starts_with("cell-editor-find-match-"))
                        })
                        .count();
                    assert_eq!(marks, model.match_count, "every hit is highlighted");
                    for label in ["JSON", "Text", "Expand All", "Collapse All"] {
                        assert!(!elements.iter().any(|element| {
                            element.role == "button" && element.label.as_deref() == Some(label)
                        }));
                    }
                    assert!(!elements.iter().any(|element| {
                        element
                            .key
                            .as_deref()
                            .is_some_and(|key| key.starts_with("cell-editor-json-"))
                    }));
                }
                "text-input-selection-contrast" => {
                    let model = runtime.state.cell_editor.as_ref().unwrap();
                    assert_eq!(model.editor.selected(), model.editor.text.as_str());
                    assert_eq!(model.find.selected(), SELECTION_CONTRAST_QUERY);
                    for key in ["cell-editor-text", "cell-editor-find"] {
                        assert!(
                            elements
                                .iter()
                                .any(|element| element.key.as_deref() == Some(key)),
                            "missing {key}"
                        );
                    }
                }
                "cell-editor-loading" => {
                    assert!(elements
                        .iter()
                        .any(|element| element.key.as_deref() == Some("cell-editor-loading")));
                    assert!(!elements
                        .iter()
                        .any(|element| element.text.as_deref() == Some("Load full value")));
                }
                "cell-editor-sql-null" => {
                    let node = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-modal-content"))
                        .expect("cell editor");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                }
                "cell-editor-long-sql" => {
                    let node = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-sql-text"))
                        .expect("cell editor SQL text");
                    let text = node.text.as_deref().unwrap_or("");
                    assert!(text.contains("-- SQL_END"), "SQL tail missing: {text:?}");
                    let copy = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("cell-editor-copy-sql"))
                        .expect("copy SQL button");
                    assert!(copy.visible[2] > 0.0 && copy.visible[3] > 0.0);
                }
                "selected-export-chooser" | "selected-export-write-failure" => {
                    let node = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("export-panel"))
                        .expect("selected export panel");
                    assert!(node.rect[2] > 300.0 && node.rect[3] > 100.0);
                    assert!(node.rect[0] + node.rect[2] <= width as f32 + 1.0);
                    assert!(node.rect[1] + node.rect[3] <= height as f32 + 1.0);
                    if *slug == "selected-export-write-failure" {
                        let error = elements
                            .iter()
                            .find(|e| e.key.as_deref() == Some("export-panel-error"))
                            .expect("error inside export panel");
                        assert!(error.visible[3] >= error.rect[3] - 1.0);
                        assert!(error.rect[1] >= node.rect[1]);
                        assert!(error.rect[1] + error.rect[3] <= node.rect[1] + node.rect[3]);
                    }
                }
                "full-table-export-menu" => {
                    let node = elements
                        .iter()
                        .find(|element| {
                            element.key.as_deref() == Some("complete-table-export-modal")
                        })
                        .expect("full table export modal");
                    assert!(node.rect[2] > 300.0 && node.rect[3] > 100.0);
                }
                "full-table-export-confirmation" => {
                    let element = elements
                        .iter()
                        .find(|element| {
                            element
                                .text
                                .as_deref()
                                .is_some_and(|text| text.contains("approximately 15,001 rows"))
                        })
                        .expect("large table confirmation");
                    assert!(element.rect[2] > 0.0);
                }
                "full-table-export-progress" => {
                    let element = elements
                        .iter()
                        .find(|element| {
                            element
                                .text
                                .as_deref()
                                .is_some_and(|text| text.contains("200 rows · 0 pages"))
                        })
                        .expect("export progress");
                    assert!(element.rect[2] > 0.0);
                }
                "full-table-export-error" => {
                    let element = elements
                        .iter()
                        .find(|element| {
                            element
                                .text
                                .as_deref()
                                .is_some_and(|text| text.contains("could not be written"))
                        })
                        .expect("export error");
                    assert!(element.rect[2] > 0.0);
                }
                "full-table-export-long-running" => {
                    assert!(elements.iter().any(|element| {
                        element.key.as_deref() == Some("complete-export-background")
                            && element.label.as_deref() == Some("Move to background")
                    }));
                    assert!(elements.iter().any(|element| {
                        element.key.as_deref() == Some("complete-export-progress-text")
                            && element.text.as_deref()
                                == Some("Exporting · 1,200 rows · 6 pages · 0:06")
                    }));
                }
                "full-table-export-cancel" => {
                    assert!(!elements.iter().any(|element| {
                        element.key.as_deref() == Some("complete-table-export-modal")
                    }));
                }
                "full-table-export-background" => {
                    assert!(elements.iter().any(|element| {
                        element.key.as_deref() == Some("complete-export-background-indicator")
                    }));
                    for key in [
                        "complete-export-show-progress",
                        "complete-export-background-cancel",
                    ] {
                        assert!(
                            elements
                                .iter()
                                .any(|element| element.key.as_deref() == Some(key)),
                            "missing {key}"
                        );
                    }
                    assert!(!elements.iter().any(|element| {
                        element.key.as_deref() == Some("complete-table-export-modal")
                            || element.key.as_deref() == Some("complete-table-export-modal-layer")
                    }));
                }
                _ => {}
            }

            for label in elements.iter().filter(|e| {
                matches!(
                    e.key.as_deref(),
                    Some("complete-export-warning" | "complete-export-error")
                )
            }) {
                let panel = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some("complete-table-export-modal"))
                    .unwrap();
                assert!(label.rect[0] >= panel.rect[0]);
                assert!(label.rect[0] + label.rect[2] <= panel.rect[0] + panel.rect[2] + 1.0);
                assert!(label.visible[3] >= label.rect[3] - 1.0);
            }
            let tree = elements
                .iter()
                .map(|element| format!("{:?} {:?} {:?}", element.key, element.text, element.rect))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(
                artifact_dir.join(format!("{slug}-{width}x{height}.tree.txt")),
                &tree,
            )
            .unwrap();

            let png_path = artifact_dir.join(format!("{slug}-{width}x{height}.png"));
            let spec = rune::AppSpec::new(
                "MyDBMS Rune visual QA",
                (width as f32, height as f32),
                *factory,
                crate::view,
            );
            let mut argv = vec![
                "rune".into(),
                "--snap".into(),
                png_path.to_string_lossy().into_owned(),
                "--tree".into(),
                artifact_dir
                    .join(format!("{slug}-{width}x{height}.tree.txt"))
                    .to_string_lossy()
                    .into_owned(),
                "--size".into(),
                format!("{width}x{height}"),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
            ];
            if slug.ends_with("-end") {
                let key = if slug.contains("long-sql") {
                    "cell-editor-sql-scroll"
                } else {
                    "cell-editor-value-scroll"
                };
                let script = artifact_dir.join(format!(".{slug}-scroll.json"));
                std::fs::write(&script, serde_json::json!([{"t":0.15,"type":"wheel","key":key,"dy":-100000.0,"precise":true}]).to_string()).unwrap();
                argv.extend([
                    "--script".into(),
                    script.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0.5".into(),
                ]);
                headless(rune::App::new(spec).windowless(), Args::parse_from(argv));
                std::fs::remove_file(script).unwrap();
            } else {
                headless(rune::App::new(spec).windowless(), Args::parse_from(argv));
            }
            let png = std::fs::read(&png_path).expect("visual qa PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            if slug.ends_with("-end") {
                let snapshot: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(artifact_dir.join(format!("{slug}-{width}x{height}.tree.txt")))
                        .unwrap(),
                )
                .unwrap();
                let nodes = snapshot["elements"].as_array().unwrap();
                let (viewport_key, text_key) = if slug.contains("long-sql") {
                    ("cell-editor-sql-scroll", "cell-editor-sql-text")
                } else {
                    ("cell-editor-value-scroll", "cell-editor-text")
                };
                let rect = |key: &str| -> [f64; 4] {
                    let node = nodes
                        .iter()
                        .find(|node| node["key"].as_str() == Some(key))
                        .unwrap();
                    std::array::from_fn(|i| node["rect"][i].as_f64().unwrap())
                };
                let viewport = rect(viewport_key);
                let content = rect(text_key);
                assert!(content[1] < viewport[1], "end capture must actually scroll");
                assert!(
                    content[1] + content[3] <= viewport[1] + viewport[3] + 2.0,
                    "content tail must be reachable"
                );
            }
        }
    }
}

#[test]
fn opening_selected_export_preserves_unrelated_error_in_browse_and_query() {
    for (init, key, menu_label) in [
        (
            fixture_export_scene as fn(&mut State),
            "browse-actions-trigger",
            Some("Export selected…"),
        ),
        (
            fixture_query_export_scene as fn(&mut State),
            "query-export-open",
            None,
        ),
    ] {
        let mut state = State::default();
        init(&mut state);
        state.export_open = false;
        state.error = Some("Unrelated earlier error".into());
        let mut rt = rune::Runtime::new(
            state,
            crate::view,
            (1280.0, 800.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let button = rt
            .elements()
            .into_iter()
            .find(|node| node.key.as_deref() == Some(key))
            .unwrap();
        rt.pointer_down(button.rect[0] + 4.0, button.rect[1] + 4.0);
        rt.pointer_up(button.rect[0] + 4.0, button.rect[1] + 4.0);
        rt.frame(0.1);
        if let Some(label) = menu_label {
            let item = rt
                .elements()
                .into_iter()
                .find(|node| node.role == "menuitem" && node.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing menu item {label}"));
            rt.pointer_down(item.rect[0] + 4.0, item.rect[1] + 4.0);
            rt.pointer_up(item.rect[0] + 4.0, item.rect[1] + 4.0);
            rt.frame(0.1);
        }
        assert!(rt.state.export_open);
        assert_eq!(rt.state.error.as_deref(), Some("Unrelated earlier error"));
        assert!(!rt
            .elements()
            .iter()
            .any(|node| node.key.as_deref() == Some("export-panel-error")));
    }
}
