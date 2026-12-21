use super::*;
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
fn connections_landing_cards_stay_clear_of_the_footer_at_900() {
    let mut runtime = rune::Runtime::new(
        state_connections_long_names(),
        crate::view,
        (900.0, 620.0),
        rune::Env::new(true, 1.0),
    );
    runtime.frame(0.0);
    let elements = runtime.elements();
    let footer = elements
        .iter()
        .find(|element| element.key.as_deref() == Some("quick-connect-footer"))
        .expect("quick-connect footer")
        .rect;
    let cards = elements
        .iter()
        .filter(|element| {
            element.key.as_deref().is_some_and(|key| {
                key.strip_prefix("quick-connect-card-").is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
                })
            })
        })
        .collect::<Vec<_>>();
    assert!(!cards.is_empty(), "the fixture mounts recent cards");
    for card in cards {
        let rect = card.rect;
        let intersects = rect[0] < footer[0] + footer[2]
            && footer[0] < rect[0] + rect[2]
            && rect[1] < footer[1] + footer[3]
            && footer[1] < rect[1] + rect[3];
        assert!(
            !intersects,
            "{} at {rect:?} runs under the footer {footer:?}",
            card.key.as_deref().unwrap_or("card")
        );
    }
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

fn state_connection_folder_colors() -> State {
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    state
        .folder_colors
        .insert("Staging".into(), "purple".into());
    state
        .folder_colors
        .insert("Connections".into(), "green".into());
    state
        .color_tags
        .insert("fixture-profile-07".into(), "red".into());
    state.folder_color_menu = Some("Staging".into());
    state
}

fn state_connection_delete_armed() -> State {
    profile_actions_host::disarm_delete_confirmation();
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    state.profile_action_menu_profile_id = Some("fixture-profile-02".into());
    state.profile_action_menu_point = Some([24.0, 200.0]);
    profile_actions_host::arm_delete_confirmation("fixture-profile-02");
    state
}

fn state_connection_drag_target() -> State {
    let mut state = connections::fixture_state();
    state.profile = Some("fixture-profile-01".into());
    state.connection_drag_profile_id = Some("fixture-profile-01".into());
    state.connection_drag_point = Some([170.0, 468.0]);
    state.connection_drop_target = Some(Some("Staging".into()));
    state
}

fn state_connections_long_names() -> State {
    let mut state = connections::fixture_state();
    state.profiles[0].name =
        "Production analytics read replica with a very long display name".into();
    state.profiles[0].host = "analytics-read-replica.internal.example.invalid".into();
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
        let shadow = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("profile-editor-scroll-shadow"))
            .expect("scroll shadow");
        assert!(
            shadow.opacity <= 0.0,
            "the scroll shadow is hidden at the top in {name} form: {shadow:?}"
        );
        let fade = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("profile-editor-scroll-fade"))
            .expect("scroll fade");
        assert!(
            fade.opacity > 0.0,
            "the bottom fade shows while content is clipped below in {name} form: {fade:?}"
        );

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
        let shadow = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("profile-editor-scroll-shadow"))
            .expect("scroll shadow");
        assert!(
            shadow.opacity > 0.0,
            "the scroll shadow shows once the fields scroll in {name} form: {shadow:?}"
        );
        let fade = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("profile-editor-scroll-fade"))
            .expect("scroll fade");
        assert!(
            fade.opacity <= 0.0,
            "the bottom fade hides at the end of the list in {name} form: {fade:?}"
        );
        let footer_labels = ["Test connection", "Cancel", "Save"];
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
fn profile_editor_dialog_stays_inside_the_window_with_a_visible_footer() {
    for (name, factory) in [
        ("new", state_connection_new as fn() -> State),
        ("edit", state_connection_edit),
    ] {
        let size = (900.0, 620.0);
        let mut runtime =
            rune::Runtime::new(factory(), crate::view, size, rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let find = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key} in {name} form"))
        };
        let panel = find("profile-editor-panel").rect;
        assert!(
            panel[0] >= 0.0,
            "dialog starts left of the window: {panel:?}"
        );
        assert!(panel[1] >= 0.0, "dialog starts above the window: {panel:?}");
        assert!(
            panel[0] + panel[2] <= size.0 + 1.0,
            "dialog overflows the right edge: {panel:?}"
        );
        assert!(
            panel[1] + panel[3] <= size.1 + 1.0,
            "dialog overflows the bottom edge: {panel:?}"
        );
        let scrim = find("profile-editor-scrim").rect;
        assert!(
            scrim[2] >= size.0 - 1.0 && scrim[3] >= size.1 - 1.0,
            "the scrim covers the window: {scrim:?}"
        );
        assert!(!find("profile-editor-panel").inert);
        for label in ["Test connection", "Cancel", "Save"] {
            let button = elements
                .iter()
                .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing {label} in {name} form"));
            assert!(
                button.rect[1] + button.rect[3] <= size.1 + 1.0,
                "{label} footer button is outside the window: {:?}",
                button.rect
            );
            assert!(
                button.visible[3] + 1.0 >= button.rect[3],
                "{label} footer button is clipped: {button:?}"
            );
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

    let artifact_dir = crate::visual_qa_workspace::capture_dir().join("flow-review");
    std::fs::create_dir_all(&artifact_dir).unwrap();

    let scenarios: &[(&str, fn() -> State)] = &[
        ("connections-landing", state_connections_landing),
        (
            "connections-landing-zero-profiles",
            state_landing_zero_profiles,
        ),
        ("connections-selected", state_connections_selected),
        ("connections-folder-colors", state_connection_folder_colors),
        ("connection-delete-armed", state_connection_delete_armed),
        ("connections-drag-target", state_connection_drag_target),
        ("connections-long-names", state_connections_long_names),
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
                "connections-long-names" => {
                    let card = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some("quick-connect-card-0"))
                        .expect("first dense card");
                    for key in ["quick-connect-card-0-name", "quick-connect-card-0-host"] {
                        let node = elements
                            .iter()
                            .find(|e| e.key.as_deref() == Some(key))
                            .unwrap_or_else(|| panic!("missing {key}"));
                        assert!(
                            node.rect[0] + node.rect[2] <= card.rect[0] + card.rect[2] + 1.0,
                            "{key} overflows its card: {node:?} vs {card:?}"
                        );
                    }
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
                "connection-delete-armed" => {
                    let confirm = elements
                        .iter()
                        .find(|e| {
                            e.key.as_deref()
                                == Some("profile-actions-menu-fixture-profile-02-item4")
                        })
                        .expect("armed confirm item");
                    assert_eq!(confirm.label.as_deref(), Some("Confirm delete"));
                    assert!(confirm.rect[2] > 0.0 && confirm.rect[3] > 0.0);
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
    profile_actions_host::disarm_delete_confirmation();
}
