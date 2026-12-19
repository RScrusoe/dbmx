//! Rune owner adapter for the mounted diagnostics host.
use super::*;
use diagnostics_host::Host as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

impl diagnostics_host::Host for State {
    fn diagnostics(&self) -> &diagnostics_host::HostState {
        &self.diagnostics
    }
    fn diagnostics_mut(&mut self) -> &mut diagnostics_host::HostState {
        &mut self.diagnostics
    }
    fn diagnostics_api(&self) -> Arc<dyn diagnostics::Api> {
        self.engine
            .clone()
            .map(|e| Arc::new(diagnostics::FfiApi(e)) as Arc<dyn diagnostics::Api>)
            .unwrap_or_else(|| Arc::new(AbsentApi))
    }

    /// Plan-lab EXPLAIN runs on its own worker and token. It never calls the
    /// query console's `prepare_explain`/`dispatch_explain`, so an active SQL
    /// console query is neither superseded nor cancelled.
    fn diagnostics_plan_lab_explain(
        &mut self,
        analyze: bool,
        generation: u64,
        token: query::QueryExecutionToken,
    ) {
        let session = self.diagnostics.session();
        let Some(context) = self.diagnostics.plan_lab.context.clone() else {
            return;
        };
        let refuse = |state: &mut State, message: &str| {
            let _ = state.diagnostics.plan_lab.settle(
                generation,
                session,
                &context,
                Err(message.to_owned()),
            );
        };
        let Some(engine) = self.engine.clone() else {
            refuse(self, "The explain plan could not be started.");
            return;
        };
        let profile_id = context.profile.clone();
        let Some(profile) = self.profiles.iter().find(|p| p.id == profile_id) else {
            refuse(self, "The explain plan could not be started.");
            return;
        };
        let engine_kind = profile.engine;
        let Some(request) = self.displayed_browse_request.clone() else {
            refuse(
                self,
                "The current view is no longer available for an explain.",
            );
            return;
        };
        let installed = SelectedExportContext::capture(self);
        let matches_installed = request.context.tab == installed.tab
            && request.context.session == installed.session
            && request.context.profile == installed.profile
            && request.context.database == installed.database
            && request.context.table == installed.table;
        if !matches_installed
            || self.database.as_deref() != Some(context.database.as_str())
            || self.table.as_deref() != Some(context.table.as_str())
        {
            refuse(self, "The current view changed. Run the explain again.");
            return;
        }
        let columns = self.grid.column_metadata();
        if columns.is_empty() {
            refuse(
                self,
                "The current view is no longer available for an explain.",
            );
            return;
        }
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            refuse(self, "The explain plan could not be started.");
            return;
        };

        let database = context.database.clone();
        let table = context.table.clone();
        let worker_context = context.clone();
        std::thread::spawn(move || {
            // `None` means the token cancelled the request; the engine's own
            // ANALYZE policy gate is re-checked here before any worker exists.
            // A panic must still post a completion, or the plan-lab token and
            // its busy flag stay latched for the rest of the session.
            let outcome: Option<diagnostics::PlanLabOutcome> =
                match catch_unwind(AssertUnwindSafe(|| {
                    let sql = match engine.render_browse_sql(
                        database.clone(),
                        table.clone(),
                        columns,
                        request.input,
                    ) {
                        Ok(sql) => sql,
                        Err(_) => {
                            return Some(Err(
                                "The SQL for the current view could not be generated.".to_owned(),
                            ));
                        }
                    };
                    if analyze && !my_dbms_ffi::query_is_read_only(&sql) {
                        return Some(Err(
                            "Explain analyze only runs for read-only statements.".to_owned()
                        ));
                    }
                    let api = query::FfiQueryApi::new(&engine);
                    let explain_request = query::ExplainExecutionRequest {
                        generation,
                        profile_id: profile_id.clone(),
                        database: database.clone(),
                        sql: sql.clone(),
                        analyze,
                        token,
                    };
                    match query::execute_explain_request(&api, &explain_request) {
                        Ok(Some(plan)) => Some(Ok(diagnostics::build_plan_lab_result(
                            &plan,
                            sql,
                            analyze,
                            database.clone(),
                            table.clone(),
                            format!("{engine_kind:?}"),
                        ))),
                        Ok(None) => None,
                        Err(error) => Some(Err(query::safe_error_message(error, engine_kind))),
                    }
                })) {
                    Ok(outcome) => outcome,
                    Err(_) => Some(Err("The explain plan could not be completed.".to_owned())),
                };
            handle.update(move |state, _| {
                let session = state.diagnostics.session();
                match outcome {
                    None => {
                        let _ = state.diagnostics.plan_lab.settle_cancelled(
                            generation,
                            session,
                            &worker_context,
                        );
                    }
                    Some(outcome) => {
                        let _ = state.diagnostics.plan_lab.settle(
                            generation,
                            session,
                            &worker_context,
                            outcome,
                        );
                    }
                }
            });
        });
    }
}

