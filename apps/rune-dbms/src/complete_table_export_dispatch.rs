//! Mount and dispatch the bounded whole-table export flow in the Rune shell.
use super::*;
use complete_table_export::ExportProgress;
use complete_table_export_host::{Actions, ExportContext, Format, Host, Token};
use rune::{col, row, text, Cx, El, Tx};
use rune_kit::{Button, ButtonVariant, Kit};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const BACKGROUND_AFTER: Duration = Duration::from_secs(5);

fn progress_throttle() -> Duration {
    #[cfg(test)]
    {
        Duration::ZERO
    }
    #[cfg(not(test))]
    {
        Duration::from_millis(250)
    }
}

fn elapsed_at_least(last: Instant, now: Instant, minimum: Duration) -> bool {
    now.saturating_duration_since(last) >= minimum
}

fn should_report_progress(last: Instant, now: Instant) -> bool {
    elapsed_at_least(last, now, progress_throttle())
}

pub(super) fn format_export_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[derive(Default)]
pub(super) struct UiState {
    pub open: bool,
    preflight: bool,
    preflight_error: Option<String>,
    last_format: Format,
    generation: u64,
    tab_id: Option<String>,
    pub(super) owner_table: Option<String>,
    profile_id: Option<String>,
    database: Option<String>,
    pub(super) table: Option<String>,
    pub(super) background: bool,
    pub(super) started_at: Option<Instant>,
    #[cfg(test)]
    pub test_preflight_estimate: Option<Option<u64>>,
}

pub(super) fn active_tab_id(state: &State) -> Option<String> {
    state.tabs.as_ref().map(|tabs| tabs.active().id.clone())
}

fn current_context(state: &State) -> Option<ExportContext> {
    Some(ExportContext {
        profile_id: state.profile.clone()?,
        database: state.database.clone()?,
        table: state.table.clone()?,
        estimated_rows: None,
    })
}

fn context_matches(state: &State) -> bool {
    let ui = &state.complete_table_export_ui;
    ui.open
        && active_tab_id(state) == ui.tab_id
        && state.profile == ui.profile_id
        && state.database == ui.database
        && (ui.background || state.table == ui.owner_table)
}

pub(super) fn open(state: &mut State) {
    close(state);
    let Some(context) = current_context(state) else {
        state.status = "Unavailable: select a table before exporting it.".into();
        return;
    };
    let Some(tab_id) = active_tab_id(state) else {
        state.status = "Unavailable: select a table tab before exporting it.".into();
        return;
    };
    state
        .complete_table_export
        .set_context(Some(context.clone()));
    let ui = &mut state.complete_table_export_ui;
    ui.open = true;
    ui.preflight = false;
    ui.tab_id = Some(tab_id);
    ui.owner_table = Some(context.table.clone());
    ui.profile_id = Some(context.profile_id);
    ui.database = Some(context.database);
    ui.table = Some(context.table);
}

/// Starts the mounted full-table flow for an explicit clicked target while
/// keeping the visible browse table and its selection untouched.
pub(super) fn open_for_target(
    state: &mut State,
    context: ExportContext,
    format: Format,
    tx: &mut Tx,
) {
    close(state);
    let (Some(profile), Some(database), Some(tab_id)) = (
        state.profile.clone(),
        state.database.clone(),
        active_tab_id(state),
    ) else {
        state.status = "Unavailable: select a database before exporting a table.".into();
        return;
    };
    if profile != context.profile_id || database != context.database {
        state.status = "Unavailable: the export target is outside the active database.".into();
        return;
    }
    state
        .complete_table_export
        .set_context(Some(context.clone()));
    state.complete_table_export_ui.open = true;
    state.complete_table_export_ui.preflight = false;
    state.complete_table_export_ui.tab_id = Some(tab_id);
    state.complete_table_export_ui.owner_table = state.table.clone();
    state.complete_table_export_ui.profile_id = Some(profile);
    state.complete_table_export_ui.database = Some(database);
    state.complete_table_export_ui.table = Some(context.table.clone());
    begin_preflight_for_context(state, tx, context, format);
}

fn close(state: &mut State) {
    state.complete_table_export.close();
    state.complete_table_export_ui.open = false;
    state.complete_table_export_ui.preflight = false;
    state.complete_table_export_ui.preflight_error = None;
    state.complete_table_export_ui.background = false;
    state.complete_table_export_ui.started_at = None;
    state.complete_table_export_ui.generation =
        state.complete_table_export_ui.generation.wrapping_add(1);
}

fn begin_preflight(state: &mut State, _tx: &mut Tx, format: Format) {
    if !context_matches(state) {
        close(state);
        return;
    }
    let ui = &state.complete_table_export_ui;
    let context = ExportContext {
        profile_id: ui.profile_id.clone().expect("export profile was checked"),
        database: ui.database.clone().expect("export database was checked"),
        table: ui.table.clone().expect("export target was captured"),
        estimated_rows: None,
    };
    begin_preflight_for_context(state, _tx, context, format);
}

