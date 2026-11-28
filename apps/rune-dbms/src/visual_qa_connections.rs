use super::*;
use std::path::Path;
use std::sync::Arc;

struct FakeLogService;

impl diagnostics_view::application_logs_host::SnapshotService for FakeLogService {
    fn create(
        &self,
    ) -> Result<std::path::PathBuf, diagnostics_view::application_logs::ApplicationLogError> {
        Ok(std::path::PathBuf::from("/fake/snapshot.log"))
    }
    fn open(
        &self,
        _snapshot: &std::path::Path,
        _application: Option<&std::path::Path>,
    ) -> Result<(), diagnostics_view::application_logs::ApplicationLogError> {
        Ok(())
    }
    fn reveal_folder(&self) -> Result<(), diagnostics_view::application_logs::ApplicationLogError> {
        Ok(())
    }
}

fn state_connections_landing() -> State {
    connections::fixture_state()
}

#[test]
fn visual_qa_snapshot_connections_landing() {
    crate::visual_qa_workspace::assert_element_tree_snapshot(
        "connections-landing-snapshot",
        &crate::visual_qa_workspace::mount_snapshot_runtime(state_connections_landing()),
    );
}

#[test]
fn environment_badge_is_scoped_to_its_workspace_and_profile() {
    let mut labeled = state_connections_landing();
    let profile_id = "fixture-profile-02";
    let access = labeled.profiles[1].access_mode.clone();
    labeled
        .environment_labels
        .insert(profile_id.into(), "production".into());
    let labeled = crate::visual_qa_workspace::mount_snapshot_runtime(labeled);
    let unlabeled = crate::visual_qa_workspace::mount_snapshot_runtime(state_connections_landing());

    let badge_key = format!("profile-environment-{profile_id}");
    let badge_count = |runtime: &rune::Runtime<State>| {
        runtime
            .elements()
            .iter()
            .filter(|element| element.key.as_deref() == Some(badge_key.as_str()))
            .count()
    };
    assert_eq!(badge_count(&labeled), 1);
    assert_eq!(badge_count(&unlabeled), 0);
    assert_eq!(labeled.state.profiles[1].access_mode, access);
}

fn state_landing_zero_profiles() -> State {
    let mut state = State::default();
    state.quick_connects_loaded = true;
    state
}

fn state_connections_selected() -> State {
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    state.databases = vec!["example_tenant".into()];
    state
}

fn state_connection_new() -> State {
    let mut state = connections::fixture_state();
    crate::open_new_profile(&mut state);
    state
}

fn state_connection_edit() -> State {
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    crate::open_edit_profile(&mut state);
    state
}

fn state_connection_validation_error() -> State {
    let mut state = State::default();
    crate::open_new_profile(&mut state);
    state
        .profile_editor
        .as_mut()
        .expect("new profile editor")
        .validation_error = Some("Enter a profile name.".into());
    state
}

fn populate_valid_synthetic_mysql_profile(state: &mut State) {
    let editor = state.profile_editor.as_mut().expect("new profile editor");
    editor.name = TextEdit::new("Synthetic visual QA profile");
    editor.host = TextEdit::new("db.example.invalid");
    editor.port = TextEdit::new("3306");
    editor.sync_form();
}

fn state_connection_test_error() -> State {
    let mut state = State::default();
    crate::open_new_profile(&mut state);
    populate_valid_synthetic_mysql_profile(&mut state);
    state
        .profile_editor
        .as_mut()
        .expect("new profile editor")
        .status = profile_editor::ProfileEditorStatus::Failed(
        "Could not connect to the server. Check the host and network.".into(),
    );
    state
}

fn state_connection_test_success() -> State {
    let mut state = State::default();
    crate::open_new_profile(&mut state);
    populate_valid_synthetic_mysql_profile(&mut state);
    state
        .profile_editor
        .as_mut()
        .expect("new profile editor")
        .status = profile_editor::ProfileEditorStatus::Succeeded("Connection successful.".into());
    state
}

fn state_import_busy() -> State {
    let mut state = connections::fixture_state();
    state.import_busy = true;
    state.import_notice = Some("Importing connections…".into());
    state
}

