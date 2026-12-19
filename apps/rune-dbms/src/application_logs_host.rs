//! Worker-backed host adapter for the Swift `ApplicationLogSnapshot` workflow.
//! The Diagnostics owner retains this state, renders [`view`], and drains its
//! effects on workers. The application chooser uses Rune's native folder dialog
//! rooted at `/Applications` to select an `.app` bundle.

use super::application_logs;
use rune::{row, text, Cx, El, FileDialogOptions, PopupItem, PopupMenu, Tx};
use rune_kit::{Button, ButtonVariant, Kit};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const APP_CHOOSER_TITLE: &str = "Choose an App for MyDBMS Logs";
const APP_CHOOSER_MESSAGE: &str = "Choose Cursor, Zed, TextEdit, or another text editor.";
const SNAPSHOT_FAILED: &str = "The application log snapshot could not be created.";
const OPEN_FAILED: &str = "The application log snapshot could not be opened.";
const REVEAL_FAILED: &str = "The application log folder could not be revealed.";
const CHOOSER_FAILED: &str = "Could not open the application chooser.";

/// The small injectable boundary used by the host and by focused tests.
pub trait SnapshotService: Send + Sync + 'static {
    fn create(&self) -> Result<PathBuf, application_logs::ApplicationLogError>;
    fn open(
        &self,
        snapshot: &Path,
        application: Option<&Path>,
    ) -> Result<(), application_logs::ApplicationLogError>;
    fn reveal_folder(&self) -> Result<(), application_logs::ApplicationLogError>;
}

impl<F, P> SnapshotService for application_logs::ApplicationLogSnapshot<F, P>
where
    F: application_logs::LogFileSystem + 'static,
    P: application_logs::LogProcessRunner + 'static,
{
    fn create(&self) -> Result<PathBuf, application_logs::ApplicationLogError> {
        application_logs::ApplicationLogSnapshot::create(self)
    }

    fn open(
        &self,
        snapshot: &Path,
        application: Option<&Path>,
    ) -> Result<(), application_logs::ApplicationLogError> {
        application_logs::ApplicationLogSnapshot::open(self, snapshot, application)
    }

    fn reveal_folder(&self) -> Result<(), application_logs::ApplicationLogError> {
        application_logs::ApplicationLogSnapshot::reveal_folder(self)
    }
}

/// A monotonically fenced operation identity. Session changes invalidate UI
/// updates from an earlier Diagnostics visit; generation changes invalidate
/// superseded actions within the current visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkToken {
    pub session: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    CreateAndOpen { application: Option<PathBuf> },
    RevealFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    ChoosingApplication,
    Preparing,
}

/// Diagnostics-owned state for the application-log portion of the workspace.
/// It retains no log contents or paths after an operation completes.
pub struct HostState {
    service: Arc<dyn SnapshotService>,
    pub status: Status,
    pub error: Option<String>,
    session: u64,
    generation: u64,
    in_flight: Option<WorkToken>,
    effect: Option<Effect>,
    pending_dialog: Option<WorkToken>,
}

impl HostState {
    /// Construct the production macOS service without performing filesystem or
    /// process work. Snapshot I/O begins only after an explicit user action.
    pub fn system() -> Result<Self, application_logs::ApplicationLogError> {
        let service = application_logs::ApplicationLogSnapshot::for_current_user()?;
        Ok(Self::new(Arc::new(service)))
    }

    pub fn new(service: Arc<dyn SnapshotService>) -> Self {
        Self {
            service,
            status: Status::Idle,
            error: None,
            session: 1,
            generation: 0,
            in_flight: None,
            effect: None,
            pending_dialog: None,
        }
    }

    fn next_token(&mut self) -> WorkToken {
        self.generation = self.generation.wrapping_add(1);
        WorkToken {
            session: self.session,
            generation: self.generation,
        }
    }

    pub fn open(&mut self) {
        self.session = self.session.wrapping_add(1);
        self.status = Status::Idle;
        self.error = None;
        self.effect = None;
        self.in_flight = None;
        self.pending_dialog = None;
    }

    /// Invalidates pending callbacks and worker completions when Diagnostics
    /// closes. A spawned subprocess may finish, but its result cannot mutate a
    /// later visit's UI state.
    pub fn close(&mut self) {
        self.session = self.session.wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
        self.status = Status::Idle;
        self.error = None;
        self.effect = None;
        self.in_flight = None;
        self.pending_dialog = None;
    }