/// Preflight could not start. Keep the modal open with an in-modal error and
/// retry action instead of silently closing the flow or stranding a spinner.
fn fail_preflight(state: &mut State, message: &str) {
    state.complete_table_export_ui.preflight = false;
    state.complete_table_export_ui.preflight_error = Some(message.to_owned());
    state.status = format!("Unavailable: {message}");
}

fn begin_preflight_for_context(
    state: &mut State,
    tx: &mut Tx,
    context: ExportContext,
    format: Format,
) {
    let _ = tx;
    state.complete_table_export.set_format(format);
    let ui = &mut state.complete_table_export_ui;
    ui.generation = ui.generation.wrapping_add(1);
    ui.preflight = true;
    ui.preflight_error = None;
    ui.last_format = format;
    let generation = ui.generation;
    let tab_id = ui.tab_id.clone().expect("open export has a tab id");
    #[cfg(test)]
    if let Some(estimate) = ui.test_preflight_estimate.take() {
        apply_preflight_result(state, generation, tab_id, context, format, estimate, tx);
        return;
    }
    let Some(engine) = state.engine.clone() else {
        fail_preflight(
            state,
            "The database engine is not ready to export. Try again.",
        );
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        fail_preflight(state, "The app is not ready to export. Try again.");
        return;
    };
    std::thread::spawn(move || {
        let estimate = match catch_unwind(AssertUnwindSafe(|| {
            engine
                .table_overview(
                    context.profile_id.clone(),
                    context.database.clone(),
                    context.table.clone(),
                )
                .ok()
                .and_then(|overview| overview.stats.estimated_rows)
        })) {
            Ok(estimate) => estimate,
            Err(_) => None,
        };
        handle.update(move |state, tx| {
            apply_preflight_result(state, generation, tab_id, context, format, estimate, tx);
        });
    });
}

fn apply_preflight_result(
    state: &mut State,
    generation: u64,
    tab_id: String,
    mut context: ExportContext,
    format: Format,
    estimate: Option<u64>,
    tx: &mut Tx,
) {
    if !accept_preflight_callback(state, generation, &tab_id) {
        return;
    }
    context.estimated_rows = estimate;
    state.complete_table_export.set_context(Some(context));
    state.complete_table_export.set_format(format);
    state.complete_table_export_ui.preflight = false;
    state.complete_table_export_ui.preflight_error = None;
    complete_table_export_host::request_save(state, tx);
}

// Stale work belongs to an older flow and must never mutate a newer one.
// Only a callback still owning the visible flow may close it on navigation.
fn accept_preflight_callback(state: &mut State, generation: u64, tab_id: &str) -> bool {
    if state.complete_table_export_ui.generation != generation
        || state.complete_table_export_ui.tab_id.as_deref() != Some(tab_id)
    {
        return false;
    }
    if !context_matches(state) {
        close(state);
        return false;
    }
    true
}

fn accept_export_callback(state: &mut State, tab_id: &str, token: Token) -> bool {
    if !state.complete_table_export.current(token)
        || state.complete_table_export_ui.tab_id.as_deref() != Some(tab_id)
    {
        return false;
    }
    if !context_matches(state) {
        close(state);
        return false;
    }
    true
}

pub(super) fn apply_progress(
    state: &mut State,
    tab_id: &str,
    token: Token,
    progress: ExportProgress,
) {
    if !accept_export_callback(state, tab_id, token) {
        return;
    }
    state.complete_table_export.progress(token, progress);
}

pub(super) fn move_to_background(state: &mut State) {
    if state.complete_table_export.running_progress().is_some() {
        state.complete_table_export_ui.background = true;
    }
}

pub(super) fn show_progress(state: &mut State) {
    state.complete_table_export_ui.background = false;
}

#[cfg(test)]
pub(super) fn apply_finish(
    state: &mut State,
    tab_id: &str,
    token: Token,
    result: Result<usize, complete_table_export::CompleteTableExportError>,
) {
    apply_finish_with_note(
        state,
        tab_id,
        token,
        result.map(|rows| (rows, false)),
        &mut Tx::default(),
    );
}