fn state_import_error() -> State {
    let mut state = connections::fixture_state();
    state.import_notice = Some("Could not open the import file.".into());
    state
}

fn diagnostics_with_fake_logs(state: &mut State) {
    let mut logs =
        diagnostics_view::application_logs_host::HostState::new(Arc::new(FakeLogService));
    logs.open();
    state.diagnostics.application_logs = Some(logs);
    state.diagnostics.application_logs_error = None;
}

#[test]
fn profile_editor_lower_fields_scroll_into_view_while_actions_stay_reachable() {
    for (name, factory) in [
        ("new", state_connection_new as fn() -> State),
        ("edit", state_connection_edit),
    ] {
        let size = (900.0, 620.0);
        let mut runtime =
            rune::Runtime::new(factory(), crate::view, size, rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let viewport = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("profile-editor-fields"))
            .expect("profile editor scroll viewport")
            .rect;
        let folder_before = elements
            .iter()
            .find(|element| {
                element.role == "group" && element.label.as_deref() == Some("Folder (optional)")
            })
            .expect("Folder field");
        let access_before = elements
            .iter()
            .find(|element| {
                element.role == "radiogroup" && element.label.as_deref() == Some("Access")
            })
            .expect("Access field");
        for field in [folder_before, access_before] {
            assert!(
                field.visible[3] < field.rect[3],
                "lower field unexpectedly starts fully visible in {name} form: {field:?}"
            );
        }

        runtime.wheel(viewport[0] + 20.0, viewport[1] + 20.0, -100000.0);
        for frame in 1..12 {
            runtime.frame(frame as f64 / 60.0);
        }

        let elements = runtime.elements();
        for (label, role) in [("Folder (optional)", "group"), ("Access", "radiogroup")] {
            let field = elements
                .iter()
                .find(|element| element.role == role && element.label.as_deref() == Some(label))
                .expect("lower profile editor field");
            assert!(
                field.visible[3] + 1.0 >= field.rect[3],
                "{label} remains clipped after scrolling in {name} form: {field:?}"
            );
            assert!(field.rect[1] >= viewport[1] - 1.0);
            assert!(field.rect[1] + field.rect[3] <= viewport[1] + viewport[3] + 1.0);
        }
        let footer_labels = ["Cancel", "Test Connection", "Save"];
        for label in footer_labels {
            let button = elements
                .iter()
                .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing {label} footer button in {name} form"));
            assert!(button.visible[2] + 1.0 >= button.rect[2]);
            assert!(button.visible[3] + 1.0 >= button.rect[3]);
            assert!(button.rect[0] >= 0.0 && button.rect[1] >= 0.0);
            assert!(button.rect[0] + button.rect[2] <= size.0 + 1.0);
            assert!(button.rect[1] + button.rect[3] <= size.1 + 1.0);
        }
    }
}

#[test]
fn narrow_landing_footer_actions_scroll_into_view_and_activate() {
    for action in ["Browse databases", "Add connection"] {
        let mut runtime = rune::Runtime::new(
            connections::fixture_state(),
            crate::view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let landing = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("quick-connect-landing"))
            .expect("quick-connect landing viewport")
            .rect;

        runtime.wheel(landing[0] + 20.0, landing[1] + 20.0, -100_000.0);
        for frame in 1..12 {
            runtime.frame(frame as f64 / 60.0);
        }

        let button = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "button"
                    && element.label.as_deref() == Some(action)
                    && element.rect[0] >= landing[0]
            })
            .unwrap_or_else(|| panic!("missing landing footer action {action}"));
        assert!(
            button.visible[2] + 1.0 >= button.rect[2] && button.visible[3] + 1.0 >= button.rect[3],
            "landing footer action {action} is not fully visible after scrolling: {button:?}"
        );
        assert!(button.rect[0] >= 0.0 && button.rect[1] >= 0.0);
        assert!(button.rect[0] + button.rect[2] <= 900.0 + 1.0);
        assert!(button.rect[1] + button.rect[3] <= 620.0 + 1.0);

        let x = button.rect[0] + button.rect[2] / 2.0;
        let y = button.rect[1] + button.rect[3] / 2.0;
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(12.0 / 60.0);

        match action {
            "Browse databases" => {
                assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));
                assert!(!runtime.state.database_catalog_loading);
                assert!(!runtime.state.loading);
                assert!(runtime
                    .state
                    .database_catalog_error
                    .as_deref()
                    .is_some_and(|error| error.contains("engine is not ready")));
            }
            "Add connection" => assert!(runtime.state.profile_editor.is_some()),
            _ => unreachable!(),
        }
    }
}