    pub fn choose_application(&mut self) -> Option<WorkToken> {
        if self.status != Status::Idle {
            return None;
        }
        let token = self.next_token();
        self.status = Status::ChoosingApplication;
        self.error = None;
        self.pending_dialog = Some(token);
        Some(token)
    }

    pub fn chooser_cancelled(&mut self, token: WorkToken) {
        if self.pending_dialog == Some(token)
            && token.session == self.session
            && token.generation == self.generation
        {
            self.pending_dialog = None;
            self.status = Status::Idle;
        }
    }

    pub fn chooser_failed(&mut self, token: WorkToken) {
        if self.pending_dialog == Some(token)
            && token.session == self.session
            && token.generation == self.generation
        {
            self.pending_dialog = None;
            self.status = Status::Idle;
            self.error = Some(CHOOSER_FAILED.into());
        }
    }

    pub fn request_default_open(&mut self) {
        self.request(Effect::CreateAndOpen { application: None });
    }

    pub fn request_chosen_open(&mut self, token: WorkToken, application: PathBuf) {
        if self.pending_dialog != Some(token)
            || token.session != self.session
            || token.generation != self.generation
            || self.status != Status::ChoosingApplication
        {
            return;
        }
        self.pending_dialog = None;
        self.status = Status::Idle;
        self.request(Effect::CreateAndOpen {
            application: Some(application),
        });
    }

    pub fn request_reveal(&mut self) {
        self.request(Effect::RevealFolder);
    }

    fn request(&mut self, effect: Effect) {
        if self.status != Status::Idle {
            return;
        }
        self.pending_dialog = None;
        let _ = self.next_token();
        self.status = Status::Preparing;
        self.error = None;
        self.effect = Some(effect);
    }

    pub fn take_effect(&mut self) -> Option<(WorkToken, Effect)> {
        if self.in_flight.is_some() {
            return None;
        }
        let effect = self.effect.take()?;
        let token = WorkToken {
            session: self.session,
            generation: self.generation,
        };
        self.in_flight = Some(token);
        Some((token, effect))
    }

    pub fn service(&self) -> Arc<dyn SnapshotService> {
        self.service.clone()
    }
}

/// Implement this on the owning app state. This keeps the diagnostics view
/// independent from the Rune app's concrete `State` type.
pub trait Host: 'static {
    fn application_logs(&self) -> Option<&HostState>;
    fn application_logs_mut(&mut self) -> Option<&mut HostState>;
    fn application_logs_unavailable_error(&self) -> Option<&str> {
        None
    }
}

impl<T: crate::diagnostics_host::Host> Host for T {
    fn application_logs(&self) -> Option<&HostState> {
        crate::diagnostics_host::Host::application_logs(self)
    }

    fn application_logs_mut(&mut self) -> Option<&mut HostState> {
        crate::diagnostics_host::Host::application_logs_mut(self)
    }

    fn application_logs_unavailable_error(&self) -> Option<&str> {
        crate::diagnostics_host::Host::application_logs_unavailable_error(self)
    }
}

/// Execute one effect. Call only from a worker thread.
pub fn run_effect(service: &dyn SnapshotService, effect: Effect) -> Result<(), String> {
    match effect {
        Effect::CreateAndOpen { application } => {
            let snapshot = service.create().map_err(redact_create_error)?;
            service
                .open(&snapshot, application.as_deref())
                .map_err(|_| OPEN_FAILED.to_owned())
        }
        Effect::RevealFolder => service
            .reveal_folder()
            .map_err(|_| REVEAL_FAILED.to_owned()),
    }
}

fn redact_create_error(error: application_logs::ApplicationLogError) -> String {
    match error {
        application_logs::ApplicationLogError::CommandFailed(code) => {
            format!("macOS could not read the application log (status {code}).")
        }
        _ => SNAPSHOT_FAILED.to_owned(),
    }
}

/// Apply a worker result only when both the pending operation and view session
/// still match. Returns whether the result updated visible state.
pub fn complete(state: &mut HostState, token: WorkToken, result: Result<(), String>) -> bool {
    if state.in_flight != Some(token)
        || token.session != state.session
        || token.generation != state.generation
    {
        return false;
    }
    state.in_flight = None;
    state.status = Status::Idle;
    state.error = result.err();
    true
}