/// Recompute whether the Diagnostics route has a live browse view to explain.
/// Tab/session/profile/database changes fence and clear retained plan work.
pub(super) fn refresh_plan_lab_context(state: &mut State) {
    if state.route != Route::Diagnostics || !state.diagnostics.visible {
        return;
    }
    let available = state.engine.is_some()
        && state.has_page
        && state.displayed_browse_request.is_some()
        && state.table.is_some()
        && state.grid.column_count() > 0;
    if !available {
        if state.diagnostics.plan_lab.context.is_some() {
            state.diagnostics.plan_lab.invalidate();
            state.diagnostics.plan_lab.context = None;
        }
        return;
    }

    // This runs on every frame. Compare borrowed context fields first and
    // allocate the five owned strings only when the browse context changed.
    let unchanged = {
        let (tab, session) = state
            .tabs
            .as_ref()
            .map(|tabs| (tabs.active().id.as_str(), tabs.active().session_id.as_str()))
            .unwrap_or(("", "rune-main"));
        let profile = state.profile.as_deref().unwrap_or("");
        let database = state.database.as_deref().unwrap_or("");
        let table = state.table.as_deref().unwrap_or("");
        state
            .diagnostics
            .plan_lab
            .context
            .as_ref()
            .is_some_and(|context| {
                context.tab == tab
                    && context.tab_session == session
                    && context.profile == profile
                    && context.database == database
                    && context.table == table
            })
    };
    if unchanged {
        return;
    }

    let (tab, session) = state
        .tabs
        .as_ref()
        .map(|tabs| (tabs.active().id.as_str(), tabs.active().session_id.as_str()))
        .unwrap_or(("", "rune-main"));
    let profile = state.profile.as_deref().unwrap_or("");
    let database = state.database.as_deref().unwrap_or("");
    let table = state.table.as_deref().unwrap_or("");
    state.diagnostics.plan_lab.invalidate();
    state.diagnostics.plan_lab.context = Some(crate::diagnostics::PlanLabContext {
        tab: tab.to_owned(),
        tab_session: session.to_owned(),
        profile: profile.to_owned(),
        database: database.to_owned(),
        table: table.to_owned(),
    });
}

pub(super) struct AbsentApi;
impl diagnostics::Api for AbsentApi {
    fn set_enabled(&self, _: bool) {}
    fn snapshot(&self, _: u32) -> my_dbms_ffi::DiagnosticsSnapshotRecord {
        my_dbms_ffi::DiagnosticsSnapshotRecord {
            events: Vec::new(),
            stats: my_dbms_ffi::DiagnosticsStatsRecord {
                enabled: false,
                event_count: 0,
                retained_bytes: 0,
                recorded_events: 0,
                evicted_events: 0,
                oversize_dropped_events: 0,
                contention_dropped_events: 0,
                dropped_events: 0,
                statement_count: 0,
                success_count: 0,
                error_count: 0,
                timeout_count: 0,
                total_duration_us: 0,
                minimum_duration_us: None,
                maximum_duration_us: None,
                average_duration_us: None,
                p50_duration_us: None,
                p95_duration_us: None,
                rows_returned: 0,
                columns_returned: 0,
                bytes_returned: None,
                cache_hits: 0,
                cache_misses: 0,
                cache_evictions: 0,
                explorer_reused_count: 0,
                explorer_new_count: 0,
                operation_counts: Vec::new(),
            },
        }
    }
    fn clear(&self) {}
}