fn apply_finish_with_note(
    state: &mut State,
    tab_id: &str,
    token: Token,
    result: Result<(usize, bool), complete_table_export::CompleteTableExportError>,
    tx: &mut Tx,
) {
    if !accept_export_callback(state, tab_id, token) {
        return;
    }
    let was_running = state.complete_table_export.running_progress().is_some();
    let cancelled = matches!(
        &result,
        Err(complete_table_export::CompleteTableExportError::Cancelled)
    );
    let announcement = match &result {
        Ok((rows, _)) => Some((
            format!("Export finished. {rows} rows."),
            rune::LiveRegion::Polite,
        )),
        Err(complete_table_export::CompleteTableExportError::Cancelled) => None,
        Err(_) => Some(("Export failed.".to_owned(), rune::LiveRegion::Assertive)),
    };
    match result {
        Ok((rows, snapshot_unavailable)) => {
            state
                .complete_table_export
                .finish_with_note(token, Ok(rows), snapshot_unavailable)
        }
        Err(error) => state
            .complete_table_export
            .finish_with_note(token, Err(error), false),
    }
    if let Some((message, how)) = announcement {
        tx.announce(message, how);
    }
    state.complete_table_export_ui.background = false;
    if !was_running || cancelled {
        close(state);
    }
}

pub(super) fn cancel(state: &mut State) {
    close(state);
}

fn confirm(state: &mut State, tx: &mut Tx) {
    complete_table_export_host::confirm_large_table(state, tx);
}

fn dismiss(state: &mut State) {
    close(state);
}

/// Reset to the format picker while the dialog stays visible. Old worker and
/// dialog callbacks carry tokens that `HostState::close` has already fenced.
fn restart(state: &mut State) {
    state.complete_table_export.close();
    state.complete_table_export_ui.preflight = false;
    state.complete_table_export_ui.preflight_error = None;
    state.complete_table_export_ui.generation =
        state.complete_table_export_ui.generation.wrapping_add(1);
}

fn modal_key(state: &mut State, event: &rune::KeyEvent, _tx: &mut Tx) -> bool {
    if matches!(event.key, rune::Key::Escape) {
        close(state);
        true
    } else {
        false
    }
}

pub(super) fn view(state: &State, cx: &mut Cx<State>, kit: &Kit) -> El {
    if state.complete_table_export_ui.background {
        return rune::el();
    }
    let can_background = state
        .complete_table_export_ui
        .started_at
        .is_some_and(|started| {
            Instant::now().saturating_duration_since(started) >= BACKGROUND_AFTER
        })
        && state.complete_table_export.running_progress().is_some();
    let content = if let Some(error) = state.complete_table_export_ui.preflight_error.as_deref() {
        let format = state.complete_table_export_ui.last_format;
        col()
            .key("complete-export-preflight-error-panel")
            .w(420.0)
            .gap(12.0)
            .padding(18.0)
            .radius(10.0)
            .border(1.0, kit.c.border_muted)
            .fill(kit.c.layer_01)
            .shadow(18.0, 36.0, kit.c.scrim.alpha(0.45))
            .child(
                text("Export could not start")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(
                text(error.to_owned())
                    .key("complete-export-preflight-error")
                    .w_full()
                    .min_w(0.0)
                    .wrap_anywhere()
                    .color(kit.c.danger.fg),
            )
            .child(
                Button::new("Try again")
                    .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                        begin_preflight(state, tx, format)
                    })
                    .build(kit)
                    .key("complete-export-preflight-retry"),
            )
    } else if state.complete_table_export_ui.preflight {
        col()
            .key("complete-table-export-preflight")
            .w(420.0)
            .gap(12.0)
            .padding(18.0)
            .radius(10.0)
            .border(1.0, kit.c.border_muted)
            .fill(kit.c.layer_01)
            .shadow(18.0, 36.0, kit.c.scrim.alpha(0.45))
            .child(
                text("Full table export")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(crate::query::query_view::activity_spinner(
                        kit,
                        cx.is_reduced_motion(),
                        "complete-export-preflight-spinner",
                    ))
                    .child(
                        text("Checking the table’s estimated row count…").color(kit.c.text_muted),
                    ),
            )
    } else {
        complete_table_export_host::section(
            state,
            cx,
            kit,
            Actions {
                export: Some(begin_preflight),
                cancel: Some(cancel),
                background: can_background.then_some(move_to_background as fn(&mut State)),
                confirm: Some(confirm),
                dismiss: Some(dismiss),
                restart: Some(restart),
                close: Some(close),
            },
        )
        .key("complete-table-export-modal")
        .w(430.0)
        .max_w(430.0)
        .modal(true, |state: &mut State| close(state))
        .on_key(modal_key)
    };
    let panel = if state.complete_table_export_ui.preflight
        || state.complete_table_export_ui.preflight_error.is_some()
    {
        content.child(
            Button::new("Close")
                .variant(ButtonVariant::Ghost)
                .on_press(|state: &mut State| close(state))
                .build(kit)
                .key("complete-table-export-close"),
        )
    } else {
        content
    }
    .focus_return("browse-actions-trigger");
    rune::el()
        .key("complete-table-export-modal-layer")
        .w_full()
        .h_full()
        .fill(kit.c.scrim.alpha(0.42))
        .center()
        .child(panel)
}

impl Host for State {
    fn complete_table_export(&self) -> &complete_table_export_host::HostState {
        &self.complete_table_export
    }