/// Render the three Swift actions and the same pending/error feedback. Mount
/// this in the Diagnostics content alongside `diagnostics_host::view`.
pub fn view<H: Host>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    let Some(logs) = host.application_logs() else {
        let mut content = row().center_y().gap(8.0).child(
            Button::new("App logs unavailable")
                .variant(ButtonVariant::Neutral)
                .disabled(true)
                .build(kit)
                .key("application-logs-menu"),
        );
        if let Some(error) = host.application_logs_unavailable_error() {
            content = content.child(
                text(error)
                    .font(kit.ty.small)
                    .color(kit.c.danger.fg)
                    .wrap_anywhere()
                    .key("application-logs-error"),
            );
        }
        return content.key("application-logs-workflow");
    };
    let pending = logs.status != Status::Idle;
    let menu_button = Button::new(if logs.status == Status::Preparing {
        "Preparing Logs…"
    } else {
        "Open Logs…"
    })
    .variant(ButtonVariant::Neutral);
    let control = if pending {
        menu_button
            .disabled(true)
            .build(kit)
            .key("application-logs-menu")
    } else {
        menu_button
            .on_press_tx(open_menu::<H>)
            .build(kit)
            .key("application-logs-menu")
    };

    let mut content = row().center_y().gap(8.0).child(control);
    if logs.status == Status::ChoosingApplication {
        content = content.child(
            text(APP_CHOOSER_MESSAGE)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap_anywhere(),
        );
    }
    if let Some(error) = &logs.error {
        content = content.child(
            text(error)
                .color(kit.c.danger.fg)
                .wrap_anywhere()
                .key("application-logs-error"),
        );
    }
    let _ = cx;
    content.key("application-logs-workflow")
}

fn open_menu<H: Host>(_: &mut H, tx: &mut Tx) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("default", "Open in Default App"))
        .item(PopupItem::new("choose", "Choose Application…"))
        .separator()
        .item(PopupItem::new("reveal", "Reveal Log Folder in Finder"));
    tx.popup_menu(
        menu,
        "application-logs-menu",
        |host: &mut H, picked, tx| match picked {
            Some("default") => {
                if let Some(logs) = host.application_logs_mut() {
                    logs.request_default_open();
                }
            }
            Some("choose") => choose_application(host, tx),
            Some("reveal") => {
                if let Some(logs) = host.application_logs_mut() {
                    logs.request_reveal();
                }
            }
            _ => {}
        },
    );
}