#[test]
fn narrow_landing_footer_actions_are_visible_before_scrolling() {
    let mut runtime = rune::Runtime::new(
        connections::fixture_state(),
        crate::view,
        (900.0, 620.0),
        rune::Env::new(true, 1.0),
    );
    runtime.frame(0.0);
    let elements = runtime.elements();
    let landing = elements
        .iter()
        .find(|element| element.key.as_deref() == Some("quick-connect-landing"))
        .expect("quick-connect landing viewport");

    for action in ["Browse databases", "Add connection"] {
        let button = elements
            .iter()
            .find(|element| element.role == "button" && element.label.as_deref() == Some(action))
            .unwrap_or_else(|| panic!("missing landing footer action {action}"));
        assert!(
            button.rect[1] >= landing.rect[1] - 1.0
                && button.rect[1] + button.rect[3] <= landing.rect[1] + landing.rect[3] + 1.0,
            "landing footer action {action} starts outside the viewport: {button:?}"
        );
        assert!(
            button.visible[3] + 1.0 >= button.rect[3],
            "landing footer action {action} is clipped before scrolling: {button:?}"
        );
    }
}

fn state_diagnostics_plan_lab() -> State {
    let mut state = state_diagnostics_normal();
    state.diagnostics.plan_lab.context = Some(diagnostics::PlanLabContext {
        tab: "tab-fixture".into(),
        tab_session: "session-fixture".into(),
        profile: "Fixture connection".into(),
        database: "fixture_database".into(),
        table: "fixture_events".into(),
    });
    let plan = my_dbms_ffi::ExplainPlan {
        root: Some(my_dbms_ffi::ExplainPlanNode {
            id: 1,
            operation: "Table scan on fixture_events".into(),
            detail: Some(
                "table: fixture_events  access_type: ALL  key: none  filtered: 12.00".into(),
            ),
            estimated_cost: Some(1240.5),
            estimated_rows: Some(12000.0),
            actual_rows: Some(480112),
            actual_time_ms: Some(1250.75),
            children: vec![my_dbms_ffi::ExplainPlanNode {
                id: 2,
                operation: "Filter: (event = 'signup_completed')".into(),
                detail: Some("Using filesort; Using temporary".into()),
                estimated_rows: Some(1440.0),
                actual_rows: Some(840),
                children: vec![],
                ..Default::default()
            }],
        }),
        node_count: 2,
        truncated: false,
        analyze: true,
    };
    state.diagnostics.plan_lab.result = Some(diagnostics::build_plan_lab_result(
        &plan,
        "SELECT * FROM fixture_database.fixture_events WHERE event = 'signup_completed'".into(),
        true,
        "fixture_database".into(),
        "fixture_events".into(),
        "MySQL 8.0.36".into(),
    ));
    state
}

fn state_diagnostics_normal() -> State {
    let mut state = State::default();
    crate::fixture_diagnostics_scene(&mut state);
    diagnostics_with_fake_logs(&mut state);
    state
}

fn state_diagnostics_loading() -> State {
    let mut state = State::default();
    state.route = Route::Diagnostics;
    state.diagnostics.open();
    diagnostics_with_fake_logs(&mut state);
    state.diagnostics.model.state = diagnostics::CaptureState::Capturing;
    state.diagnostics.model.loading = true;
    state
}

fn state_diagnostics_error() -> State {
    let mut state = State::default();
    state.route = Route::Diagnostics;
    state.diagnostics.open();
    diagnostics_with_fake_logs(&mut state);
    state.diagnostics.model.state = diagnostics::CaptureState::Capturing;
    state.diagnostics.model.error = Some("Could not read diagnostics snapshot.".into());
    state
}

fn state_diagnostics_off() -> State {
    let mut state = State::default();
    state.route = Route::Diagnostics;
    state.diagnostics.open();
    diagnostics_with_fake_logs(&mut state);
    state.diagnostics.model.state = diagnostics::CaptureState::Off;
    state
}