/// A synthetic completion that releases the token and busy flag after a worker
/// panic. Copy effects carry no recorder token in this dispatcher and stay
/// settled by their own clipboard path.
fn synthetic_work_result(effect: diagnostics_host::Effect) -> Option<diagnostics_host::WorkResult> {
    match effect {
        diagnostics_host::Effect::Poll => Some(diagnostics_host::WorkResult::Poll(
            diagnostics::Api::snapshot(&AbsentApi, 0),
        )),
        diagnostics_host::Effect::Action(action) => Some(diagnostics_host::WorkResult::Action(
            action,
            diagnostics::WorkerResult::Done,
        )),
        _ => None,
    }
}

/// Runs one recorder effect on a worker. A panic must not drop the completion
/// trampoline: the token, in-flight effect, and model state need a terminal
/// result even when the FFI layer unwinds.
fn run_diagnostics_effect(
    api: &dyn diagnostics::Api,
    effect: diagnostics_host::Effect,
) -> Option<diagnostics_host::WorkResult> {
    let fallback = effect.clone();
    match catch_unwind(AssertUnwindSafe(|| {
        diagnostics_host::run_effect(api, effect)
    })) {
        Ok(result) => result,
        Err(_) => synthetic_work_result(fallback),
    }
}

/// Drain exactly one queued operation. All FFI calls run off the Rune thread.
pub(super) fn drain(state: &mut State, tx: &mut Tx) {
    if let Some((token, effect)) = state.diagnostics.take_effect() {
        match effect {
            diagnostics_host::Effect::CopySql { event_id, sql } => {
                diagnostics_host::deliver_copy(&mut state.diagnostics, token, event_id, &sql, tx);
            }
            diagnostics_host::Effect::CopyParameters {
                event_id,
                parameters,
            } => {
                diagnostics_host::deliver_parameters_copy(
                    &mut state.diagnostics,
                    token,
                    event_id,
                    &parameters,
                    tx,
                );
            }
            work => {
                let api = state.diagnostics_api();
                let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
                let Some(handle) = handle else {
                    state.diagnostics.restore_effect(token, work);
                    drain_application_logs(state);
                    return;
                };
                std::thread::spawn(move || {
                    let result = run_diagnostics_effect(api.as_ref(), work);
                    handle.update(move |state, tx| {
                        if let Some(result) = result {
                            settle_work_result(state, token, result);
                        }
                        drain(state, tx);
                    });
                });
            }
        }
    }
    drain_application_logs(state);
}

fn settle_work_result(
    state: &mut State,
    token: diagnostics_host::WorkToken,
    result: diagnostics_host::WorkResult,
) {
    let recorder_action = matches!(
        &result,
        diagnostics_host::WorkResult::Action(
            diagnostics_host::HostAction::Start
                | diagnostics_host::HostAction::Resume
                | diagnostics_host::HostAction::Pause,
            _
        )
    );
    let accepted = diagnostics_host::complete(&mut state.diagnostics, token, result);
    if accepted && recorder_action && state.engine.is_none() {
        state.diagnostics.model.stop();
        state.diagnostics.model.error =
            Some("Diagnostics unavailable until the database engine is ready.".into());
    }
}

/// Application-log work is independent from recorder work, but it shares the
/// same Rune owner and worker lifecycle. It is only enqueued by the explicit
/// Diagnostics menu and performs filesystem/process work off the UI thread.
fn drain_application_logs(state: &mut State) {
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone())) else {
        return;
    };
    let Some(logs) = state.diagnostics.application_logs.as_mut() else {
        return;
    };
    let service = logs.service();
    let Some((token, effect)) = logs.take_effect() else {
        return;
    };
    std::thread::spawn(move || {
        let result = match catch_unwind(AssertUnwindSafe(|| {
            diagnostics_view::application_logs_host::run_effect(service.as_ref(), effect)
        })) {
            Ok(result) => result,
            Err(_) => Err("The application log operation failed unexpectedly.".to_owned()),
        };
        handle.update(move |state, _tx| {
            if let Some(logs) = state.diagnostics.application_logs.as_mut() {
                diagnostics_view::application_logs_host::complete(logs, token, result);
            }
            drain_application_logs(state);
        });
    });
}

