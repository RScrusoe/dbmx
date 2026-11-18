//! Rune owner adapter for the mounted diagnostics host.
use super::*;
use diagnostics_host::Host as _;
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
                    return;
                };
                std::thread::spawn(move || {
                    let result = diagnostics_host::run_effect(api.as_ref(), work);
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
        let result = diagnostics_view::application_logs_host::run_effect(service.as_ref(), effect);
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
    use rune::{Key, KeyEvent};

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
}
