//! Mounted connection context actions and their worker-thread boundary.
use crate::*;
use my_dbms_ffi::{ConnectionProfileRecord, ExplorerEngine};
use rune::{text, Tx};
use rune_kit::{Kit, Menu, MenuItem};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::{Condvar, Mutex};

thread_local! {
    /// The profile whose Delete Connection action was clicked once and is
    /// waiting for an explicit confirm. Scoped to the action menu: opening,
    /// switching or closing that menu disarms it, as does any delete or
    /// reconnect that starts from the menu.
    static DELETE_CONFIRMATION_ARMED: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn armed_delete_confirmation() -> Option<String> {
    DELETE_CONFIRMATION_ARMED.with(|armed| armed.borrow().clone())
}

fn is_delete_confirmation_armed(profile_id: &str) -> bool {
    armed_delete_confirmation().as_deref() == Some(profile_id)
}

pub(crate) fn arm_delete_confirmation(profile_id: &str) {
    DELETE_CONFIRMATION_ARMED.with(|armed| {
        *armed.borrow_mut() = Some(profile_id.to_owned());
    });
}

pub(crate) fn disarm_delete_confirmation() {
    DELETE_CONFIRMATION_ARMED.with(|armed| {
        *armed.borrow_mut() = None;
    });
}

#[derive(Default)]
pub struct ProfileMutationCoordinator {
    state: Mutex<MutationQueues>,
    changed: Condvar,
}

#[derive(Default)]
struct MutationQueues {
    next_id: u64,
    by_profile: HashMap<String, VecDeque<u64>>,
    latest_successful_by_profile: HashMap<String, u64>,
}

/// A FIFO slot reserved synchronously when a profile mutation is requested.
/// Workers wait here, never on Rune's UI thread.
pub struct ProfileMutationTicket {
    coordinator: Arc<ProfileMutationCoordinator>,
    profile_id: String,
    id: u64,
}

impl ProfileMutationCoordinator {
    pub fn enqueue(self: &Arc<Self>, profile_id: impl Into<String>) -> ProfileMutationTicket {
        let profile_id = profile_id.into();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        state
            .by_profile
            .entry(profile_id.clone())
            .or_default()
            .push_back(id);
        ProfileMutationTicket {
            coordinator: self.clone(),
            profile_id,
            id,
        }
    }

    pub fn latest_successful(&self, profile_id: &str) -> Option<u64> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .latest_successful_by_profile
            .get(profile_id)
            .copied()
    }
}

impl ProfileMutationTicket {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn run_result<R, E>(self, operation: impl FnOnce() -> Result<R, E>) -> Result<R, E> {
        let mut state = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while state
            .by_profile
            .get(&self.profile_id)
            .and_then(|queue| queue.front())
            .copied()
            != Some(self.id)
        {
            state = self
                .coordinator
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        drop(state);
        let result = operation();
        if result.is_ok() {
            self.coordinator
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .latest_successful_by_profile
                .insert(self.profile_id.clone(), self.id);
        }
        result
    }
}

impl Drop for ProfileMutationTicket {
    fn drop(&mut self) {
        let mut state = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(queue) = state.by_profile.get_mut(&self.profile_id) {
            if queue.front().copied() == Some(self.id) {
                queue.pop_front();
            } else {
                queue.retain(|id| *id != self.id);
            }
            if queue.is_empty() {
                state.by_profile.remove(&self.profile_id);
            }
        }
        self.coordinator.changed.notify_all();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Working(String),
    Succeeded(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteToken {
    profile_id: String,
    profile_name: String,
    operation_generation: u64,
    display_generation: u64,
    profile_revision: u64,
    mutation_id: Option<u64>,
}

pub trait DeleteProfileApi: Send + Sync + 'static {
    fn delete_profile(&self, profile_id: String) -> Result<bool, String>;
}

pub struct FfiDeleteProfileApi(Arc<ExplorerEngine>);

impl FfiDeleteProfileApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self(engine)
    }
}

impl DeleteProfileApi for FfiDeleteProfileApi {
    fn delete_profile(&self, profile_id: String) -> Result<bool, String> {
        self.0
            .delete_profile(profile_id)
            .map_err(|_| "The operation could not be completed.".into())
    }
}

/// Injectable boundary for explicit Reconnect so the dispatch and completion
/// path is testable without a live engine.
pub trait ReconnectApi: Send + Sync + 'static {
    fn reconnect(&self, profile_id: String) -> Result<(), String>;
}

pub struct FfiReconnectApi(Arc<ExplorerEngine>);

impl FfiReconnectApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self(engine)
    }
}

impl ReconnectApi for FfiReconnectApi {
    fn reconnect(&self, profile_id: String) -> Result<(), String> {
        self.0
            .reconnect_profile(profile_id)
            .map_err(|_| "The operation could not be completed.".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectToken {
    profile_id: String,
    profile_name: String,
    display_generation: u64,
}

/// Injectable boundary for a folder move so the dispatch and completion path is
/// testable without a live engine. Only the folder changes; the engine keeps
/// the credential, transport settings and cached explorer state.
pub trait MoveProfileApi: Send + Sync + 'static {
    fn move_profile(&self, profile_id: String, folder: Option<String>) -> Result<(), String>;
}

pub struct FfiMoveProfileApi(Arc<ExplorerEngine>);

impl FfiMoveProfileApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self(engine)
    }
}