fn choose_application<H: Host>(host: &mut H, tx: &mut Tx) {
    let Some(token) = host
        .application_logs_mut()
        .and_then(HostState::choose_application)
    else {
        return;
    };
    tx.open_folder(
        FileDialogOptions {
            title: APP_CHOOSER_TITLE.into(),
            directory: Some(PathBuf::from("/Applications")),
            ..Default::default()
        },
        move |host: &mut H, answer, _tx| match answer {
            Ok(Some(path)) => {
                if path.extension().is_some_and(|ext| ext == "app") {
                    if let Some(logs) = host.application_logs_mut() {
                        logs.request_chosen_open(token, path);
                    }
                } else {
                    if let Some(logs) = host.application_logs_mut() {
                        logs.chooser_cancelled(token);
                    }
                }
            }
            Ok(None) => {
                if let Some(logs) = host.application_logs_mut() {
                    logs.chooser_cancelled(token);
                }
            }
            Err(_) => {
                if let Some(logs) = host.application_logs_mut() {
                    logs.chooser_failed(token);
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeService {
        calls: Mutex<Vec<String>>,
        create_result: Mutex<Option<Result<PathBuf, application_logs::ApplicationLogError>>>,
        open_result: Mutex<Option<Result<(), application_logs::ApplicationLogError>>>,
        reveal_result: Mutex<Option<Result<(), application_logs::ApplicationLogError>>>,
    }

    impl SnapshotService for FakeService {
        fn create(&self) -> Result<PathBuf, application_logs::ApplicationLogError> {
            self.calls.lock().unwrap().push("create".into());
            self.create_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Ok(PathBuf::from("/private/fake/mydbms-test.log")))
        }

        fn open(
            &self,
            snapshot: &Path,
            application: Option<&Path>,
        ) -> Result<(), application_logs::ApplicationLogError> {
            let target = application
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "default".into());
            self.calls
                .lock()
                .unwrap()
                .push(format!("open:{}:{target}", snapshot.display()));
            self.open_result.lock().unwrap().take().unwrap_or(Ok(()))
        }

        fn reveal_folder(&self) -> Result<(), application_logs::ApplicationLogError> {
            self.calls.lock().unwrap().push("reveal".into());
            self.reveal_result.lock().unwrap().take().unwrap_or(Ok(()))
        }
    }

    struct RuntimeHost {
        logs: HostState,
    }
    impl Host for RuntimeHost {
        fn application_logs(&self) -> Option<&HostState> {
            Some(&self.logs)
        }
        fn application_logs_mut(&mut self) -> Option<&mut HostState> {
            Some(&mut self.logs)
        }
    }

    fn runtime_view(host: &RuntimeHost, cx: &mut Cx<RuntimeHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        view(host, cx, &kit)
    }

    fn render_host() -> RuntimeHost {
        RuntimeHost {
            logs: HostState::new(Arc::new(FakeService::default())),
        }
    }

    fn click(rt: &mut Runtime<RuntimeHost>, key: &str) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|item| item.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing UI control: {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn actual_rune_menu_queues_open_and_reveal_effects_and_renders_at_target_sizes() {
        let fake = Arc::new(FakeService::default());
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut rt = Runtime::new(
                RuntimeHost {
                    logs: HostState::new(fake.clone()),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            rt.frame(1.0 / 60.0);
            let elements = rt.elements();
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("application-logs-workflow")));
            assert!(elements
                .iter()
                .any(|e| e.text.as_deref() == Some("Open Logs…")));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("application-logs-menu")));
            click(&mut rt, "application-logs-menu");
            assert_eq!(
                rt.popup_menu()
                    .and_then(|menu| menu.find("default"))
                    .map(PopupItem::title),
                Some("Open in Default App")
            );
            let menu = rt.popup_menu().expect("Swift actions are in the menu");
            assert_eq!(
                menu.find("choose").map(PopupItem::title),
                Some("Choose Application…")
            );
            assert_eq!(
                menu.find("reveal").map(PopupItem::title),
                Some("Reveal Log Folder in Finder")
            );
            rt.resolve_popup(Some("default")).unwrap();
            assert_eq!(rt.state.logs.status, Status::Preparing);
            let (token, effect) = rt.state.logs.take_effect().expect("open effect queued");
            assert_eq!(effect, Effect::CreateAndOpen { application: None });
            let result = run_effect(fake.as_ref(), effect);
            assert!(complete(&mut rt.state.logs, token, result));
            assert_eq!(rt.state.logs.status, Status::Idle);
            assert!(rt.state.logs.error.is_none());
            drop(rt);

            let mut reveal_rt = Runtime::new(
                RuntimeHost {
                    logs: HostState::new(fake.clone()),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            reveal_rt.frame(1.0 / 60.0);
            click(&mut reveal_rt, "application-logs-menu");
            reveal_rt.resolve_popup(Some("reveal")).unwrap();
            assert_eq!(reveal_rt.state.logs.status, Status::Preparing);
            let (token, effect) = reveal_rt.state.logs.take_effect().expect("reveal queued");
            assert_eq!(effect, Effect::RevealFolder);
            assert!(complete(
                &mut reveal_rt.state.logs,
                token,
                run_effect(fake.as_ref(), effect)
            ));

            let mut picker_rt = Runtime::new(
                RuntimeHost {
                    logs: HostState::new(fake.clone()),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            picker_rt.frame(1.0 / 60.0);
            click(&mut picker_rt, "application-logs-menu");
            picker_rt.resolve_popup(Some("choose")).unwrap();
            let (kind, options) = picker_rt
                .file_dialog()
                .expect("native app chooser requested");
            assert_eq!(kind, rune::FileDialogKind::Folder);
            assert_eq!(options.title, APP_CHOOSER_TITLE);
            assert_eq!(
                options.directory.as_deref(),
                Some(Path::new("/Applications"))
            );
            picker_rt
                .resolve_file_dialog(Some(PathBuf::from("/Applications/Editor.app")))
                .unwrap();
            picker_rt.frame(1.0 / 60.0);
            assert_eq!(picker_rt.state.logs.status, Status::Preparing);
            let (token, effect) = picker_rt
                .state
                .logs
                .take_effect()
                .expect("selected app queues export");
            assert_eq!(
                effect,
                Effect::CreateAndOpen {
                    application: Some(PathBuf::from("/Applications/Editor.app"))
                }
            );
            assert!(complete(
                &mut picker_rt.state.logs,
                token,
                run_effect(fake.as_ref(), effect)
            ));
        }
        let calls = fake.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.as_str() == "create")
                .count(),
            4
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.as_str() == "reveal")
                .count(),
            2
        );
        assert!(calls.iter().all(|call| !call.contains("real")));
    }

    #[test]
    fn closing_and_reopening_fences_late_completion_and_errors_are_redacted() {
        let fake = Arc::new(FakeService::default());
        fake.create_result
            .lock()
            .unwrap()
            .replace(Err(application_logs::ApplicationLogError::Io));
        let mut state = HostState::new(fake.clone());
        state.open();
        state.request_default_open();
        let (token, effect) = state.take_effect().unwrap();
        state.close();
        state.open();
        let error = run_effect(fake.as_ref(), effect).unwrap_err();
        assert_eq!(error, SNAPSHOT_FAILED);
        assert!(!complete(&mut state, token, Err(error)));
        assert_eq!(state.status, Status::Idle);
        assert!(state.error.is_none());
    }

    #[test]
    fn pending_and_redacted_error_status_render_in_the_actual_rune_view() {
        let fake = Arc::new(FakeService::default());
        fake.create_result
            .lock()
            .unwrap()
            .replace(Err(application_logs::ApplicationLogError::Io));
        let mut logs = HostState::new(fake.clone());
        logs.request_default_open();
        let mut rt = Runtime::new(
            RuntimeHost { logs },
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0 / 60.0);
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Preparing Logs…")));

        let (token, effect) = rt.state.logs.take_effect().expect("pending export queued");
        let error = run_effect(fake.as_ref(), effect).unwrap_err();
        assert_eq!(error, SNAPSHOT_FAILED);
        rt.update(|state, _| {
            assert!(complete(&mut state.logs, token, Err(error)));
        });
        rt.frame(1.0 / 60.0);
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some(SNAPSHOT_FAILED)));
    }

    #[test]
    fn chooser_cancellation_does_not_start_export_and_chosen_bundle_is_forwarded() {
        let fake = Arc::new(FakeService::default());
        let mut state = HostState::new(fake.clone());
        state.open();
        let cancel_token = state.choose_application().unwrap();
        state.chooser_cancelled(cancel_token);
        assert_eq!(state.status, Status::Idle);
        assert!(state.take_effect().is_none());
        let chosen_token = state.choose_application().unwrap();
        state.request_chosen_open(chosen_token, PathBuf::from("/Applications/Editor.app"));
        let (token, effect) = state.take_effect().unwrap();
        assert_eq!(
            effect,
            Effect::CreateAndOpen {
                application: Some(PathBuf::from("/Applications/Editor.app"))
            }
        );
        assert!(complete(
            &mut state,
            token,
            run_effect(fake.as_ref(), effect)
        ));
        assert!(fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.ends_with(":/Applications/Editor.app")));
    }

    #[test]
    fn late_application_dialog_answer_is_fenced_after_reopen() {
        let fake = Arc::new(FakeService::default());
        let mut state = HostState::new(fake);
        state.open();
        let stale = state.choose_application().unwrap();
        state.close();
        state.open();
        let current = state.choose_application().unwrap();
        state.request_chosen_open(stale, PathBuf::from("/Applications/Stale.app"));
        assert_eq!(state.status, Status::ChoosingApplication);
        assert!(state.take_effect().is_none());
        state.chooser_cancelled(current);
        assert_eq!(state.status, Status::Idle);
    }

    #[test]
    fn every_create_error_variant_is_redacted_without_a_path_or_raw_os_message() {
        use application_logs::ApplicationLogError as Error;
        for (error, expected) in [
            (
                Error::CommandFailed(17),
                "macOS could not read the application log (status 17).",
            ),
            (Error::Io, SNAPSHOT_FAILED),
            (Error::UnableToOpen, SNAPSHOT_FAILED),
            (Error::UnsupportedPlatform, SNAPSHOT_FAILED),
        ] {
            let redacted = redact_create_error(error.clone());
            assert_eq!(redacted, expected, "unexpected redaction for {error:?}");
            assert!(
                !redacted.contains('/'),
                "path leaked for {error:?}: {redacted}"
            );
            for raw in [
                "Permission denied",
                "No such file",
                "Operation not permitted",
                "errno",
                "os error",
            ] {
                assert!(
                    !redacted.contains(raw),
                    "raw OS text leaked for {error:?}: {redacted}"
                );
            }
        }
    }

    #[test]
    fn create_failure_through_the_worker_boundary_never_returns_the_chosen_app_path() {
        use application_logs::ApplicationLogError as Error;
        for error in [
            Error::CommandFailed(-9),
            Error::Io,
            Error::UnableToOpen,
            Error::UnsupportedPlatform,
        ] {
            let fake = Arc::new(FakeService::default());
            fake.create_result
                .lock()
                .unwrap()
                .replace(Err(error.clone()));
            let message = run_effect(
                fake.as_ref(),
                Effect::CreateAndOpen {
                    application: Some(PathBuf::from("/Applications/Editor.app")),
                },
            )
            .expect_err("a failed create must surface a redacted message");
            assert!(
                !message.contains('/'),
                "path leaked for {error:?}: {message}"
            );
            assert!(!message.contains("Editor.app"), "{message}");
            assert!(!message.contains("Permission denied"), "{message}");
        }
        let fake = Arc::new(FakeService::default());
        fake.create_result
            .lock()
            .unwrap()
            .replace(Err(Error::CommandFailed(17)));
        let message = run_effect(fake.as_ref(), Effect::CreateAndOpen { application: None })
            .expect_err("a failed create must surface a redacted message");
        assert_eq!(
            message,
            "macOS could not read the application log (status 17)."
        );
    }

    #[test]
    fn headless_rune_png_and_tree_render_at_both_diagnostics_sizes() {
        let temp = std::env::temp_dir().join(format!("mydbms-log-ui-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        for (width, height) in [(900, 620), (1280, 800)] {
            let png = temp.join(format!("{width}x{height}.png"));
            let tree = temp.join(format!("{width}x{height}.json"));
            let args = rune::tooling::Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "Application logs",
                (width as f32, height as f32),
                render_host,
                runtime_view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(&png).unwrap().len() > 1_000);
            let tree_json = std::fs::read_to_string(tree).unwrap();
            assert!(tree_json.contains("Open Logs…"));
            assert!(tree_json.contains("application-logs-menu"));
        }
    }

    #[test]
    fn chooser_failure_sets_a_redacted_error_and_busy_requests_are_ignored() {
        let mut state = HostState::new(Arc::new(FakeService::default()));
        state.open();
        let token = state.choose_application().expect("chooser token");
        state.request_default_open();
        state.request_reveal();
        assert!(
            state.effect.is_none(),
            "a second request while choosing is dropped"
        );
        state.chooser_failed(token);
        assert_eq!(state.status, Status::Idle);
        assert_eq!(state.error.as_deref(), Some(CHOOSER_FAILED));
        assert!(!state.error.as_deref().unwrap_or_default().contains('/'));

        let stale = state.choose_application().expect("second chooser token");
        state.request_reveal();
        assert!(
            state.effect.is_none(),
            "a request during choosing is dropped"
        );
        state.chooser_cancelled(stale);
        state.request_reveal();
        let second = state.take_effect().expect("reveal queued after failure");
        assert_eq!(second.1, Effect::RevealFolder);
        state.open();
        state.chooser_failed(stale);
        assert_eq!(
            state.error.as_deref(),
            None,
            "stale chooser failure is fenced"
        );
        assert!(
            state.take_effect().is_none(),
            "in-flight work is fenced by open"
        );
    }

    #[test]
    fn popup_dismissal_and_dialog_answers_cover_every_chooser_outcome() {
        let mut runtime = Runtime::new(
            render_host(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(1.0 / 60.0);
        click(&mut runtime, "application-logs-menu");
        runtime.resolve_popup(None).unwrap();
        assert_eq!(runtime.state.logs.status, Status::Idle);

        click(&mut runtime, "application-logs-menu");
        runtime.resolve_popup(Some("choose")).unwrap();
        runtime.resolve_file_dialog(None).unwrap();
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.logs.status, Status::Idle);
        assert!(runtime.state.logs.take_effect().is_none());

        click(&mut runtime, "application-logs-menu");
        runtime.resolve_popup(Some("choose")).unwrap();
        runtime
            .resolve_file_dialog(Some(PathBuf::from("/Applications/Notes.txt")))
            .unwrap();
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.logs.status, Status::Idle);
        assert!(runtime.state.logs.take_effect().is_none());
    }

    struct UnavailableHost {
        error: Option<String>,
    }
    impl Host for UnavailableHost {
        fn application_logs(&self) -> Option<&HostState> {
            None
        }
        fn application_logs_mut(&mut self) -> Option<&mut HostState> {
            None
        }
        fn application_logs_unavailable_error(&self) -> Option<&str> {
            self.error.as_deref()
        }
    }

    fn unavailable_view(host: &UnavailableHost, cx: &mut Cx<UnavailableHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        view(host, cx, &kit)
    }

    #[test]
    fn unavailable_host_renders_a_disabled_control_with_an_optional_error() {
        for error in [
            None,
            Some("App log export is unavailable on this Mac.".to_owned()),
        ] {
            let mut runtime = Runtime::new(
                UnavailableHost { error },
                unavailable_view,
                (900.0, 620.0),
                Env::new(true, 1.0),
            );
            runtime.frame(1.0 / 60.0);
            let elements = runtime.elements();
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("application-logs-workflow")));
            assert!(elements
                .iter()
                .any(|e| e.label.as_deref() == Some("App logs unavailable")));
            assert_eq!(
                elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("application-logs-error")),
                runtime.state.error.is_some(),
                "the error appears only when the owner supplies one"
            );
        }
    }

    #[derive(Clone)]
    struct SuccessfulProcess;
    impl application_logs::LogProcessRunner for SuccessfulProcess {
        fn run(
            &self,
            _: &Path,
            _: &[std::ffi::OsString],
            _: Option<&mut std::fs::File>,
        ) -> std::io::Result<i32> {
            Ok(0)
        }
    }

    #[test]
    fn concrete_snapshot_service_delegates_create_open_and_reveal() {
        let directory =
            std::env::temp_dir().join(format!("mydbms-log-host-service-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let service = application_logs::ApplicationLogSnapshot::new(
            directory.clone(),
            application_logs::SystemLogFileSystem,
            SuccessfulProcess,
        );
        let snapshot = SnapshotService::create(&service).expect("snapshot creates");
        assert!(snapshot.starts_with(&directory));
        SnapshotService::open(&service, &snapshot, None).expect("default app opens snapshot");
        SnapshotService::open(
            &service,
            &snapshot,
            Some(Path::new("/Applications/Editor.app")),
        )
        .expect("chosen app opens snapshot");
        SnapshotService::reveal_folder(&service).expect("folder reveals");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn worker_boundary_redacts_open_and_reveal_failures() {
        let fake = Arc::new(FakeService::default());
        fake.create_result
            .lock()
            .unwrap()
            .replace(Err(application_logs::ApplicationLogError::Io));
        let error = run_effect(
            fake.as_ref(),
            Effect::CreateAndOpen {
                application: Some(PathBuf::from("/Applications/Editor.app")),
            },
        )
        .unwrap_err();
        assert_eq!(error, SNAPSHOT_FAILED);

        let fake = Arc::new(FakeService::default());
        fake.open_result
            .lock()
            .unwrap()
            .replace(Err(application_logs::ApplicationLogError::Io));
        let error =
            run_effect(fake.as_ref(), Effect::CreateAndOpen { application: None }).unwrap_err();
        assert_eq!(error, OPEN_FAILED);
        assert!(!error.contains('/'));

        let fake = Arc::new(FakeService::default());
        fake.reveal_result
            .lock()
            .unwrap()
            .replace(Err(application_logs::ApplicationLogError::UnableToOpen));
        let error = run_effect(fake.as_ref(), Effect::RevealFolder).unwrap_err();
        assert_eq!(error, REVEAL_FAILED);
    }
}