    fn complete_table_export_mut(&mut self) -> &mut complete_table_export_host::HostState {
        &mut self.complete_table_export
    }

    fn choose_export_file(&mut self, token: Token, tx: &mut Tx) {
        if !context_matches(self) {
            close(self);
            return;
        }
        let Some((dialog_token, options)) =
            complete_table_export_host::save_dialog_options(&self.complete_table_export)
        else {
            return;
        };
        if token != dialog_token {
            return;
        }
        let Some(tab_id) = self.complete_table_export_ui.tab_id.clone() else {
            close(self);
            return;
        };
        tx.save_file(options, move |state: &mut State, answer, _tx| {
            if !accept_export_callback(state, &tab_id, token) {
                return;
            }
            complete_table_export_host::destination_answer(state, token, answer);
        });
    }

    fn start_export_worker(&mut self, token: Token, path: PathBuf) {
        if !context_matches(self) {
            close(self);
            return;
        }
        let Some(request) = self.complete_table_export.prepare_worker(token) else {
            return;
        };
        self.complete_table_export_ui.started_at = Some(Instant::now());
        self.complete_table_export_ui.background = false;
        let Some(engine) = self.engine.clone() else {
            self.complete_table_export.finish(
                token,
                Err(complete_table_export::CompleteTableExportError::ReadFailed),
            );
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            self.complete_table_export.cancel();
            return;
        };
        let Some(tab_id) = self.complete_table_export_ui.tab_id.clone() else {
            self.complete_table_export.cancel();
            return;
        };
        let mut last_report = Instant::now()
            .checked_sub(progress_throttle())
            .unwrap_or_else(Instant::now);
        let report_handle = handle.clone();
        let report_tab = tab_id.clone();
        let mut report = move |progress: ExportProgress| {
            let now = Instant::now();
            if !should_report_progress(last_report, now) {
                return;
            }
            last_report = now;
            let tab_id = report_tab.clone();
            report_handle.update(move |state, _| {
                apply_progress(state, &tab_id, token, progress);
            });
        };
        std::thread::spawn(move || {
            let report: &mut complete_table_export::Progress = &mut report;
            let result = match catch_unwind(AssertUnwindSafe(|| {
                complete_table_export_host::run_export_worker_with_outcome(
                    engine,
                    request.context,
                    request.format,
                    &path,
                    &request.cancelled,
                    report,
                )
            })) {
                Ok(result) => result,
                Err(_) => Err(complete_table_export::CompleteTableExportError::ReadFailed),
            };
            handle.update(move |state, tx| {
                apply_finish_with_note(
                    state,
                    &tab_id,
                    token,
                    result.map(|outcome| (outcome.rows, outcome.snapshot_unavailable)),
                    tx,
                );
            });
        });
    }
}

/// Keep checking the owner identity while the native save dialog or worker is
/// active. This catches same-table tab changes as well as table changes.
pub(super) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    if !ensure_context(state) {
        return false;
    }
    tx.wake_after(Duration::from_millis(40));
    true
}