impl MoveProfileApi for FfiMoveProfileApi {
    fn move_profile(&self, profile_id: String, folder: Option<String>) -> Result<(), String> {
        self.0
            .set_profile_folder(profile_id, folder)
            .map(|_| ())
            .map_err(|_| "The operation could not be completed.".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveToken {
    profile_id: String,
    profile_name: String,
    target_folder: Option<String>,
    previous_folder: Option<String>,
    display_generation: u64,
    operation_generation: u64,
    profile_revision: u64,
    mutation_id: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::RecentQuickConnectRecord;
    use rune::{Env, Key, KeyEvent, Mods, Runtime};
    use std::collections::HashSet;
    use std::sync::Mutex;
    use std::time::Duration;

    struct MutationStore {
        profiles: Mutex<HashSet<String>>,
        fail_delete: bool,
    }

    impl MutationStore {
        fn new(profile_id: &str, fail_delete: bool) -> Self {
            Self {
                profiles: Mutex::new(HashSet::from([profile_id.to_owned()])),
                fail_delete,
            }
        }
        fn save(&self, profile_id: &str) {
            self.profiles.lock().unwrap().insert(profile_id.to_owned());
        }
        fn contains(&self, profile_id: &str) -> bool {
            self.profiles.lock().unwrap().contains(profile_id)
        }
    }

    impl DeleteProfileApi for MutationStore {
        fn delete_profile(&self, profile_id: String) -> Result<bool, String> {
            if self.fail_delete {
                return Err("delete failed".into());
            }
            Ok(self.profiles.lock().unwrap().remove(&profile_id))
        }
    }

    struct FakeDelete {
        result: Mutex<Result<bool, String>>,
        requested_id: Mutex<Option<String>>,
    }

    impl FakeDelete {
        fn new(result: Result<bool, String>) -> Self {
            Self {
                result: Mutex::new(result),
                requested_id: Mutex::new(None),
            }
        }
    }

    impl DeleteProfileApi for FakeDelete {
        fn delete_profile(&self, profile_id: String) -> Result<bool, String> {
            *self.requested_id.lock().unwrap() = Some(profile_id);
            self.result.lock().unwrap().clone()
        }
    }

    struct FakeReconnect {
        result: Result<(), String>,
        requested_id: Mutex<Option<String>>,
    }

    impl FakeReconnect {
        fn new(result: Result<(), String>) -> Self {
            Self {
                result,
                requested_id: Mutex::new(None),
            }
        }
    }

    impl ReconnectApi for FakeReconnect {
        fn reconnect(&self, profile_id: String) -> Result<(), String> {
            *self.requested_id.lock().unwrap() = Some(profile_id);
            self.result.clone()
        }
    }

    struct FakeMove {
        succeed: bool,
        request: Mutex<Option<(String, Option<String>)>>,
    }

    impl FakeMove {
        fn new(succeed: bool) -> Self {
            Self {
                succeed,
                request: Mutex::new(None),
            }
        }
    }

    impl MoveProfileApi for FakeMove {
        fn move_profile(&self, profile_id: String, folder: Option<String>) -> Result<(), String> {
            *self.request.lock().unwrap() = Some((profile_id, folder));
            if self.succeed {
                Ok(())
            } else {
                Err("move failed".into())
            }
        }
    }

    fn move_with_fake(
        state: &mut State,
        profile_id: &str,
        target: Option<String>,
        api: &FakeMove,
    ) -> Option<MoveToken> {
        let mut token = begin_move(state, profile_id, target.clone())?;
        let ticket = state.profile_mutations.enqueue(profile_id);
        token.mutation_id = Some(ticket.id());
        let result = ticket.run_result(|| api.move_profile(profile_id.to_owned(), target));
        complete_move(state, token.clone(), result);
        Some(token)
    }

    fn runtime() -> Runtime<State> {
        disarm_delete_confirmation();
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-01".into());
        Runtime::new(state, crate::view, (900.0, 620.0), Env::new(true, 1.0))
    }

    fn click(runtime: &mut Runtime<State>, key: &str) {
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("mounted element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(0.1);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn clicked_profile_menu_and_edit_use_clicked_id_without_selecting_it() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));
        assert_eq!(
            runtime.state.profile_action_menu_profile_id.as_deref(),
            Some("fixture-profile-02")
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref()
                == Some("profile-actions-menu-fixture-profile-02-item4")));
        let menu = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.key.as_deref() == Some("profile-actions-menu-fixture-profile-02-item0")
            })
            .expect("mounted edit action");
        assert!(menu.rect[0] >= 0.0 && menu.rect[1] >= 0.0);

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item0",
        );
        let editor = runtime.state.profile_editor.as_ref().expect("saved editor");
        assert_eq!(editor.form.id.as_deref(), Some("fixture-profile-02"));
        assert_eq!(editor.form.name, "Demo cluster 02");
        assert!(editor.form.password.is_empty());
        assert!(!editor.form.replace_saved_password);
        assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));
    }

    #[test]
    fn edit_from_action_menu_keeps_color_tag_and_environment() {
        let mut state = runtime().state;
        state
            .color_tags
            .insert("fixture-profile-02".to_owned(), "blue".to_owned());
        state
            .environment_labels
            .insert("fixture-profile-02".to_owned(), "production".to_owned());
        edit_profile(&mut state, "fixture-profile-02");
        let editor = state.profile_editor.as_ref().expect("saved editor");
        assert_eq!(editor.color_tag.as_deref(), Some("blue"));
        assert_eq!(
            editor.environment,
            profile_form::ProfileEnvironment::Production
        );
    }

    #[test]
    fn duplicate_from_action_menu_opens_prefilled_editor_without_touching_source() {
        let mut runtime = runtime();
        runtime
            .state
            .color_tags
            .insert("fixture-profile-02".to_owned(), "blue".to_owned());
        runtime
            .state
            .environment_labels
            .insert("fixture-profile-02".to_owned(), "production".to_owned());
        let profiles_before = runtime.state.profiles.clone();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item1",
        );
        let editor = runtime
            .state
            .profile_editor
            .as_ref()
            .expect("duplicate editor");
        assert_eq!(editor.form.id, None, "a duplicate gets a fresh identity");
        assert_eq!(editor.form.name, "Demo cluster 02 copy");
        assert_eq!(editor.form.host, "db.example.invalid");
        assert_eq!(editor.form.port, "3306");
        assert_eq!(editor.form.folder, "");
        assert_eq!(editor.color_tag.as_deref(), Some("blue"));
        assert_eq!(
            editor.environment,
            profile_form::ProfileEnvironment::Production
        );
        assert!(editor.form.password.is_empty());
        assert!(
            editor.form.replace_saved_password,
            "the duplicate has no saved credential yet"
        );
        assert_eq!(runtime.state.profiles, profiles_before);
    }

    #[test]
    fn connection_menu_shortcut_targets_the_profile_that_opened_it() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.profile_action_menu_profile_id.as_deref(),
            Some("fixture-profile-02")
        );

        runtime.key(KeyEvent {
            key: Key::Command('e'),
            mods: Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(0.1);
        let editor = runtime.state.profile_editor.as_ref().expect("menu edit");
        assert_eq!(editor.form.id.as_deref(), Some("fixture-profile-02"));
        assert_eq!(runtime.state.profile_action_menu_profile_id, None);
        assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));
    }

    #[test]
    fn mounted_delete_action_arms_confirmation_before_deleting() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item4",
        );
        assert!(
            is_delete_confirmation_armed("fixture-profile-02"),
            "the first Delete click only arms the confirmation"
        );
        assert_eq!(
            runtime.state.profile_action_menu_profile_id.as_deref(),
            Some("fixture-profile-02"),
            "the menu stays open to show the confirm state"
        );
        assert!(runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == "fixture-profile-02"));
        assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item4",
        );
        assert!(!is_delete_confirmation_armed("fixture-profile-02"));
        assert_eq!(runtime.state.profile_action_menu_profile_id, None);
        assert_eq!(runtime.state.profile.as_deref(), Some("fixture-profile-01"));
        assert!(runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == "fixture-profile-02"));
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Failed(message) if message == "The operation could not be completed."
        ));
    }

    #[test]
    fn mounted_delete_cancel_disarms_and_keeps_the_profile() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item4",
        );
        assert!(is_delete_confirmation_armed("fixture-profile-02"));
        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item5",
        );
        assert!(!is_delete_confirmation_armed("fixture-profile-02"));
        assert!(runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == "fixture-profile-02"));
        assert_eq!(
            runtime.state.profile_action_status,
            Status::Idle,
            "cancel must not start a delete"
        );
    }

    #[test]
    fn escape_from_the_armed_menu_disarms_and_closes_it() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item4",
        );
        assert!(is_delete_confirmation_armed("fixture-profile-02"));
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        runtime.frame(0.1);
        assert!(!is_delete_confirmation_armed("fixture-profile-02"));
        assert_eq!(runtime.state.profile_action_menu_profile_id, None);
    }

    #[test]
    fn closing_or_switching_the_action_menu_disarms_the_delete_confirmation() {
        let mut runtime = runtime();
        toggle_menu(
            &mut runtime.state,
            "fixture-profile-02".into(),
            [24.0, 200.0],
        );
        arm_delete_confirmation("fixture-profile-02");
        assert!(is_delete_confirmation_armed("fixture-profile-02"));

        toggle_menu(
            &mut runtime.state,
            "fixture-profile-01".into(),
            [24.0, 260.0],
        );
        assert!(
            !is_delete_confirmation_armed("fixture-profile-02"),
            "opening another profile's menu disarms the first"
        );
        assert_eq!(
            runtime.state.profile_action_menu_profile_id.as_deref(),
            Some("fixture-profile-01")
        );

        arm_delete_confirmation("fixture-profile-01");
        close_menu(&mut runtime.state);
        assert!(!is_delete_confirmation_armed("fixture-profile-01"));
        assert_eq!(runtime.state.profile_action_menu_profile_id, None);
    }

    #[test]
    fn delete_confirmation_is_scoped_to_one_profile() {
        disarm_delete_confirmation();
        arm_delete_confirmation("fixture-profile-02");
        assert!(is_delete_confirmation_armed("fixture-profile-02"));
        assert!(!is_delete_confirmation_armed("fixture-profile-01"));
        disarm_delete_confirmation();
        assert!(!is_delete_confirmation_armed("fixture-profile-02"));
    }

    #[test]
    fn runtime_fake_delete_success_and_failure_are_fenced_and_failure_keeps_data() {
        let mut runtime = runtime();
        runtime.state.saved_session = startup_session::decode_saved_session(Some(
            r#"{"tabs":[{"profileID":"fixture-profile-02","databaseName":"tenant_02","tableName":"events"},{"profileID":"fixture-profile-01","databaseName":null,"tableName":null}],"activeTabIndex":1}"#,
        ));
        runtime
            .state
            .palette_database_catalogs
            .insert("fixture-profile-02".into(), vec!["tenant_02".into()]);
        runtime.state.palette_table_catalogs.insert(
            ("fixture-profile-02".into(), "tenant_02".into()),
            vec!["events".into()],
        );
        runtime.state.palette_open = true;
        runtime.state.palette_loading = true;
        runtime.state.palette_generation = 17;
        runtime.state.palette_layer = command_palette::Layer::BrowseTables {
            database: command_palette::Database {
                profile_id: "fixture-profile-02".into(),
                name: "tenant_02".into(),
            },
        };
        runtime
            .state
            .palette_results
            .items
            .push(command_palette::Item {
                id: "connection:fixture-profile-02".into(),
                title: "Demo cluster 02".into(),
                subtitle: None,
                destination: command_palette::Destination::Connection(command_palette::Profile {
                    id: "fixture-profile-02".into(),
                    name: "Demo cluster 02".into(),
                    host: "db.example.invalid".into(),
                    port: 3306,
                    access_mode: "Read only".into(),
                }),
                recency_rank: None,
                frequency: None,
                search_text: None,
            });
        let before = runtime.state.profiles.len();
        let token = begin_delete(&mut runtime.state, "fixture-profile-02").unwrap();
        let fake = FakeDelete::new(Err("The operation could not be completed.".into()));
        let result = fake.delete_profile("fixture-profile-02".into());
        assert_eq!(
            fake.requested_id.lock().unwrap().as_deref(),
            Some("fixture-profile-02")
        );
        complete_delete(&mut runtime.state, token, result);
        assert_eq!(runtime.state.profiles.len(), before);
        assert!(runtime
            .state
            .quick_connects
            .iter()
            .any(|item| item.profile_id == "fixture-profile-02"));
        assert_eq!(
            runtime.state.saved_session.as_ref().unwrap().tabs[0].profile_id,
            "fixture-profile-02"
        );
        assert!(runtime
            .state
            .palette_database_catalogs
            .contains_key("fixture-profile-02"));
        assert!(runtime
            .state
            .palette_table_catalogs
            .contains_key(&("fixture-profile-02".into(), "tenant_02".into())));
        assert!(runtime
            .state
            .palette_results
            .items
            .iter()
            .any(|item| item.id == "connection:fixture-profile-02"));
        assert!(matches!(
            runtime.state.profile_action_status,
            Status::Failed(_)
        ));

        let token = begin_delete(&mut runtime.state, "fixture-profile-02").unwrap();
        let fake = FakeDelete::new(Ok(true));
        let result = fake.delete_profile("fixture-profile-02".into());
        complete_delete(&mut runtime.state, token, result);
        assert_eq!(runtime.state.profiles.len(), before - 1);
        assert!(runtime
            .state
            .quick_connects
            .iter()
            .all(|item| item.profile_id != "fixture-profile-02"));
        let saved = runtime.state.saved_session.as_ref().unwrap();
        assert!(saved.tabs[0].is_blank());
        assert_eq!(saved.tabs[1].profile_id, "fixture-profile-01");
        assert!(!runtime
            .state
            .palette_database_catalogs
            .contains_key("fixture-profile-02"));
        assert!(!runtime
            .state
            .palette_table_catalogs
            .contains_key(&("fixture-profile-02".into(), "tenant_02".into())));
        assert!(runtime.state.palette_results.items.is_empty());
        assert_eq!(runtime.state.palette_generation, 18);
        assert!(!runtime.state.palette_loading);
        assert_eq!(
            runtime.state.palette_layer,
            command_palette::Layer::Connections
        );
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Succeeded(message) if message == "Deleted Demo cluster 02."
        ));
    }

    #[test]
    fn stale_delete_completion_cannot_remove_a_recreated_same_id_profile() {
        let mut runtime = runtime();
        let token = begin_delete(&mut runtime.state, "fixture-profile-02").unwrap();
        let original = runtime
            .state
            .profiles
            .iter()
            .find(|profile| profile.id == "fixture-profile-02")
            .unwrap()
            .clone();
        profile_saved(&mut runtime.state, &original.id);
        complete_delete(&mut runtime.state, token, Ok(true));
        assert!(runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == original.id));
    }

    #[test]
    fn later_save_runs_after_delete_and_store_and_ui_keep_the_recreated_profile() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let store = MutationStore::new(profile_id, false);
        let mut delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let delete_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        delete.mutation_id = Some(delete_ticket.id());

        // A later save receives a later FIFO slot and only a successful save supersedes delete.
        let save_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        let save_id = save_ticket.id();
        let delete_result = delete_ticket.run_result(|| store.delete_profile(profile_id.into()));
        let saved = save_ticket
            .run_result(|| {
                store.save(profile_id);
                Ok::<_, ()>(
                    runtime
                        .state
                        .profiles
                        .iter()
                        .find(|p| p.id == profile_id)
                        .unwrap()
                        .clone(),
                )
            })
            .unwrap();

        complete_delete(&mut runtime.state, delete, delete_result);
        upsert_imported_profile(&mut runtime.state, save_id, saved);
        assert!(store.contains(profile_id));
        assert!(runtime.state.profiles.iter().any(|p| p.id == profile_id));
    }

    #[test]
    fn earlier_save_then_later_delete_leaves_store_and_ui_deleted_even_if_save_callback_is_late() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let store = MutationStore::new(profile_id, false);
        let save_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        let save_id = save_ticket.id();
        let mut delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let delete_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        delete.mutation_id = Some(delete_ticket.id());

        let saved = save_ticket
            .run_result(|| {
                store.save(profile_id);
                Ok::<_, ()>(
                    runtime
                        .state
                        .profiles
                        .iter()
                        .find(|p| p.id == profile_id)
                        .unwrap()
                        .clone(),
                )
            })
            .unwrap();
        let delete_result = delete_ticket.run_result(|| store.delete_profile(profile_id.into()));
        complete_delete(&mut runtime.state, delete, delete_result);
        upsert_imported_profile(&mut runtime.state, save_id, saved);

        assert!(!store.contains(profile_id));
        assert!(!runtime.state.profiles.iter().any(|p| p.id == profile_id));
    }

    #[test]
    fn failed_delete_preserves_persisted_and_visible_profile() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let store = MutationStore::new(profile_id, true);
        let mut delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let ticket = runtime.state.profile_mutations.enqueue(profile_id);
        delete.mutation_id = Some(ticket.id());
        let result = ticket.run_result(|| store.delete_profile(profile_id.into()));
        complete_delete(&mut runtime.state, delete, result);

        assert!(store.contains(profile_id));
        assert!(runtime.state.profiles.iter().any(|p| p.id == profile_id));
        assert!(matches!(
            runtime.state.profile_action_status,
            Status::Failed(_)
        ));
    }

    #[test]
    fn successful_delete_survives_a_later_failed_delete_callback() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let store = MutationStore::new(profile_id, false);
        let mut first_delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let first_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        first_delete.mutation_id = Some(first_ticket.id());
        let mut second_delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let second_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        second_delete.mutation_id = Some(second_ticket.id());

        let first_result = first_ticket.run_result(|| store.delete_profile(profile_id.into()));
        let second_result = second_ticket.run_result(|| Err::<bool, _>("delete failed".into()));
        assert_eq!(first_result, Ok(true));
        assert!(second_result.is_err());
        assert!(!store.contains(profile_id));

        complete_delete(&mut runtime.state, first_delete, first_result);
        complete_delete(&mut runtime.state, second_delete, second_result);

        assert!(!runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == profile_id));
    }

    #[test]
    fn failed_delete_callback_after_later_success_does_not_change_profile_data() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let mut delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let delete_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        delete.mutation_id = Some(delete_ticket.id());
        let save_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        let saved = runtime
            .state
            .profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .unwrap()
            .clone();

        let delete_result = delete_ticket.run_result(|| Err::<bool, _>("delete failed".into()));
        let save_id = save_ticket.id();
        let saved = save_ticket.run_result(|| Ok::<_, ()>(saved)).unwrap();
        upsert_imported_profile(&mut runtime.state, save_id, saved);
        complete_delete(&mut runtime.state, delete, delete_result);

        assert!(runtime
            .state
            .profiles
            .iter()
            .any(|profile| profile.id == profile_id));
    }

    #[test]
    fn failed_later_save_does_not_leave_a_successful_delete_as_a_ui_phantom() {
        let mut runtime = runtime();
        let profile_id = "fixture-profile-02";
        let store = MutationStore::new(profile_id, false);
        let mut delete = begin_delete(&mut runtime.state, profile_id).unwrap();
        let delete_ticket = runtime.state.profile_mutations.enqueue(profile_id);
        delete.mutation_id = Some(delete_ticket.id());
        let failed_save = runtime.state.profile_mutations.enqueue(profile_id);

        let delete_result = delete_ticket.run_result(|| store.delete_profile(profile_id.into()));
        let save_result: Result<(), &str> = failed_save.run_result(|| Err("save failed"));
        assert!(save_result.is_err());
        complete_delete(&mut runtime.state, delete, delete_result);

        assert!(!store.contains(profile_id));
        assert!(!runtime.state.profiles.iter().any(|p| p.id == profile_id));
    }

    #[test]
    fn mutations_for_different_profiles_do_not_wait_on_each_other() {
        let coordinator = Arc::new(ProfileMutationCoordinator::default());
        let first_profile_ticket = coordinator.enqueue("profile-one");
        let second_profile_ticket = coordinator.enqueue("profile-two");
        let result = second_profile_ticket.run_result(|| Ok::<_, ()>("completed"));
        assert_eq!(result.unwrap(), "completed");
        drop(first_profile_ticket);
    }

    #[test]
    fn reconnect_menu_item_is_mounted_for_the_clicked_profile() {
        let mut runtime = runtime();
        runtime.frame(0.0);
        let row = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("connection-profile-fixture-profile-02"))
            .expect("mounted clicked profile row")
            .rect;
        let point = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        let item = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.key.as_deref() == Some("profile-actions-menu-fixture-profile-02-item3")
            })
            .expect("mounted reconnect action");
        assert_eq!(item.label.as_deref(), Some("Reconnect"));
        assert!(item.rect[0] >= 0.0 && item.rect[1] >= 0.0);

        click(
            &mut runtime,
            "profile-actions-menu-fixture-profile-02-item3",
        );
        assert_eq!(
            runtime.state.profile.as_deref(),
            Some("fixture-profile-01"),
            "the reconnect item must not hit the profile row beneath it"
        );
        assert!(runtime.state.profile_action_status != Status::Idle);
    }

    #[test]
    fn reconnect_dispatches_engine_call_for_the_target_profile_and_reports_status() {
        let mut runtime = runtime();
        let fake = FakeReconnect::new(Ok(()));
        let token = begin_reconnect(&mut runtime.state, "fixture-profile-02").unwrap();
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Working(message) if message.contains("Demo cluster 02")
        ));
        assert_eq!(
            runtime.state.profile_action_menu_profile_id, None,
            "the action menu closes when Reconnect starts"
        );

        let result = fake.reconnect(token.profile_id.clone());
        assert_eq!(
            fake.requested_id.lock().unwrap().as_deref(),
            Some("fixture-profile-02")
        );
        complete_reconnect(&mut runtime.state, token, result);
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Succeeded(message) if message == "Reconnected Demo cluster 02."
        ));
    }

    #[test]
    fn failed_reconnect_reports_failure_without_changing_profiles() {
        let mut runtime = runtime();
        let before = runtime.state.profiles.len();
        let token = begin_reconnect(&mut runtime.state, "fixture-profile-02").unwrap();
        complete_reconnect(
            &mut runtime.state,
            token,
            Err("The operation could not be completed.".into()),
        );
        assert_eq!(runtime.state.profiles.len(), before);
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Failed(message) if message == "The operation could not be completed."
        ));
    }

    #[test]
    fn stale_reconnect_completion_cannot_overwrite_newer_status() {
        let mut runtime = runtime();
        let stale = begin_reconnect(&mut runtime.state, "fixture-profile-02").unwrap();
        let current = begin_reconnect(&mut runtime.state, "fixture-profile-01").unwrap();
        complete_reconnect(&mut runtime.state, stale, Ok(()));
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Working(_)
        ));
        complete_reconnect(&mut runtime.state, current, Ok(()));
        assert!(matches!(
            &runtime.state.profile_action_status,
            Status::Succeeded(message) if message == "Reconnected Demo cluster 01."
        ));
    }

    #[test]
    fn successful_move_updates_only_the_folder() {
        let mut state = connections::fixture_state();
        let original = state
            .profiles
            .iter()
            .find(|profile| profile.id == "fixture-profile-01")
            .unwrap()
            .clone();
        let api = FakeMove::new(true);
        assert!(move_with_fake(
            &mut state,
            "fixture-profile-01",
            Some("Staging".into()),
            &api,
        )
        .is_some());
        let moved = state
            .profiles
            .iter()
            .find(|profile| profile.id == "fixture-profile-01")
            .unwrap();
        assert_eq!(moved.folder.as_deref(), Some("Staging"));
        assert_eq!(moved.name, original.name);
        assert_eq!(moved.host, original.host);
        assert_eq!(moved.port, original.port);
        assert_eq!(moved.username, original.username);
        assert_eq!(moved.access_mode, original.access_mode);
        assert_eq!(moved.tls_mode, original.tls_mode);
        assert_eq!(moved.default_database, original.default_database);
        assert_eq!(moved.engine, original.engine);
        assert_eq!(moved.d1_account_id, original.d1_account_id);
        let request = api.request.lock().unwrap().as_ref().unwrap().clone();
        assert_eq!(request.0, "fixture-profile-01");
        assert_eq!(request.1.as_deref(), Some("Staging"));
        assert!(
            matches!(&state.profile_action_status, Status::Succeeded(message) if message.contains("Staging"))
        );
    }

    #[test]
    fn failed_move_restores_previous_folder_and_reports_failure() {
        let mut state = connections::fixture_state();
        let api = FakeMove::new(false);
        move_with_fake(&mut state, "fixture-profile-05", None, &api);
        let restored = state
            .profiles
            .iter()
            .find(|profile| profile.id == "fixture-profile-05")
            .unwrap();
        assert_eq!(restored.folder.as_deref(), Some("Staging"));
        assert!(
            matches!(&state.profile_action_status, Status::Failed(message) if message == "move failed")
        );
    }

    #[test]
    fn stale_move_completion_cannot_overwrite_a_newer_mutation() {
        let mut state = connections::fixture_state();
        let api = FakeMove::new(true);
        api.move_profile("fixture-profile-01".into(), Some("Staging".into()))
            .unwrap();

        let mut first = begin_move(&mut state, "fixture-profile-01", Some("Staging".into()))
            .expect("first move");
        let first_ticket = state.profile_mutations.enqueue("fixture-profile-01");
        first.mutation_id = Some(first_ticket.id());
        let mut second = begin_move(&mut state, "fixture-profile-01", Some("Production".into()))
            .expect("second move overrides the first");
        let second_ticket = state.profile_mutations.enqueue("fixture-profile-01");
        second.mutation_id = Some(second_ticket.id());

        complete_move(&mut state, first, Ok(()));
        assert_eq!(
            state
                .profiles
                .iter()
                .find(|profile| profile.id == "fixture-profile-01")
                .unwrap()
                .folder
                .as_deref(),
            Some("Production"),
            "a stale completion must not replace the newer optimistic move"
        );
        complete_move(&mut state, second, Ok(()));
        assert_eq!(
            state
                .profiles
                .iter()
                .find(|profile| profile.id == "fixture-profile-01")
                .unwrap()
                .folder
                .as_deref(),
            Some("Production")
        );
    }

    #[test]
    fn begin_move_same_folder_is_a_noop() {
        let mut state = connections::fixture_state();
        let status = state.profile_action_status.clone();
        assert!(begin_move(&mut state, "fixture-profile-01", None).is_none());
        assert_eq!(state.profile_action_status, status);
    }

    fn tab(profile: &str, serial: usize) -> tabs::TabWorkspace {
        let mut workspace = tabs::TabWorkspace::new(|| ("tab-0".into(), "session-0".into()));
        workspace.active_mut().identity.profile_id = Some(profile.into());
        workspace.active_mut().id = format!("tab-{serial}-0");
        workspace.active_mut().session_id = format!("session-{serial}-0");
        workspace
    }

    #[test]
    fn deleting_profile_blanks_only_its_active_and_inactive_tabs() {
        let mut runtime = runtime();
        let mut workspace = tab("fixture-profile-02", 2);
        workspace
            .add_blank(|| ("tab-2-1".into(), "session-2-1".into()))
            .unwrap();
        workspace.active_mut().identity.profile_id = Some("fixture-profile-01".into());
        workspace
            .add_blank(|| ("tab-2-2".into(), "session-2-2".into()))
            .unwrap();
        workspace.active_mut().identity.profile_id = Some("fixture-profile-02".into());
        let original_sessions = workspace
            .tabs()
            .iter()
            .map(|tab| tab.session_id.clone())
            .collect::<Vec<_>>();
        runtime.state.tabs = Some(workspace);
        runtime.state.profile = Some("fixture-profile-02".into());
        runtime.state.quick_connects.push(RecentQuickConnectRecord {
            profile_id: "fixture-profile-02".into(),
            database_name: "tenant_02".into(),
            table_name: "events".into(),
        });
        let token = begin_delete(&mut runtime.state, "fixture-profile-02").unwrap();
        complete_delete(&mut runtime.state, token, Ok(true));
        let tabs = runtime.state.tabs.as_ref().unwrap().tabs();
        assert_eq!(tabs.len(), 3);
        assert!(tabs[0].identity.profile_id.is_none());
        assert_eq!(
            tabs[1].identity.profile_id.as_deref(),
            Some("fixture-profile-01")
        );
        assert!(tabs[2].identity.profile_id.is_none());
        assert_ne!(tabs[0].session_id, original_sessions[0]);
        assert_eq!(tabs[1].session_id, original_sessions[1]);
        assert_ne!(tabs[2].session_id, original_sessions[2]);
        assert_eq!(runtime.state.tabs.as_ref().unwrap().active_index(), 2);
        assert!(runtime.state.profile.is_none());
    }

    fn visual_state(mode: u8) -> State {
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-01".into());
        match mode {
            0 => {
                state.profile_action_menu_profile_id = Some("fixture-profile-02".into());
                state.profile_action_menu_point = Some([24.0, 200.0]);
            }
            1 => {
                state.profile_action_status =
                    Status::Failed("The operation could not be completed.".into())
            }
            _ => state.profile_action_status = Status::Succeeded("Deleted Demo cluster 02.".into()),
        }
        state
    }

    fn visual_menu() -> State {
        visual_state(0)
    }
    fn visual_error() -> State {
        visual_state(1)
    }
    fn visual_success() -> State {
        visual_state(2)
    }

    #[test]
    fn mounted_profile_action_pngs_and_trees_fit_reference_sizes() {
        use rune::tooling::{headless, Args};
        let artifact_dir = std::env::temp_dir().join("mydbms-profile-actions-visual-qa");
        std::fs::create_dir_all(&artifact_dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            for (suffix, factory) in [
                ("menu", visual_menu as fn() -> State),
                ("error", visual_error as fn() -> State),
                ("success", visual_success as fn() -> State),
            ] {
                let mut runtime = Runtime::new(
                    factory(),
                    crate::view,
                    (width as f32, height as f32),
                    Env::new(true, 1.0),
                );
                runtime.frame(0.0);
                let elements = runtime.elements();
                let tree = elements
                    .iter()
                    .cloned()
                    .into_iter()
                    .filter(|element| {
                        element.key.as_deref().is_some_and(|key| {
                            key.starts_with("connection-profile-")
                                || key.starts_with("profile-actions-menu-")
                                || key.starts_with("profile-action-status-")
                        })
                    })
                    .map(|element| {
                        format!("{:?} {:?} {:?}", element.key, element.text, element.rect)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if suffix != "menu" {
                    let status = elements
                        .iter()
                        .find(|element| {
                            element
                                .key
                                .as_deref()
                                .is_some_and(|key| key.starts_with("profile-action-status-"))
                        })
                        .expect("mounted profile action status");
                    let scroll = elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some("connection-sidebar-scroll"))
                        .expect("mounted scroll viewport");
                    let overlaps = status.rect[0] < scroll.rect[0] + scroll.rect[2]
                        && scroll.rect[0] < status.rect[0] + status.rect[2]
                        && status.rect[1] < scroll.rect[1] + scroll.rect[3]
                        && scroll.rect[1] < status.rect[1] + status.rect[3];
                    assert!(
                        !overlaps,
                        "{suffix} status {:?} overlaps visible profile list {:?} at {width}x{height}",
                        status.rect, scroll.rect
                    );
                    assert!(status.rect[1] + status.rect[3] <= height as f32);
                }
                let stem = format!("profile-actions-{suffix}-{width}x{height}");
                std::fs::write(artifact_dir.join(format!("{stem}.tree.txt")), &tree).unwrap();
                let path = artifact_dir.join(format!("{stem}.png"));
                let spec = AppSpec::new(
                    "MyDBMS Rune connection actions",
                    (width as f32, height as f32),
                    factory,
                    crate::view,
                );
                let args = Args::parse_from(vec![
                    "rune".into(),
                    "--scale".into(),
                    "1".into(),
                    "--snap".into(),
                    path.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0".into(),
                ]);
                headless(App::new(spec).windowless(), args);
                let png = std::fs::read(&path).expect("profile action PNG");
                assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
                assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
                assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
                match suffix {
                    "menu" => assert!(tree.contains("profile-actions-menu-fixture-profile-02")),
                    "error" => assert!(tree.contains("profile-action-status-error")),
                    _ => assert!(tree.contains("profile-action-status-success")),
                }
            }
        }
    }

    #[test]
    fn mutation_tickets_serialize_work_and_only_success_records_a_latest_id() {
        let coordinator = Arc::new(ProfileMutationCoordinator::default());
        let first = coordinator.enqueue("p");
        let second = coordinator.enqueue("p");
        let third = coordinator.enqueue("other");
        assert!(first.id() < second.id());
        assert_eq!(coordinator.latest_successful("p"), None);

        let ran = Arc::new(Mutex::new(Vec::new()));
        let first_seen = ran.clone();
        let first_id = first.id();
        let first_thread = std::thread::spawn(move || {
            first
                .run_result(|| {
                    std::thread::sleep(Duration::from_millis(20));
                    first_seen.lock().unwrap().push(1);
                    Ok::<_, ()>(())
                })
                .unwrap();
        });
        let second_seen = ran.clone();
        second
            .run_result(|| {
                second_seen.lock().unwrap().push(2);
                Ok::<_, ()>(())
            })
            .unwrap();
        first_thread.join().unwrap();
        assert_eq!(*ran.lock().unwrap(), vec![1, 2], "FIFO order is preserved");
        let latest = coordinator
            .latest_successful("p")
            .expect("a successful ticket is recorded");
        assert!(latest >= first_id);

        let failed = coordinator.enqueue("p");
        assert!(failed.run_result(|| Err::<(), _>("nope")).is_err());
        assert_eq!(coordinator.latest_successful("p"), Some(latest));

        let queued = coordinator.enqueue("p");
        let later = coordinator.enqueue("p");
        drop(later);
        assert!(queued.run_result(|| Ok::<_, ()>(())).is_ok());
        assert_eq!(coordinator.latest_successful("other"), None);
        drop(third);
    }

    #[test]
    fn upsert_only_applies_the_latest_successful_mutation() {
        let mut state = connections::fixture_state();
        let ticket = state.profile_mutations.enqueue("fixture-profile-02");
        let mutation_id = ticket.id();
        let saved = state
            .profiles
            .iter()
            .find(|profile| profile.id == "fixture-profile-02")
            .cloned()
            .unwrap();
        upsert_imported_profile(&mut state, mutation_id, saved.clone());
        assert!(
            state
                .profile_mutations
                .latest_successful("fixture-profile-02")
                .is_none(),
            "an unrun ticket must not authorize an upsert"
        );
        ticket.run_result(|| Ok::<_, ()>(())).unwrap();
        let mut renamed = saved.clone();
        renamed.name = "Renamed via import".into();
        upsert_imported_profile(&mut state, mutation_id, renamed);
        assert!(state
            .profiles
            .iter()
            .any(|profile| profile.name == "Renamed via import"));
        upsert_imported_profile(&mut state, mutation_id + 1, saved);
        assert!(state
            .profiles
            .iter()
            .any(|profile| profile.name == "Renamed via import"));
    }

    #[test]
    fn ffi_delete_and_reconnect_adapters_redact_engine_errors() {
        let directory =
            std::env::temp_dir().join(format!("mydbms-profile-actions-ffi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let engine = ExplorerEngine::open(
            directory
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("an isolated private state database opens");
        let delete = FfiDeleteProfileApi::new(engine.clone());
        assert!(!delete.delete_profile("not-a-profile".into()).unwrap());
        assert_eq!(
            delete.delete_profile(String::new()).unwrap_err(),
            "The operation could not be completed."
        );
        let reconnect = FfiReconnectApi::new(engine);
        assert_eq!(
            reconnect.reconnect(String::new()).unwrap_err(),
            "The operation could not be completed."
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[derive(Default)]
    struct StatusHost {
        status: Status,
    }

    fn status_view_fn(host: &StatusHost, cx: &mut rune::Cx<StatusHost>) -> rune::El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        status_view(
            &State {
                profile_action_status: host.status.clone(),
                ..State::default()
            },
            &kit,
        )
        .unwrap_or_else(rune::el)
    }

    #[test]
    fn status_view_maps_every_status_to_a_stable_key() {
        for (status, key, text) in [
            (Status::Idle, None, None),
            (
                Status::Working("Deleting…".into()),
                Some("profile-action-status-working"),
                Some("Deleting…"),
            ),
            (
                Status::Succeeded("Deleted.".into()),
                Some("profile-action-status-success"),
                Some("Deleted."),
            ),
            (
                Status::Failed("Nope".into()),
                Some("profile-action-status-error"),
                Some("Nope"),
            ),
        ] {
            let mut runtime = Runtime::new(
                StatusHost { status },
                status_view_fn,
                (900.0, 620.0),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert_eq!(
                elements.first().and_then(|element| element.key.as_deref()),
                key,
                "stable key for mounted status"
            );
            assert_eq!(
                elements.first().and_then(|element| element.text.as_deref()),
                text
            );
        }
    }

    #[test]
    fn palette_helpers_ignore_unrelated_destinations_and_layers() {
        let database = command_palette::Database {
            profile_id: "p".into(),
            name: "db".into(),
        };
        let table = command_palette::Table {
            database: database.clone(),
            name: "t".into(),
        };
        for layer in [
            command_palette::Layer::Default,
            command_palette::Layer::Connections,
            command_palette::Layer::RecentTables,
            command_palette::Layer::Databases,
            command_palette::Layer::Actions,
            command_palette::Layer::Objects,
            command_palette::Layer::BrowseDatabases {
                profile_id: "other".into(),
            },
            command_palette::Layer::BrowseTables {
                database: command_palette::Database {
                    profile_id: "other".into(),
                    name: "db".into(),
                },
            },
        ] {
            assert!(!palette_layer_uses_profile(&layer, "p"));
        }
        assert!(palette_layer_uses_profile(
            &command_palette::Layer::BrowseDatabases {
                profile_id: "p".into()
            },
            "p"
        ));
        assert!(palette_layer_uses_profile(
            &command_palette::Layer::BrowseTables {
                database: database.clone()
            },
            "p"
        ));
        assert!(palette_layer_uses_profile(
            &command_palette::Layer::Tables {
                database: database.clone()
            },
            "p"
        ));

        for destination in [
            command_palette::Destination::Connection(command_palette::Profile {
                id: "other".into(),
                name: "n".into(),
                host: "h".into(),
                port: 3306,
                access_mode: "Read only".into(),
            }),
            command_palette::Destination::Database(command_palette::Database {
                profile_id: "other".into(),
                name: "db".into(),
            }),
            command_palette::Destination::Table(command_palette::Table {
                database: command_palette::Database {
                    profile_id: "other".into(),
                    name: "db".into(),
                },
                name: "t".into(),
            }),
            command_palette::Destination::RecentDestination {
                table: command_palette::Table {
                    database: command_palette::Database {
                        profile_id: "other".into(),
                        name: "db".into(),
                    },
                    name: "t".into(),
                },
                context_id: "c".into(),
            },
            command_palette::Destination::LoadDatabaseCatalog {
                profile_id: "other".into(),
            },
            command_palette::Destination::LoadTableCatalog(command_palette::Database {
                profile_id: "other".into(),
                name: "db".into(),
            }),
            command_palette::Destination::SavedSnippet {
                id: "s".into(),
                name: "s".into(),
                sql: "SELECT 1".into(),
            },
            command_palette::Destination::Tab {
                context_id: "c".into(),
                title: "t".into(),
            },
            command_palette::Destination::Action(command_palette::Action::NewTab),
        ] {
            assert!(
                !destination_uses_profile(&destination, "p"),
                "unrelated destination must stay: {destination:?}"
            );
        }
        assert!(destination_uses_profile(
            &command_palette::Destination::Database(database.clone()),
            "p"
        ));
        assert!(destination_uses_profile(
            &command_palette::Destination::Table(table.clone()),
            "p"
        ));
        assert!(destination_uses_profile(
            &command_palette::Destination::RecentDestination {
                table,
                context_id: "c".into()
            },
            "p"
        ));
        assert!(destination_uses_profile(
            &command_palette::Destination::LoadDatabaseCatalog {
                profile_id: "p".into()
            },
            "p"
        ));
        assert!(destination_uses_profile(
            &command_palette::Destination::LoadTableCatalog(database),
            "p"
        ));
    }

    #[test]
    fn reconnect_and_delete_without_an_engine_fail_without_mutating_profiles() {
        let mut state = connections::fixture_state();
        state.engine = None;
        let before = state.profiles.len();
        request_reconnect(&mut state, "fixture-profile-02", &mut Tx::default());
        assert_eq!(state.profiles.len(), before);
        assert!(matches!(state.profile_action_status, Status::Failed(_)));
        request_delete(&mut state, "fixture-profile-02", &mut Tx::default());
        assert_eq!(state.profiles.len(), before);
        assert!(matches!(state.profile_action_status, Status::Failed(_)));
        assert!(begin_reconnect(&mut state, "missing").is_none());
        assert!(begin_delete(&mut state, "missing").is_none());
    }

    #[test]
    fn completion_is_fenced_by_generation_revision_and_later_success() {
        let mut state = connections::fixture_state();
        let reconnect = begin_reconnect(&mut state, "fixture-profile-02").unwrap();
        let stale = ReconnectToken {
            display_generation: reconnect.display_generation.wrapping_sub(1),
            ..reconnect.clone()
        };
        complete_reconnect(&mut state, stale, Ok(()));
        assert!(matches!(state.profile_action_status, Status::Working(_)));
        complete_reconnect(&mut state, reconnect.clone(), Err("offline".into()));
        assert_eq!(
            state.profile_action_status,
            Status::Failed("offline".into())
        );
        complete_reconnect(&mut state, reconnect, Ok(()));
        assert_eq!(
            state.profile_action_status,
            Status::Succeeded("Reconnected Demo cluster 02.".into())
        );

        let mut state = connections::fixture_state();
        let before = state.profiles.len();
        let token = begin_delete(&mut state, "fixture-profile-02").unwrap();
        let stale_revision = DeleteToken {
            profile_revision: token.profile_revision.wrapping_add(1),
            ..token.clone()
        };
        complete_delete(&mut state, stale_revision, Ok(true));
        assert_eq!(
            state.profiles.len(),
            before,
            "a stale revision cannot delete"
        );
        let stale_generation = DeleteToken {
            operation_generation: token.operation_generation.wrapping_sub(1),
            ..token.clone()
        };
        complete_delete(&mut state, stale_generation, Ok(true));
        assert_eq!(
            state.profiles.len(),
            before,
            "a stale generation cannot delete"
        );
        complete_delete(&mut state, token, Ok(true));
        assert!(!state
            .profiles
            .iter()
            .any(|profile| profile.id == "fixture-profile-02"));
    }
}

pub fn toggle_menu(state: &mut State, profile_id: String, point: [f32; 2]) {
    disarm_delete_confirmation();
    let open = state.profile_action_menu_profile_id.as_deref() != Some(profile_id.as_str());
    state.profile_action_menu_profile_id = open.then_some(profile_id);
    state.profile_action_menu_point = open.then_some(point);
}

pub fn close_menu(state: &mut State) {
    disarm_delete_confirmation();
    state.profile_action_menu_profile_id = None;
    state.profile_action_menu_point = None;
}

/// Opens the saved record named by the action, without selecting it for browse.
pub fn edit_profile(state: &mut State, profile_id: &str) {
    let Some(profile) = state
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .cloned()
    else {
        return;
    };
    state.profile_action_menu_profile_id = None;
    state.profile_action_status = Status::Idle;
    state.quick_connect_pending = None;
    next_generation(&mut state.quick_connect_generation);
    crate::populate_profile_editor(state, &profile);
}

/// Opens a new-profile draft prefilled from the saved record named by the
/// action. The source profile is never selected, connected or modified.
pub fn duplicate_profile(state: &mut State, profile_id: &str) {
    let Some(profile) = state
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .cloned()
    else {
        return;
    };
    state.profile_action_menu_profile_id = None;
    state.profile_action_status = Status::Idle;
    state.quick_connect_pending = None;
    next_generation(&mut state.quick_connect_generation);
    crate::populate_duplicate_profile_editor(state, &profile);
}

#[cfg(test)]
pub fn profile_saved(state: &mut State, profile_id: &str) {
    let revision = state
        .profile_revisions
        .entry(profile_id.to_owned())
        .or_default();
    *revision = revision.wrapping_add(1);
    let generation = state
        .profile_delete_generation
        .entry(profile_id.to_owned())
        .or_default();
    *generation = generation.wrapping_add(1);
}

pub fn upsert_imported_profile(
    state: &mut State,
    mutation_id: u64,
    saved: ConnectionProfileRecord,
) {
    if state.profile_mutations.latest_successful(&saved.id) == Some(mutation_id) {
        crate::upsert_profile(&mut state.profiles, saved);
    }
}

pub fn begin_delete(state: &mut State, profile_id: &str) -> Option<DeleteToken> {
    let profile = state.profiles.iter().find(|p| p.id == profile_id)?;
    let profile_name = profile.name.clone();
    let operation_generation = {
        let generation = state
            .profile_delete_generation
            .entry(profile_id.to_owned())
            .or_default();
        *generation = generation.wrapping_add(1);
        *generation
    };
    state.profile_action_generation = state.profile_action_generation.wrapping_add(1);
    let display_generation = state.profile_action_generation;
    state.profile_action_status = Status::Working(format!("Deleting {profile_name}…"));
    state.profile_action_menu_profile_id = None;
    Some(DeleteToken {
        profile_id: profile_id.to_owned(),
        profile_name,
        operation_generation,
        display_generation,
        profile_revision: *state.profile_revisions.get(profile_id).unwrap_or(&0),
        mutation_id: None,
    })
}

pub fn request_delete(state: &mut State, profile_id: &str, _tx: &mut Tx) {
    let Some(mut token) = begin_delete(state, profile_id) else {
        return;
    };
    let Some(engine) = state.engine.clone() else {
        complete_delete(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone()))
    else {
        complete_delete(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    let ticket = state.profile_mutations.enqueue(profile_id);
    token.mutation_id = Some(ticket.id());
    dispatch_delete(
        token,
        Arc::new(FfiDeleteProfileApi::new(engine)),
        handle,
        ticket,
    );
}

fn dispatch_delete(
    token: DeleteToken,
    api: Arc<dyn DeleteProfileApi>,
    handle: rune::AppHandle<State>,
    ticket: ProfileMutationTicket,
) {
    std::thread::spawn(move || {
        let result = ticket.run_result(|| api.delete_profile(token.profile_id.clone()));
        handle.update(move |state, _| complete_delete(state, token, result));
    });
}

pub fn complete_delete(state: &mut State, token: DeleteToken, result: Result<bool, String>) {
    let latest_successful = state.profile_mutations.latest_successful(&token.profile_id);
    if token
        .mutation_id
        .is_some_and(|id| latest_successful.is_some_and(|latest| latest > id))
    {
        return;
    }
    let is_latest_successful_mutation =
        token.mutation_id.is_some() && token.mutation_id == latest_successful;
    if state
        .profile_delete_generation
        .get(&token.profile_id)
        .copied()
        != Some(token.operation_generation)
        && !is_latest_successful_mutation
    {
        return;
    }
    if state
        .profile_revisions
        .get(&token.profile_id)
        .copied()
        .unwrap_or(0)
        != token.profile_revision
        || !state.profiles.iter().any(|p| p.id == token.profile_id)
    {
        return;
    }
    match result {
        Err(message) => {
            if state.profile_action_generation == token.display_generation {
                state.profile_action_status = Status::Failed(message);
            }
        }
        Ok(_deleted) => {
            clear_deleted_profile_contexts(state, &token.profile_id);
            state.profiles.retain(|p| p.id != token.profile_id);
            state.color_tags.remove(&token.profile_id);
            state.environment_labels.remove(&token.profile_id);
            state
                .quick_connects
                .retain(|q| q.profile_id != token.profile_id);
            if let Some(session) = state.saved_session.as_mut() {
                session.clear_missing_profiles(|id| id != token.profile_id);
            }
            state.palette_database_catalogs.remove(&token.profile_id);
            state
                .palette_table_catalogs
                .retain(|(profile_id, _), _| profile_id != &token.profile_id);
            state
                .palette_results
                .items
                .retain(|item| !destination_uses_profile(&item.destination, &token.profile_id));
            if palette_layer_uses_profile(&state.palette_layer, &token.profile_id) {
                next_generation(&mut state.palette_generation);
                state.palette_loading = false;
                state.palette_error = None;
            }
            if state.palette_open
                && palette_layer_uses_profile(&state.palette_layer, &token.profile_id)
            {
                state.palette_layer = command_palette::Layer::Connections;
            }
            state.profile_revisions.remove(&token.profile_id);
            state.profile_delete_generation.remove(&token.profile_id);
            if state.profile_action_generation == token.display_generation {
                state.profile_action_status =
                    Status::Succeeded(format!("Deleted {}.", token.profile_name));
            }
        }
    }
}

fn palette_layer_uses_profile(layer: &command_palette::Layer, profile_id: &str) -> bool {
    use command_palette::Layer;
    match layer {
        Layer::BrowseDatabases { profile_id: id } => id == profile_id,
        Layer::BrowseTables { database } | Layer::Tables { database } => {
            database.profile_id == profile_id
        }
        _ => false,
    }
}

fn destination_uses_profile(destination: &command_palette::Destination, profile_id: &str) -> bool {
    use command_palette::Destination;
    match destination {
        Destination::Connection(profile) => profile.id == profile_id,
        Destination::Database(database) => database.profile_id == profile_id,
        Destination::Table(table) | Destination::RecentDestination { table, .. } => {
            table.database.profile_id == profile_id
        }
        Destination::LoadDatabaseCatalog { profile_id: id } => id == profile_id,
        Destination::LoadTableCatalog(database) => database.profile_id == profile_id,
        // Snippets are user-authored preferences, not bound to one connection.
        Destination::SavedSnippet { .. } => false,
        Destination::Tab { .. } | Destination::Action(_) => false,
    }
}

fn clear_deleted_profile_contexts(state: &mut State, profile_id: &str) {
    let affected_tab_ids = state
        .tabs
        .as_ref()
        .map(|tabs| {
            tabs.tabs()
                .iter()
                .filter(|tab| tab.identity.profile_id.as_deref() == Some(profile_id))
                .map(|tab| tab.id.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for tab_id in &affected_tab_ids {
        state.query_tab_runtime.remove(tab_id);
        state.browse_presentation.reset_tab(tab_id);
        state.browse_refresh.dispose_tab(tab_id);
    }
    let mut tab_sequence = state.tab_sequence;
    if let Some(tabs) = state.tabs.as_mut() {
        let active_index = tabs.active_index();
        let tab_count = tabs.tabs().len();
        for index in 0..tab_count {
            if tabs.select(index).is_ok()
                && tabs.active().identity.profile_id.as_deref() == Some(profile_id)
            {
                tab_sequence = tab_sequence.wrapping_add(1);
                let session_id = format!("rune-tab-session-{tab_sequence}");
                let active = tabs.active_mut();
                active.session_id = session_id;
                active.identity = tabs::TabIdentity::default();
                active.initial_request = None;
                active
                    .table_ui
                    .retain(|(key, _)| key.profile_id != profile_id);
            }
        }
        let _ = tabs.select(active_index);
    }
    state.tab_sequence = tab_sequence;
    if state.profile.as_deref() == Some(profile_id) {
        return_to_connections(state);
    }
    tabs_host::navigation_changed(state);
    if state
        .quick_connect_pending
        .as_ref()
        .is_some_and(|target| target.profile_id == profile_id)
    {
        next_generation(&mut state.quick_connect_generation);
        state.quick_connect_pending = None;
        state.loading = false;
    }
    if state
        .query_context_key
        .as_ref()
        .is_some_and(|key| key.0 == profile_id)
    {
        invalidate_query_context(state);
    }
    state.profile_action_menu_profile_id = None;
}

pub fn begin_reconnect(state: &mut State, profile_id: &str) -> Option<ReconnectToken> {
    let profile = state.profiles.iter().find(|p| p.id == profile_id)?;
    let profile_name = profile.name.clone();
    state.profile_action_generation = state.profile_action_generation.wrapping_add(1);
    state.profile_action_status = Status::Working(format!("Reconnecting {profile_name}…"));
    state.profile_action_menu_profile_id = None;
    Some(ReconnectToken {
        profile_id: profile_id.to_owned(),
        profile_name,
        display_generation: state.profile_action_generation,
    })
}

pub fn request_reconnect(state: &mut State, profile_id: &str, _tx: &mut Tx) {
    reconnect_profile(state, profile_id);
}

/// Reconnect without a `Tx`, for callers that only own host state (the command
/// palette). Same dispatch as [`request_reconnect`].
pub fn reconnect_profile(state: &mut State, profile_id: &str) {
    let Some(token) = begin_reconnect(state, profile_id) else {
        return;
    };
    let Some(engine) = state.engine.clone() else {
        complete_reconnect(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone()))
    else {
        complete_reconnect(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    dispatch_reconnect(token, Arc::new(FfiReconnectApi::new(engine)), handle);
}

fn dispatch_reconnect(
    token: ReconnectToken,
    api: Arc<dyn ReconnectApi>,
    handle: rune::AppHandle<State>,
) {
    std::thread::spawn(move || {
        let result = api.reconnect(token.profile_id.clone());
        handle.update(move |state, _| complete_reconnect(state, token, result));
    });
}

pub fn complete_reconnect(state: &mut State, token: ReconnectToken, result: Result<(), String>) {
    if state.profile_action_generation != token.display_generation {
        return;
    }
    state.profile_action_status = match result {
        Ok(()) => Status::Succeeded(format!("Reconnected {}.", token.profile_name)),
        Err(message) => Status::Failed(message),
    };
}

#[cfg(test)]
thread_local! {
    static MOVE_REQUESTS: std::cell::RefCell<Vec<(String, Option<String>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn clear_move_requests() {
    MOVE_REQUESTS.with(|requests| requests.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn move_requests() -> Vec<(String, Option<String>)> {
    MOVE_REQUESTS.with(|requests| requests.borrow().clone())
}

#[cfg(test)]
fn observe_move_request(profile_id: &str, target: &Option<String>) {
    MOVE_REQUESTS.with(|requests| {
        requests
            .borrow_mut()
            .push((profile_id.to_owned(), target.clone()))
    });
}

fn normalized_folder(folder: Option<&str>) -> Option<String> {
    folder
        .map(str::trim)
        .filter(|folder| !folder.is_empty())
        .map(str::to_owned)
}

/// Begin a folder move. The visible record is updated optimistically; the
/// previous folder is retained in the token so a failure can restore it.
pub fn begin_move(
    state: &mut State,
    profile_id: &str,
    target_folder: Option<String>,
) -> Option<MoveToken> {
    let profile = state.profiles.iter().find(|p| p.id == profile_id)?;
    let previous_folder = normalized_folder(profile.folder.as_deref());
    if previous_folder == target_folder {
        return None;
    }
    #[cfg(test)]
    observe_move_request(profile_id, &target_folder);
    let profile_name = profile.name.clone();
    let profile_revision = state
        .profile_revisions
        .get(profile_id)
        .copied()
        .unwrap_or(0);
    let operation_generation = {
        let generation = state
            .profile_move_generation
            .entry(profile_id.to_owned())
            .or_default();
        *generation = generation.wrapping_add(1);
        *generation
    };
    state.profile_action_generation = state.profile_action_generation.wrapping_add(1);
    let display_generation = state.profile_action_generation;
    let destination = target_folder.as_deref().unwrap_or(connections::ROOT_GROUP);
    state.profile_action_status =
        Status::Working(format!("Moving {profile_name} to {destination}…"));
    state.profile_action_menu_profile_id = None;
    state.folder_color_menu = None;
    if let Some(profile) = state.profiles.iter_mut().find(|p| p.id == profile_id) {
        profile.folder = target_folder.clone();
    }
    Some(MoveToken {
        profile_id: profile_id.to_owned(),
        profile_name,
        target_folder,
        previous_folder,
        display_generation,
        operation_generation,
        profile_revision,
        mutation_id: None,
    })
}

/// Persist only the folder through the dedicated engine update, so the
/// credential, transport settings and cached explorer state stay untouched.
pub fn request_move(
    state: &mut State,
    profile_id: &str,
    target_folder: Option<String>,
    _tx: &mut Tx,
) {
    let Some(mut token) = begin_move(state, profile_id, target_folder) else {
        return;
    };
    let Some(engine) = state.engine.clone() else {
        complete_move(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    let Some(handle) = crate::active_handle() else {
        complete_move(
            state,
            token,
            Err("The operation could not be completed.".into()),
        );
        return;
    };
    let ticket = state.profile_mutations.enqueue(profile_id);
    token.mutation_id = Some(ticket.id());
    dispatch_move(
        token,
        Arc::new(FfiMoveProfileApi::new(engine)),
        handle,
        ticket,
    );
}

fn dispatch_move(
    token: MoveToken,
    api: Arc<dyn MoveProfileApi>,
    handle: rune::AppHandle<State>,
    ticket: ProfileMutationTicket,
) {
    let profile_id = token.profile_id.clone();
    let folder = token.target_folder.clone();
    std::thread::spawn(move || {
        let result = ticket.run_result(|| api.move_profile(profile_id, folder));
        handle.update(move |state, _| complete_move(state, token, result));
    });
}

/// Land a move completion. A superseded generation, revision, or later
/// successful mutation cannot change a folder after a newer move began.
pub fn complete_move(state: &mut State, token: MoveToken, result: Result<(), String>) {
    if state
        .profile_move_generation
        .get(&token.profile_id)
        .copied()
        != Some(token.operation_generation)
    {
        return;
    }
    if state
        .profile_revisions
        .get(&token.profile_id)
        .copied()
        .unwrap_or(0)
        != token.profile_revision
    {
        return;
    }
    let latest_successful = state.profile_mutations.latest_successful(&token.profile_id);
    if token
        .mutation_id
        .is_some_and(|id| latest_successful.is_some_and(|latest| latest > id))
    {
        return;
    }
    match result {
        Ok(()) => {
            if let Some(profile) = state.profiles.iter_mut().find(|p| p.id == token.profile_id) {
                profile.folder = token.target_folder.clone();
            }
            if state.profile_action_generation == token.display_generation {
                let destination = token
                    .target_folder
                    .as_deref()
                    .unwrap_or(connections::ROOT_GROUP);
                state.profile_action_status =
                    Status::Succeeded(format!("Moved {} to {}.", token.profile_name, destination));
            }
        }
        Err(message) => {
            if let Some(profile) = state.profiles.iter_mut().find(|p| p.id == token.profile_id) {
                profile.folder = token.previous_folder.clone();
            }
            if state.profile_action_generation == token.display_generation {
                state.profile_action_status = Status::Failed(message);
            }
        }
    }
}

/// Mounts the standard connection context menu at the press point. Items keep
/// the source profile ID, so acting on a row never selects it for browsing.
pub fn menu(profile_id: &str, point: [f32; 2], kit: &Kit, layer: &mut Vec<rune::El>) {
    let edit_id = profile_id.to_owned();
    let duplicate_id = profile_id.to_owned();
    let reconnect_id = profile_id.to_owned();
    let delete_id = profile_id.to_owned();
    let mut menu = Menu::new(format!("profile-actions-menu-{profile_id}"))
        .at(point[0], point[1])
        .open(true)
        .min_width(220.0)
        .item(MenuItem::new("Edit Connection").shortcut("⌘E").on_select(
            move |state: &mut State| {
                close_menu(state);
                edit_profile(state, &edit_id);
            },
        ))
        .item(
            MenuItem::new("Duplicate Connection")
                .shortcut("⌘⇧D")
                .on_select(move |state: &mut State| {
                    close_menu(state);
                    duplicate_profile(state, &duplicate_id);
                }),
        )
        .separator()
        .item(MenuItem::new("Reconnect").shortcut("⌘R").on_select_tx(
            move |state: &mut State, tx| {
                close_menu(state);
                request_reconnect(state, &reconnect_id, tx);
            },
        ));
    if is_delete_confirmation_armed(profile_id) {
        menu = menu
            .item(
                MenuItem::new("Confirm delete")
                    .shortcut("⌘⌫")
                    .danger(true)
                    .on_select_tx(move |state: &mut State, tx| {
                        close_menu(state);
                        request_delete(state, &delete_id, tx);
                    }),
            )
            .item(MenuItem::new("Cancel").on_select(|_state: &mut State| {
                disarm_delete_confirmation();
            }));
    } else {
        menu = menu.item(
            MenuItem::new("Delete Connection")
                .shortcut("⌘⌫")
                .danger(true)
                .on_select(move |_state: &mut State| {
                    arm_delete_confirmation(&delete_id);
                }),
        );
    }
    let menu = menu.on_close(close_menu);
    let _ = menu.build(kit, layer);
    // Key events bubble from the focused menu surface to this anchor, so the
    // shortcut hints also work while the modal menu owns the keyboard.
    if let Some(anchor) = layer.pop() {
        let shortcut_id = profile_id.to_owned();
        layer.push(anchor.on_key(move |state: &mut State, event, tx| {
            menu_shortcut(state, event, tx, &shortcut_id)
        }));
    }
}

fn menu_shortcut(state: &mut State, event: &rune::KeyEvent, tx: &mut Tx, profile_id: &str) -> bool {
    let action = if event.mods.cmd && !event.mods.shift && event.is_command('e') {
        Some('e')
    } else if event.mods.cmd && event.mods.shift && event.is_command('d') {
        Some('d')
    } else if event.mods.cmd && !event.mods.shift && event.is_command('r') {
        Some('r')
    } else if event.mods.cmd && matches!(event.key, rune::Key::Backspace) {
        Some('x')
    } else {
        None
    };
    match action {
        Some('e') => {
            close_menu(state);
            edit_profile(state, profile_id);
            true
        }
        Some('d') => {
            close_menu(state);
            duplicate_profile(state, profile_id);
            true
        }
        Some('r') => {
            close_menu(state);
            request_reconnect(state, profile_id, tx);
            true
        }
        Some('x') => {
            if is_delete_confirmation_armed(profile_id) {
                close_menu(state);
                request_delete(state, profile_id, tx);
            } else {
                arm_delete_confirmation(profile_id);
            }
            true
        }
        _ => false,
    }
}

pub fn status_view(state: &State, kit: &Kit) -> Option<rune::El> {
    match &state.profile_action_status {
        Status::Idle => None,
        Status::Working(message) => Some(
            text(message.clone())
                .key("profile-action-status-working")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        ),
        Status::Succeeded(message) => Some(
            text(message.clone())
                .key("profile-action-status-success")
                .font(kit.ty.small)
                .color(kit.c.success.fg),
        ),
        Status::Failed(message) => Some(
            text(message.clone())
                .key("profile-action-status-error")
                .font(kit.ty.small)
                .color(kit.c.danger.fg),
        ),
    }
}

#[allow(dead_code)]
fn _profile_record_is_typed(_: &ConnectionProfileRecord) {}