#[test]
fn visual_qa_connections_capture() {
    use rune::tooling::{headless, Args};

    let artifact_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("visual-qa/flow-review");
    std::fs::create_dir_all(&artifact_dir).unwrap();

    let scenarios: &[(&str, fn() -> State)] = &[
        ("connections-landing", state_connections_landing),
        (
            "connections-landing-zero-profiles",
            state_landing_zero_profiles,
        ),
        ("connections-selected", state_connections_selected),
        ("connection-new", state_connection_new),
        ("connection-edit", state_connection_edit),
        (
            "connection-validation-error",
            state_connection_validation_error,
        ),
        ("connection-test-error", state_connection_test_error),
        ("connection-test-success", state_connection_test_success),
        ("connection-import-busy", state_import_busy),
        ("connection-import-error", state_import_error),
        ("diagnostics-normal", state_diagnostics_normal),
        ("diagnostics-loading", state_diagnostics_loading),
        ("diagnostics-error", state_diagnostics_error),
        ("diagnostics-off", state_diagnostics_off),
        ("diagnostics-plan-lab", state_diagnostics_plan_lab),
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

            // Relevant visible control/bounds assertions.
            match *slug {
                "connections-landing" | "connections-landing-zero-profiles" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("quick-connect-landing"))
                        .expect("quick-connect landing");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    assert!(node.rect[0] + node.rect[2] <= width as f32 + 1.0);
                    assert!(node.rect[1] + node.rect[3] <= height as f32 + 1.0);
                }
                "connections-selected" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("connection-profile-fixture-profile-01"))
                        .expect("selected connection profile");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                }
                "connection-new"
                | "connection-edit"
                | "connection-validation-error"
                | "connection-test-error"
                | "connection-test-success" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("profile-editor-panel"))
                        .expect("profile editor panel");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    assert!(node.rect[0] + node.rect[2] <= width as f32 + 1.0);
                    let expected = match *slug {
                        "connection-validation-error" => Some("Enter a profile name."),
                        "connection-test-error" => Some("Could not connect to the server."),
                        "connection-test-success" => Some("Connection successful."),
                        _ => None,
                    };
                    if let Some(expected) = expected {
                        assert!(
                            elements.iter().any(|element| element
                                .text
                                .as_deref()
                                .is_some_and(|text| text.contains(expected))),
                            "expected editor status text: {expected}"
                        );
                    }
                    if matches!(*slug, "connection-test-error" | "connection-test-success") {
                        let editor = runtime
                            .state
                            .profile_editor
                            .as_ref()
                            .expect("test outcome profile editor");
                        assert_eq!(editor.name.text, "Synthetic visual QA profile");
                        assert_eq!(editor.host.text, "db.example.invalid");
                        assert_eq!(editor.port.text, "3306");
                        assert_eq!(editor.form.validation_message(), None);
                    }
                }
                "connection-import-busy" | "connection-import-error" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("connection-import-notice"))
                        .expect("import notice");
                    assert!(node.rect[2] > 0.0);
                }
                "diagnostics-normal"
                | "diagnostics-loading"
                | "diagnostics-error"
                | "diagnostics-off" => {
                    let node = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("diagnostics-workspace"))
                        .expect("diagnostics workspace");
                    assert!(node.rect[2] > 0.0 && node.rect[3] > 0.0);
                    let navigation = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("diagnostics-navigation"))
                        .unwrap();
                    assert!(
                        navigation.rect[1] + navigation.rect[3] <= node.rect[1] + 1.0,
                        "close navigation must not overlap diagnostics"
                    );
                    if *slug == "diagnostics-loading" {
                        assert!(elements
                            .iter()
                            .any(|e| e.key.as_deref() == Some("diagnostics-loading-status")));
                    }
                    let log_menu = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("application-logs-menu"))
                        .expect("application logs menu");
                    assert!(log_menu.rect[2] > 0.0);
                }
                _ => {}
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
            let args = Args::parse_from(vec![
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
            ]);
            headless(rune::App::new(spec).windowless(), args);
            let png = std::fs::read(&png_path).expect("visual qa PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }
}