fn ensure_context(state: &mut State) -> bool {
    if !state.complete_table_export_ui.open {
        return false;
    }
    if !context_matches(state) {
        close(state);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use complete_table_export_host::Phase;
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::sync::atomic::Ordering;

    fn running_export_state() -> (
        State,
        Token,
        String,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let tab = active_tab_id(&state).expect("export owner tab");
        let token = state.complete_table_export.request().unwrap();
        let flag = state.complete_table_export.begin_worker(token).unwrap();
        (state, token, tab, flag)
    }

    fn export_runtime(state: State) -> Runtime<State> {
        let mut runtime = Runtime::new(
            state,
            export_runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(1.0 / 60.0);
        runtime
    }

    fn export_runtime_view(state: &State, cx: &mut Cx<State>) -> El {
        let kit = crate::app_kit(state, cx.system_dark());
        view(state, cx, &kit)
    }

    fn export_modal_runtime(preflight: bool, size: (f32, f32)) -> Runtime<State> {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        state.complete_table_export_ui.preflight = preflight;
        let mut rt = Runtime::new(state, export_runtime_view, size, Env::new(true, 1.0));
        rt.frame(1.0 / 60.0);
        rt
    }

    #[test]
    fn preflight_spinner_mounts_only_while_the_table_is_being_checked() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let checking = export_modal_runtime(true, size);
            assert!(
                checking.elements().iter().any(|element| {
                    element.key.as_deref() == Some("complete-export-preflight-spinner")
                }),
                "preflight spinner at {size:?}"
            );

            let idle = export_modal_runtime(false, size);
            assert!(!idle.elements().iter().any(|element| {
                element
                    .key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("complete-export-preflight-spinner"))
            }));
        }
    }

    #[test]
    fn restart_from_completion_keeps_the_dialog_open_and_resets_the_flow() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.complete_table_export.begin_worker(token).unwrap();
        state.complete_table_export.finish(token, Ok(5));
        assert_eq!(
            state.complete_table_export.phase(),
            &Phase::Complete { rows: 5 }
        );
        restart(&mut state);
        assert!(state.complete_table_export_ui.open);
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
        assert!(!state.complete_table_export.current(token));
        assert!(context_matches(&state));
    }

    #[test]
    fn escape_closes_the_export_modal_like_cancel() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.complete_table_export.begin_worker(token).unwrap();
        assert_eq!(
            state.complete_table_export.phase(),
            &Phase::Running {
                rows: 0,
                pages: 0,
                elapsed_ms: 0,
            }
        );

        let mut rt = Runtime::new(
            state,
            export_runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.complete_table_export_ui.open);
        assert_eq!(rt.state.complete_table_export.phase(), &Phase::Idle);
    }

    #[test]
    fn missing_preflight_handle_keeps_the_modal_open_with_an_in_modal_retry() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let dir =
            std::env::temp_dir().join(format!("mydbms-export-preflight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        state.engine = Some(
            my_dbms_ffi::ExplorerEngine::open(
                dir.join("state.sqlite").to_string_lossy().into_owned(),
            )
            .expect("isolated test engine"),
        );
        open(&mut state);
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);
        begin_preflight(&mut state, &mut Tx::default(), Format::JsonLines);
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);

        assert!(state.complete_table_export_ui.open);
        assert!(!state.complete_table_export_ui.preflight);
        assert_eq!(
            state.complete_table_export_ui.preflight_error.as_deref(),
            Some("The app is not ready to export. Try again.")
        );
        assert_eq!(
            state.complete_table_export_ui.last_format,
            Format::JsonLines
        );

        let mut rt = Runtime::new(
            state,
            export_runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0 / 60.0);
        let keys: Vec<_> = rt
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(keys
            .iter()
            .any(|key| key == "complete-export-preflight-error"));
        assert!(keys
            .iter()
            .any(|key| key == "complete-export-preflight-retry"));
    }

    #[test]
    fn synthetic_worker_failure_settles_the_export_flow_with_a_retry() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let tab = active_tab_id(&state).expect("export owner tab");
        let token = state
            .complete_table_export
            .request()
            .expect("destination token");
        state.complete_table_export.begin_worker(token).unwrap();
        apply_finish(
            &mut state,
            &tab,
            token,
            Err(complete_table_export::CompleteTableExportError::ReadFailed),
        );
        assert_eq!(state.complete_table_export.phase(), &Phase::Failed);
        apply_progress(
            &mut state,
            &tab,
            token,
            ExportProgress {
                rows: 50,
                ..Default::default()
            },
        );
        assert_eq!(
            state.complete_table_export.phase(),
            &Phase::Failed,
            "a late progress callback must not revive a settled worker"
        );
        restart(&mut state);
        assert!(state.complete_table_export_ui.open);
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
    }

    #[test]
    fn clicked_export_before_first_selection_preserves_target_on_format_retry() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.table = None;
        state.complete_table_export_ui.test_preflight_estimate = Some(Some(0));
        let target = ExportContext {
            profile_id: state.profile.clone().unwrap(),
            database: state.database.clone().unwrap(),
            table: "clicked_table".into(),
            estimated_rows: None,
        };
        open_for_target(&mut state, target, Format::Csv, &mut Tx::default());
        assert!(state.complete_table_export_ui.open);
        assert!(state.table.is_none());
        assert!(context_matches(&state));
        state.complete_table_export.cancel();
        state.complete_table_export_ui.test_preflight_estimate = Some(Some(0));
        begin_preflight(&mut state, &mut Tx::default(), Format::JsonLines);
        let (token, _) =
            complete_table_export_host::save_dialog_options(&state.complete_table_export).unwrap();
        let request = state.complete_table_export.prepare_worker(token).unwrap();
        assert_eq!(request.context.table, "clicked_table");
        assert_eq!(request.format, Format::JsonLines);
        assert!(state.table.is_none());
    }

    #[test]
    fn old_worker_and_dialog_callbacks_do_not_close_a_new_tab_export() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let old_tab = active_tab_id(&state).unwrap();
        let old_token = state.complete_table_export.request().unwrap();
        state.complete_table_export.begin_worker(old_token).unwrap();
        tabs_host::duplicate(&mut state);
        open(&mut state);
        let new_token = state.complete_table_export.request().unwrap();
        let new_cancel = state.complete_table_export.begin_worker(new_token).unwrap();
        assert!(!accept_export_callback(&mut state, &old_tab, old_token));
        apply_progress(
            &mut state,
            &old_tab,
            old_token,
            ExportProgress {
                rows: 200,
                ..Default::default()
            },
        );
        apply_finish(&mut state, &old_tab, old_token, Ok(200));
        assert!(state.complete_table_export_ui.open);
        assert!(state.complete_table_export.current(new_token));
        assert_eq!(
            state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Running {
                rows: 0,
                pages: 0,
                elapsed_ms: 0,
            }
        );
        assert!(!new_cancel.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn old_preflight_does_not_close_a_reopened_flow_in_the_same_tab() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let tab = active_tab_id(&state).unwrap();
        let old_generation = state.complete_table_export_ui.generation;
        open(&mut state);
        assert!(!accept_preflight_callback(&mut state, old_generation, &tab));
        assert!(state.complete_table_export_ui.open);
        let generation = state.complete_table_export_ui.generation;
        assert!(accept_preflight_callback(&mut state, generation, &tab));
    }

    #[test]
    fn switching_to_a_same_context_tab_cancels_the_owned_export() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        let cancel = state.complete_table_export.begin_worker(token).unwrap();
        let page_generation = state.page_generation;
        let source_tab = active_tab_id(&state).unwrap();
        tabs_host::duplicate(&mut state);
        assert_ne!(active_tab_id(&state).as_deref(), Some(source_tab.as_str()));
        assert_eq!(state.profile.as_deref(), Some("fixture-profile"));
        assert_eq!(state.database.as_deref(), Some("fixture_database"));
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        assert!(!ensure_context(&mut state));
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(!state.complete_table_export_ui.open);
        assert_eq!(state.page_generation, page_generation);
    }

    fn install_test_handle() -> (rune::App<State>, Option<rune::AppHandle<State>>) {
        let sink = rune::App::new(rune::AppSpec::new(
            "export dispatch worker sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        let previous = ACTIVE_HANDLE.with(|handle| {
            let previous = handle.lock().expect("handle lock").clone();
            *handle.lock().expect("handle lock") = Some(sink.handle());
            previous
        });
        (sink, previous)
    }

    fn restore_test_handle(previous: Option<rune::AppHandle<State>>, sink: rune::App<State>) {
        ACTIVE_HANDLE.with(|handle| *handle.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn open_refuses_a_missing_table_or_a_missing_tab() {
        let mut state = State::default();
        open(&mut state);
        assert_eq!(
            state.status,
            "Unavailable: select a table before exporting it."
        );

        let mut state = State::default();
        state.profile = Some("fixture-profile".into());
        state.database = Some("fixture_database".into());
        state.table = Some("fixture_events".into());
        open(&mut state);
        assert_eq!(
            state.status,
            "Unavailable: select a table tab before exporting it."
        );
        assert!(!state.complete_table_export_ui.open);
    }

    #[test]
    fn clicked_target_rejects_a_missing_or_foreign_database() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let foreign = ExportContext {
            profile_id: "other-profile".into(),
            database: state.database.clone().unwrap(),
            table: "events".into(),
            estimated_rows: None,
        };
        open_for_target(&mut state, foreign, Format::Csv, &mut Tx::default());
        assert_eq!(
            state.status,
            "Unavailable: the export target is outside the active database."
        );

        let context = ExportContext {
            profile_id: state.profile.clone().unwrap(),
            database: state.database.clone().unwrap(),
            table: "events".into(),
            estimated_rows: None,
        };
        state.database = None;
        open_for_target(&mut state, context, Format::Csv, &mut Tx::default());
        assert_eq!(
            state.status,
            "Unavailable: select a database before exporting a table."
        );
        assert!(!state.complete_table_export_ui.open);
    }

    #[test]
    fn preflight_closes_a_flow_whose_context_moved_before_the_retry() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        state.table = Some("another_table".into());
        begin_preflight(&mut state, &mut Tx::default(), Format::Json);
        assert!(!state.complete_table_export_ui.open);
    }

    #[test]
    fn preflight_worker_and_stale_or_moved_callbacks_are_fenced() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!(
                        "mydbms-export-dispatch-preflight-{}.sqlite",
                        std::process::id()
                    ))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated engine"),
        );
        open(&mut state);
        let tab = active_tab_id(&state).unwrap();
        let generation = state.complete_table_export_ui.generation;
        begin_preflight(&mut state, &mut Tx::default(), Format::Csv);
        assert!(state.complete_table_export_ui.preflight);
        assert!(!accept_preflight_callback(&mut state, generation, &tab));
        assert!(!accept_preflight_callback(
            &mut state,
            generation,
            "another-tab"
        ));

        state.table = Some("another_table".into());
        assert!(!accept_preflight_callback(
            &mut state,
            generation.wrapping_add(1),
            &tab
        ));
        assert!(!state.complete_table_export_ui.open);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn modal_actions_and_polling_close_or_keep_only_the_owned_flow() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        assert!(!ensure_context(&mut state));
        open(&mut state);
        let generation = state.complete_table_export_ui.generation;
        let tab = active_tab_id(&state).unwrap();
        assert!(ensure_context(&mut state));
        let mut tx = Tx::default();
        assert!(poll(&mut state, &mut tx));
        restart(&mut state);
        assert!(!accept_preflight_callback(&mut state, generation, &tab));
        dismiss(&mut state);
        assert!(!state.complete_table_export_ui.open);
        modal_key(
            &mut state,
            &rune::KeyEvent {
                key: rune::Key::Escape,
                mods: rune::Mods::default(),
            },
            &mut Tx::default(),
        );
        assert!(!modal_key(
            &mut state,
            &rune::KeyEvent {
                key: rune::Key::Enter,
                mods: rune::Mods::default(),
            },
            &mut Tx::default()
        ));
    }

    #[test]
    fn save_dialog_guards_the_token_context_and_cancelled_answer() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.complete_table_export_ui.tab_id = None;
        state.choose_export_file(token, &mut Tx::default());
        assert!(
            !state.complete_table_export_ui.open,
            "a missing tab id closes"
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.choose_export_file(
            Token {
                session: token.session,
                generation: token.generation.wrapping_add(1),
            },
            &mut Tx::default(),
        );
        assert!(state.complete_table_export_ui.open);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.complete_table_export.cancel();
        state.choose_export_file(token, &mut Tx::default());
        assert!(
            state.complete_table_export_ui.open,
            "no dialog options leaves the retryable modal open"
        );
    }

    #[test]
    fn export_worker_guards_missing_context_token_engine_and_handle() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        let path = std::path::PathBuf::from("/tmp/unused.csv");
        state.table = Some("moved".into());
        state.start_export_worker(token, path.clone());
        assert!(!state.complete_table_export_ui.open);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        state.start_export_worker(
            Token {
                session: 999,
                generation: 999,
            },
            path.clone(),
        );
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.engine = None;
        state.start_export_worker(token, path.clone());
        assert_eq!(state.complete_table_export.phase(), &Phase::Failed);

        let (sink, previous) = install_test_handle();
        ACTIVE_HANDLE.with(|handle| *handle.lock().expect("handle lock") = None);
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!(
                        "mydbms-export-dispatch-worker-{}.sqlite",
                        std::process::id()
                    ))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated engine"),
        );
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        state.start_export_worker(token, path);
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn a_tabless_flow_with_no_owner_still_reaches_the_worker_guard() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        state.tabs = None;
        state.complete_table_export_ui.tab_id = None;
        let token = state.complete_table_export.request().unwrap();
        state.choose_export_file(token, &mut Tx::default());
        assert!(!state.complete_table_export_ui.open);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!(
                        "mydbms-export-tabless-{}.sqlite",
                        std::process::id()
                    ))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated engine"),
        );
        open(&mut state);
        state.tabs = None;
        state.complete_table_export_ui.tab_id = None;
        let token = state.complete_table_export.request().unwrap();
        state.start_export_worker(
            token,
            std::path::PathBuf::from("/tmp/mydbms-tabless-unused.csv"),
        );
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn confirm_without_a_pending_large_table_is_inert() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        confirm(&mut state, &mut Tx::default());
        assert!(state.complete_table_export_ui.open);
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
    }

    #[test]
    fn worker_spawn_settles_a_failed_export_without_a_connection() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!(
                        "mydbms-export-worker-{}.sqlite",
                        std::process::id()
                    ))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated engine"),
        );
        open(&mut state);
        let token = state.complete_table_export.request().unwrap();
        let path =
            std::env::temp_dir().join(format!("mydbms-export-worker-{}.csv", std::process::id()));
        state.start_export_worker(token, path.clone());
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = std::fs::remove_file(&path);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn progress_helpers_throttle_only_when_configured_and_format_elapsed_as_minutes() {
        let base = Instant::now();
        assert!(!elapsed_at_least(
            base,
            base + Duration::from_millis(249),
            Duration::from_millis(250)
        ));
        assert!(elapsed_at_least(
            base,
            base + Duration::from_millis(250),
            Duration::from_millis(250)
        ));
        assert!(
            should_report_progress(base, base + Duration::from_nanos(1)),
            "test builds keep fake-worker updates deterministic"
        );
        assert_eq!(format_export_elapsed(Duration::from_secs(0)), "0:00");
        assert_eq!(format_export_elapsed(Duration::from_secs(65)), "1:05");
        assert_eq!(format_export_elapsed(Duration::from_secs(600)), "10:00");
    }

    #[test]
    fn worker_start_records_its_clock_and_clears_any_background_state() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!(
                        "mydbms-export-worker-start-{}.sqlite",
                        std::process::id()
                    ))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated engine"),
        );
        open(&mut state);
        state.complete_table_export_ui.background = true;
        state.complete_table_export_ui.started_at = Some(Instant::now());
        let token = state.complete_table_export.request().unwrap();
        let path = std::env::temp_dir().join(format!(
            "mydbms-export-worker-start-{}.csv",
            std::process::id()
        ));
        state.start_export_worker(token, path.clone());
        assert!(state.complete_table_export_ui.started_at.is_some());
        assert!(!state.complete_table_export_ui.background);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = std::fs::remove_file(&path);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn background_action_appears_only_after_five_seconds_of_running() {
        for (elapsed, expected) in [
            (Duration::from_secs(4), false),
            (Duration::from_secs(5), true),
        ] {
            let (state, _, _, _) = running_export_state();
            let mut state = state;
            state.complete_table_export_ui.started_at =
                Some(Instant::now().checked_sub(elapsed).unwrap());
            let elements = export_runtime(state).elements();
            assert_eq!(
                elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some("complete-export-background")),
                expected,
                "background action at {elapsed:?}"
            );
        }
    }

    #[test]
    fn background_export_hides_the_modal_and_tolerates_browsing_another_table() {
        let (mut state, token, tab, flag) = running_export_state();
        state.complete_table_export_ui.started_at = Some(Instant::now());
        move_to_background(&mut state);
        assert!(state.complete_table_export_ui.background);
        let mut runtime = export_runtime(state);
        let elements = runtime.elements();
        assert!(!elements.iter().any(|element| {
            element.key.as_deref() == Some("complete-table-export-modal")
                || element.key.as_deref() == Some("complete-table-export-modal-layer")
        }));

        runtime.state.table = Some("another_table".into());
        let mut tx = Tx::default();
        assert!(
            poll(&mut runtime.state, &mut tx),
            "poll keeps waking in background"
        );
        assert!(runtime.state.complete_table_export_ui.open);
        assert!(!flag.load(Ordering::Acquire));
        apply_progress(
            &mut runtime.state,
            &tab,
            token,
            ExportProgress {
                rows: 42,
                ..Default::default()
            },
        );
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &Phase::Running {
                rows: 42,
                pages: 0,
                elapsed_ms: 0,
            }
        );
    }

    #[test]
    fn background_export_still_cancels_on_a_tab_change() {
        let (mut state, token, old_tab, flag) = running_export_state();
        move_to_background(&mut state);
        tabs_host::duplicate(&mut state);
        assert!(!ensure_context(&mut state));
        assert!(flag.load(Ordering::Acquire));
        assert!(!state.complete_table_export_ui.open);
        apply_progress(
            &mut state,
            &old_tab,
            token,
            ExportProgress {
                rows: 100,
                ..Default::default()
            },
        );
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
    }

    #[test]
    fn show_progress_reopens_the_modal_and_cancel_closes_a_background_export() {
        let (mut state, _, _, _) = running_export_state();
        move_to_background(&mut state);
        show_progress(&mut state);
        assert!(!state.complete_table_export_ui.background);
        let elements = export_runtime(state).elements();
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("complete-table-export-modal")));

        let (mut state, _, _, second_flag) = running_export_state();
        move_to_background(&mut state);
        cancel(&mut state);
        assert!(!state.complete_table_export_ui.open);
        assert!(!state.complete_table_export_ui.background);
        assert!(state.complete_table_export_ui.started_at.is_none());
        assert!(second_flag.load(Ordering::Acquire));
    }

    #[test]
    fn completion_reopens_the_modal_with_the_final_row_count() {
        let (mut state, token, tab, _) = running_export_state();
        state.complete_table_export_ui.started_at = Some(Instant::now());
        move_to_background(&mut state);
        apply_finish(&mut state, &tab, token, Ok(200));
        assert!(!state.complete_table_export_ui.background);
        assert_eq!(
            state.complete_table_export.phase(),
            &Phase::Complete { rows: 200 }
        );
        let elements = export_runtime(state).elements();
        assert!(elements.iter().any(|element| {
            element
                .text
                .as_deref()
                .is_some_and(|text| text.contains("200 rows"))
        }));
    }

    #[test]
    fn cancelled_finish_closes_the_background_export() {
        let (mut state, token, tab, _) = running_export_state();
        move_to_background(&mut state);
        apply_finish(
            &mut state,
            &tab,
            token,
            Err(complete_table_export::CompleteTableExportError::Cancelled),
        );
        assert!(!state.complete_table_export_ui.open);
        assert!(!state.complete_table_export_ui.background);
        assert_eq!(state.complete_table_export.phase(), &Phase::Idle);
    }

    #[test]
    fn move_to_background_is_inert_unless_a_worker_is_running() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state);
        move_to_background(&mut state);
        assert!(!state.complete_table_export_ui.background);

        let (mut state, token, _, _) = running_export_state();
        state.complete_table_export.finish(token, Ok(1));
        move_to_background(&mut state);
        assert!(!state.complete_table_export_ui.background);
    }
}