/// Drive polling on Rune's frame clock; wake only while capture is visible.
/// AppHandle::update is asynchronous, so a worker must not read a flag
/// immediately after queuing it to decide whether another tick is needed.
pub(super) fn poll(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    if state.route != Route::Diagnostics && state.diagnostics.visible {
        state.diagnostics.close();
    }
    refresh_plan_lab_context(state);
    let now_ms = (now.max(0.0) * 1000.0) as u64;
    let started = state.diagnostics.request_poll(now_ms);
    drain(state, tx);
    let logs_pending = state
        .diagnostics
        .application_logs
        .as_ref()
        .is_some_and(|logs| logs.status != diagnostics_view::application_logs_host::Status::Idle);
    if state.diagnostics.visible
        && (state.diagnostics.model.state == diagnostics::CaptureState::Capturing || logs_pending)
    {
        tx.wake_after(Duration::from_millis(diagnostics_host::POLL_INTERVAL_MS));
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};

    fn test_engine(label: &str) -> Arc<ExplorerEngine> {
        let dir = std::env::temp_dir().join(format!(
            "mydbms-diag-dispatch-{}-{}",
            label,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated test engine")
    }

    fn shortcut_pause_toggle(state: &mut State) {
        let mut mods = KeyEvent {
            key: Key::Text("p".into()),
            mods: Default::default(),
        }
        .mods;
        mods.cmd = true;
        mods.shift = true;
        assert!(diagnostics_host::on_key(
            state,
            &KeyEvent {
                key: Key::Text("p".into()),
                mods,
            }
        ));
    }

    #[test]
    fn plan_lab_context_refresh_compares_before_capturing_and_clears_when_unavailable() {
        let mut state = State::default();
        state.route = Route::Diagnostics;
        state.diagnostics.open();

        refresh_plan_lab_context(&mut state);
        assert!(state.diagnostics.plan_lab.context.is_none());
        let generation = state.diagnostics.plan_lab.generation;
        refresh_plan_lab_context(&mut state);
        assert_eq!(state.diagnostics.plan_lab.generation, generation);

        state.diagnostics.plan_lab.context = Some(crate::diagnostics::PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        });
        refresh_plan_lab_context(&mut state);
        assert!(state.diagnostics.plan_lab.context.is_none());
        assert_ne!(state.diagnostics.plan_lab.generation, generation);

        fixture_grid_scene(&mut state);
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        state.engine = Some(test_engine("context"));
        state.displayed_browse_request = Some(DisplayedBrowseRequest {
            context: SelectedExportContext::capture(&state),
            input: my_dbms_ffi::TableBrowseInput {
                offset: 0,
                page_size: my_dbms_ffi::BrowsePageSize::TwentyFive,
                sort: None,
                filters: vec![],
                default_sort: None,
            },
        });

        refresh_plan_lab_context(&mut state);
        let context = state
            .diagnostics
            .plan_lab
            .context
            .clone()
            .expect("live browse view");
        assert_eq!(context.table.as_str(), "fixture_events");
        let generation = state.diagnostics.plan_lab.generation;
        refresh_plan_lab_context(&mut state);
        assert_eq!(
            state.diagnostics.plan_lab.generation, generation,
            "an unchanged browse context must not invalidate retained plan work"
        );

        state.table = Some("other_table".into());
        refresh_plan_lab_context(&mut state);
        assert_eq!(
            state
                .diagnostics
                .plan_lab
                .context
                .as_ref()
                .map(|c| c.table.as_str()),
            Some("other_table")
        );
        assert_ne!(state.diagnostics.plan_lab.generation, generation);
    }

    fn complete_queued_recorder_action(state: &mut State, engine_available: bool) {
        let (token, effect) = state
            .diagnostics
            .take_effect()
            .expect("shortcut queues one recorder effect");
        assert!(matches!(effect, diagnostics_host::Effect::Action(_)));
        let result = diagnostics_host::run_effect(&AbsentApi, effect).expect("worker result");
        state.engine = engine_available.then(|| test_engine("completion"));
        settle_work_result(state, token, result);
    }

    struct PanicApi;
    impl diagnostics::Api for PanicApi {
        fn set_enabled(&self, _: bool) {
            panic!("simulated FFI worker panic")
        }
        fn snapshot(&self, _: u32) -> my_dbms_ffi::DiagnosticsSnapshotRecord {
            panic!("simulated FFI worker panic")
        }
        fn clear(&self) {
            panic!("simulated FFI worker panic")
        }
    }

    #[test]
    fn panicking_recorder_worker_posts_a_settling_completion() {
        let action = diagnostics_host::HostAction::Pause;
        let result = run_diagnostics_effect(&PanicApi, diagnostics_host::Effect::Action(action))
            .expect("a panic must still produce a completion");
        assert!(matches!(
            result,
            diagnostics_host::WorkResult::Action(actual, diagnostics::WorkerResult::Done)
                if actual == action
        ));
        let poll = run_diagnostics_effect(&PanicApi, diagnostics_host::Effect::Poll)
            .expect("a poll panic must still produce a completion");
        assert!(matches!(poll, diagnostics_host::WorkResult::Poll(_)));
    }

    #[test]
    fn panicking_recorder_worker_releases_its_in_flight_token() {
        let mut state = State::default();
        state.diagnostics.open();
        state.diagnostics.model.start();
        shortcut_pause_toggle(&mut state);
        let (token, effect) = state
            .diagnostics
            .take_effect()
            .expect("shortcut queued a recorder effect");
        let result = run_diagnostics_effect(&PanicApi, effect).expect("synthetic completion");
        settle_work_result(&mut state, token, result);

        // The no-engine settlement stops capture, so re-arm Capturing to queue
        // a second recorder effect; a latched token would make take_effect None.
        state.diagnostics.confirmation = None;
        state.diagnostics.model.start();
        shortcut_pause_toggle(&mut state);
        assert!(
            state.diagnostics.take_effect().is_some(),
            "the panicking worker's token must not stay latched in flight"
        );
    }

    struct NoopLogService;
    impl diagnostics_view::application_logs_host::SnapshotService for NoopLogService {
        fn create(
            &self,
        ) -> Result<
            std::path::PathBuf,
            crate::diagnostics_view::application_logs::ApplicationLogError,
        > {
            Ok(std::path::PathBuf::new())
        }
        fn open(
            &self,
            _: &std::path::Path,
            _: Option<&std::path::Path>,
        ) -> Result<(), crate::diagnostics_view::application_logs::ApplicationLogError> {
            Ok(())
        }
        fn reveal_folder(
            &self,
        ) -> Result<(), crate::diagnostics_view::application_logs::ApplicationLogError> {
            Ok(())
        }
    }

    #[test]
    fn missing_recorder_handle_keeps_both_independent_effects_queued() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);
        let mut state = State::default();
        state.diagnostics.open();
        state.diagnostics.model.start();
        state.diagnostics.application_logs = Some(
            diagnostics_view::application_logs_host::HostState::new(Arc::new(NoopLogService)),
        );
        state
            .diagnostics
            .application_logs
            .as_mut()
            .expect("application logs host")
            .request_reveal();
        shortcut_pause_toggle(&mut state);

        drain(&mut state, &mut Tx::default());

        assert!(
            state.diagnostics.take_effect().is_some(),
            "the recorder effect must be restored, not dropped"
        );
        assert_eq!(
            state
                .diagnostics
                .application_logs
                .as_ref()
                .expect("application logs host")
                .status,
            diagnostics_view::application_logs_host::Status::Preparing,
            "the log drain must still run on the handle-missing path"
        );
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
    }

    #[test]
    fn accepted_recorder_action_without_engine_stops_capture_and_surfaces_unavailable_error() {
        let mut state = State::default();
        state.diagnostics.open();

        state.diagnostics.model.start();
        shortcut_pause_toggle(&mut state);
        complete_queued_recorder_action(&mut state, false);
        assert_eq!(
            state.diagnostics.model.state,
            diagnostics::CaptureState::Off
        );
        assert_eq!(
            state.diagnostics.model.error.as_deref(),
            Some("Diagnostics unavailable until the database engine is ready.")
        );

        state.diagnostics.model.start();
        state.diagnostics.model.pause();
        state.diagnostics.model.error = None;
        shortcut_pause_toggle(&mut state);
        complete_queued_recorder_action(&mut state, true);
        assert_eq!(
            state.diagnostics.model.state,
            diagnostics::CaptureState::Capturing
        );
        assert!(state.diagnostics.model.error.is_none());
    }

    #[test]
    fn recorder_action_validated_against_engine_present_at_completion() {
        let mut state = State::default();
        state.diagnostics.open();

        // Dispatch the accepted recorder action while no engine is available.
        state.diagnostics.model.start();
        state.diagnostics.model.pause();
        shortcut_pause_toggle(&mut state);
        let (token, effect) = state
            .diagnostics
            .take_effect()
            .expect("shortcut queues one recorder effect");
        let result = diagnostics_host::run_effect(&AbsentApi, effect).expect("worker result");

        // Startup finishes during the FFI worker: engine is present at completion.
        state.engine = Some(test_engine("late-engine"));

        settle_work_result(&mut state, token, result);
        assert_eq!(
            state.diagnostics.model.state,
            diagnostics::CaptureState::Capturing
        );
        assert!(state.diagnostics.model.error.is_none());
    }

    #[test]
    fn drain_dispatches_one_effect_per_tick_and_holds_a_single_flight_token() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        let sink = App::new(AppSpec::new(
            "dispatch sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = Some(sink.handle()));

        let mut state = State::default();
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        state.diagnostics.model.start();
        shortcut_pause_toggle(&mut state);
        state.diagnostics.model.state = diagnostics::CaptureState::Paused;
        shortcut_pause_toggle(&mut state);
        let (first_token, first_effect) = state
            .diagnostics
            .take_effect()
            .expect("the pause toggle queued an effect");
        assert_eq!(
            first_effect,
            diagnostics_host::Effect::Action(diagnostics_host::HostAction::Pause)
        );
        assert!(state
            .diagnostics
            .restore_effect(first_token, first_effect.clone()));

        let mut tx = Tx::default();
        drain(&mut state, &mut tx);
        assert!(
            state.diagnostics.take_effect().is_none(),
            "the first effect stays in flight"
        );
        assert!(
            state
                .diagnostics
                .restore_effect(first_token, first_effect.clone()),
            "the drain claimed exactly the first effect"
        );

        drain(&mut state, &mut tx);
        assert!(
            state.diagnostics.take_effect().is_none(),
            "a second drain cannot dispatch while the token is in flight"
        );
        assert!(
            state
                .diagnostics
                .restore_effect(first_token, first_effect.clone()),
            "the later effect is still waiting behind the in-flight one"
        );
        let (token, effect) = state
            .diagnostics
            .take_effect()
            .expect("the in-flight effect is the head of the queue");
        assert_eq!(effect, first_effect);
        assert!(
            state.diagnostics.take_effect().is_none(),
            "the next effect remains queued until this one settles"
        );
        assert!(state.diagnostics.restore_effect(token, effect));

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn application_log_drain_claims_one_effect_at_a_time() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        let sink = App::new(AppSpec::new(
            "application log sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = Some(sink.handle()));

        let mut state = State::default();
        state.diagnostics.application_logs = Some(
            diagnostics_view::application_logs_host::HostState::new(Arc::new(NoopLogService)),
        );
        let logs = state
            .diagnostics
            .application_logs
            .as_mut()
            .expect("fake application log host");
        logs.request_default_open();
        assert_eq!(
            logs.status,
            diagnostics_view::application_logs_host::Status::Preparing
        );

        drain_application_logs(&mut state);
        let logs = state
            .diagnostics
            .application_logs
            .as_mut()
            .expect("fake application log host");
        assert!(
            logs.take_effect().is_none(),
            "the drain claimed the only queued effect"
        );
        drain_application_logs(&mut state);
        assert!(
            state
                .diagnostics
                .application_logs
                .as_mut()
                .expect("fake application log host")
                .take_effect()
                .is_none(),
            "a second tick must not claim another effect on the same token"
        );

        // A new Diagnostics visit clears the flight marker; the next effect can
        // then be dispatched on its own tick.
        let logs = state
            .diagnostics
            .application_logs
            .as_mut()
            .expect("fake application log host");
        logs.open();
        logs.request_reveal();
        drain_application_logs(&mut state);
        let logs = state
            .diagnostics
            .application_logs
            .as_mut()
            .expect("fake application log host");
        assert_eq!(
            logs.status,
            diagnostics_view::application_logs_host::Status::Preparing,
            "the reveal effect is in flight after its own drain"
        );
        assert!(
            logs.take_effect().is_none(),
            "the fresh reveal effect was claimed by this tick"
        );

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn poll_starts_one_snapshot_per_interval_and_stops_waking_away_from_diagnostics() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);

        fn poll_view(_: &State, _: &mut rune::Cx<State>) -> El {
            rune::text("poll fixture")
        }
        let mut state = State::default();
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        state.diagnostics.model.start();

        let mut runtime = Runtime::new(state, poll_view, (400.0, 300.0), Env::new(true, 1.0));
        runtime.poll = Some(diagnostics_dispatch::poll);
        runtime.frame(0.0);
        assert_eq!(runtime.state.diagnostics.last_poll_ms, Some(0));
        let wake = runtime
            .wake_deadline()
            .expect("an active capture arms the next poll");
        assert!(
            (0.2..=0.251).contains(&wake),
            "unexpected diagnostics poll wake: {wake}"
        );
        let (token, effect) = runtime
            .state
            .diagnostics
            .take_effect()
            .expect("with no owner handle the poll stays queued");
        assert_eq!(effect, diagnostics_host::Effect::Poll);

        runtime.frame(0.01);
        assert_eq!(
            runtime.state.diagnostics.last_poll_ms,
            Some(0),
            "no second snapshot starts inside the interval or while one is in flight"
        );
        let result = diagnostics_host::run_effect(&AbsentApi, effect).expect("worker result");
        assert!(diagnostics_host::complete(
            &mut runtime.state.diagnostics,
            token,
            result
        ));
        runtime.frame(0.30);
        assert!(
            runtime.state.diagnostics.last_poll_ms.unwrap() >= diagnostics_host::POLL_INTERVAL_MS,
            "the next tick starts a fresh snapshot after the interval"
        );

        runtime.state.route = Route::Browse;
        runtime.frame(0.35);
        assert!(!runtime.state.diagnostics.visible);
        assert!(
            runtime.wake_deadline().is_none(),
            "leaving Diagnostics stops the poll wake"
        );

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
    }

    fn arm_plan_lab(
        state: &mut State,
        context: crate::diagnostics::PlanLabContext,
    ) -> (u64, query::QueryExecutionToken) {
        let session = state.diagnostics.session();
        state.diagnostics.plan_lab.begin(context, session, false)
    }

    fn browse_context(state: &State) -> crate::diagnostics::PlanLabContext {
        crate::diagnostics::PlanLabContext {
            tab: tabs_host::active_tab_id(state),
            tab_session: tabs_host::active_session_id(state),
            profile: state.profile.clone().unwrap_or_default(),
            database: state.database.clone().unwrap_or_default(),
            table: state.table.clone().unwrap_or_default(),
        }
    }

    fn install_browse_request(state: &mut State) {
        state.displayed_browse_request = Some(DisplayedBrowseRequest {
            context: SelectedExportContext::capture(state),
            input: my_dbms_ffi::TableBrowseInput {
                offset: 0,
                page_size: my_dbms_ffi::BrowsePageSize::TwentyFive,
                sort: None,
                filters: Vec::new(),
                default_sort: None,
            },
        });
    }

    #[test]
    fn plan_lab_explain_refuses_each_unavailable_context() {
        let mut state = State::default();
        state.diagnostics_plan_lab_explain(false, 1, query::QueryExecutionToken::new());
        assert!(state.diagnostics.plan_lab.error.is_none());

        let context = crate::diagnostics::PlanLabContext {
            profile: "fixture-profile".into(),
            database: "fixture_database".into(),
            table: "fixture_events".into(),
            ..Default::default()
        };
        let (generation, token) = arm_plan_lab(&mut state, context.clone());
        state.engine = None;
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The explain plan could not be started.")
        );

        let mut state = State::default();
        let (generation, token) = arm_plan_lab(&mut state, context.clone());
        state.engine = Some(test_engine("missing-profile"));
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The explain plan could not be started.")
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(test_engine("no-browse-request"));
        let context = browse_context(&state);
        let (generation, token) = arm_plan_lab(&mut state, context);
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The current view is no longer available for an explain.")
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(test_engine("changed-view"));
        install_browse_request(&mut state);
        let mut changed = browse_context(&state);
        changed.table = "another_table".into();
        let (generation, token) = arm_plan_lab(&mut state, changed);
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The current view changed. Run the explain again.")
        );

        let context = browse_context(&state);
        let (generation, token) = arm_plan_lab(&mut state, context);
        state.grid = grid::GridState::default();
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The current view is no longer available for an explain.")
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(test_engine("no-handle"));
        install_browse_request(&mut state);
        let context = browse_context(&state);
        let (generation, token) = arm_plan_lab(&mut state, context);
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);
        state.diagnostics_plan_lab_explain(false, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.error.as_deref(),
            Some("The explain plan could not be started.")
        );
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
    }

    #[test]
    fn plan_lab_explain_starts_a_bounded_worker_for_a_live_browse_view() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        let sink = App::new(AppSpec::new(
            "plan lab sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = Some(sink.handle()));

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(test_engine("live-plan-lab"));
        install_browse_request(&mut state);
        let context = browse_context(&state);
        let (generation, token) = arm_plan_lab(&mut state, context);
        state.diagnostics_plan_lab_explain(true, generation, token);
        assert_eq!(
            state.diagnostics.plan_lab.phase,
            diagnostics::PlanLabPhase::Running
        );
        assert!(state.diagnostics.plan_lab.error.is_none());

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn absent_api_and_panic_fallbacks_return_terminal_results() {
        diagnostics::Api::set_enabled(&AbsentApi, true);
        let snapshot = diagnostics::Api::snapshot(&AbsentApi, 0);
        assert!(snapshot.events.is_empty());
        assert!(!snapshot.stats.enabled);
        diagnostics::Api::clear(&AbsentApi);

        for effect in [
            diagnostics_host::Effect::CopySql {
                event_id: 1,
                sql: "SELECT 1".into(),
            },
            diagnostics_host::Effect::CopyParameters {
                event_id: 1,
                parameters: "[]".into(),
            },
        ] {
            assert!(run_diagnostics_effect(&PanicApi, effect).is_none());
        }
        assert!(matches!(
            run_diagnostics_effect(
                &PanicApi,
                diagnostics_host::Effect::Action(diagnostics_host::HostAction::Clear)
            ),
            Some(diagnostics_host::WorkResult::Action(
                diagnostics_host::HostAction::Clear,
                diagnostics::WorkerResult::Done
            ))
        ));
    }

    #[test]
    fn panicking_application_log_worker_leaves_the_drain_in_its_preparing_state() {
        struct PanicLogService;
        impl diagnostics_view::application_logs_host::SnapshotService for PanicLogService {
            fn create(
                &self,
            ) -> Result<
                std::path::PathBuf,
                crate::diagnostics_view::application_logs::ApplicationLogError,
            > {
                panic!("simulated application log worker panic")
            }
            fn open(
                &self,
                _: &std::path::Path,
                _: Option<&std::path::Path>,
            ) -> Result<(), crate::diagnostics_view::application_logs::ApplicationLogError>
            {
                Ok(())
            }
            fn reveal_folder(
                &self,
            ) -> Result<(), crate::diagnostics_view::application_logs::ApplicationLogError>
            {
                Ok(())
            }
        }

        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        let sink = App::new(AppSpec::new(
            "panic log sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = Some(sink.handle()));

        let mut state = State::default();
        state.diagnostics.application_logs = Some(
            diagnostics_view::application_logs_host::HostState::new(Arc::new(PanicLogService)),
        );
        state
            .diagnostics
            .application_logs
            .as_mut()
            .unwrap()
            .request_default_open();
        drain_application_logs(&mut state);
        assert_eq!(
            state.diagnostics.application_logs.as_ref().unwrap().status,
            diagnostics_view::application_logs_host::Status::Preparing
        );

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn pending_application_logs_keep_the_poll_wake_armed() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);
        let mut state = State::default();
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        state.diagnostics.application_logs = Some(
            diagnostics_view::application_logs_host::HostState::new(Arc::new(NoopLogService)),
        );
        state
            .diagnostics
            .application_logs
            .as_mut()
            .unwrap()
            .request_reveal();

        fn poll_view(_: &State, _: &mut rune::Cx<State>) -> El {
            rune::text("log poll fixture")
        }
        let mut runtime = Runtime::new(state, poll_view, (400.0, 300.0), Env::new(true, 1.0));
        runtime.poll = Some(diagnostics_dispatch::poll);
        runtime.frame(0.0);
        assert!(runtime.wake_deadline().is_some());
        assert_eq!(
            runtime.state.diagnostics.model.state,
            diagnostics::CaptureState::Off
        );

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
    }
}
