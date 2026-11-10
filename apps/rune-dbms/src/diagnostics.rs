//! Bounded, session-only diagnostics controller for the Rune host.
//!
//! The Rust recorder clears itself when disabled. Keep the last bounded local
//! snapshot across pause; turning capture off and Clear are privacy boundaries.
use my_dbms_ffi::{DiagnosticsEventRecord, DiagnosticsSnapshotRecord, ExplorerEngine};
use std::sync::Arc;

pub const EVENT_LIMIT: usize = 2_000;
pub const TEXT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureState {
    #[default]
    Off,
    Capturing,
    Paused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    pub operation: Option<String>,
    pub failures_only: bool,
    pub slow_only: bool,
    pub slow_threshold_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: u64,
    pub timestamp_ms: u64,
    pub operation: String,
    pub database: Option<String>,
    pub table: Option<String>,
    pub sql: String,
    pub parameters: Vec<String>,
    pub outcome: String,
    pub duration_us: u64,
    pub rows: Option<u64>,
    pub columns: Option<u64>,
    pub bytes: Option<u64>,
    pub error: Option<String>,
    pub cache: Option<String>,
    pub explorer_reused: Option<bool>,
}
impl Event {
    fn from_record(r: DiagnosticsEventRecord) -> Self {
        Self {
            id: r.sequence,
            timestamp_ms: r.timestamp_ms,
            operation: r.operation,
            database: r.database,
            table: r.table,
            sql: bounded(r.sql.unwrap_or_else(|| "(engine signal)".into())),
            parameters: r.parameters.into_iter().take(256).map(bounded).collect(),
            outcome: format!("{:?}", r.outcome),
            duration_us: r.duration_us,
            rows: r.rows,
            columns: r.columns,
            bytes: r.bytes,
            error: r.error_kind,
            cache: r.cache_state.map(|v| format!("{v:?}")),
            explorer_reused: r.explorer_reused,
        }
    }
    pub fn matches(&self, f: &Filter) -> bool {
        if f.operation.as_ref().is_some_and(|x| x != &self.operation) {
            return false;
        }
        if f.failures_only && self.outcome == "Success" {
            return false;
        }
        if f.slow_only && self.duration_us < f.slow_threshold_us {
            return false;
        }
        let q = f.text.trim();
        q.is_empty()
            || [
                self.operation.as_str(),
                self.database.as_deref().unwrap_or(""),
                self.table.as_deref().unwrap_or(""),
                self.sql.as_str(),
                self.error.as_deref().unwrap_or(""),
            ]
            .iter()
            .any(|s| s.to_lowercase().contains(&q.to_lowercase()))
    }
}
fn bounded(mut s: String) -> String {
    if s.len() > TEXT_LIMIT {
        let mut n = TEXT_LIMIT;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
    s
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub event_count: u64,
    pub statements: u64,
    pub successes: u64,
    pub errors: u64,
    pub timeouts: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub max_us: Option<u64>,
    pub rows: u64,
    pub columns: u64,
    pub bytes: Option<u64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub explorer_reused: u64,
    pub explorer_new: u64,
    pub dropped: u64,
    pub retained_bytes: u64,
    pub operation_counts: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    pub state: CaptureState,
    pub events: Vec<Event>,
    pub selected: Option<u64>,
    pub filter: Filter,
    pub reveal_parameters: bool,
    pub metrics: Metrics,
    pub generation: u64,
    pub visible: bool,
    pub loading: bool,
    pub error: Option<String>,
}
impl Model {
    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn filtered(&self) -> Vec<&Event> {
        self.events
            .iter()
            .filter(|e| e.matches(&self.filter))
            .collect()
    }
    pub fn select(&mut self, id: Option<u64>) {
        self.selected = id.filter(|x| self.events.iter().any(|e| e.id == *x));
    }
    pub fn start(&mut self) {
        self.bump();
        self.state = CaptureState::Capturing;
        self.reveal_parameters = true;
        self.error = None;
    }
    pub fn pause(&mut self) {
        if self.state == CaptureState::Capturing {
            self.bump();
            self.state = CaptureState::Paused;
            self.loading = false;
        }
    }
    pub fn resume(&mut self) {
        if self.state == CaptureState::Paused {
            self.bump();
            self.state = CaptureState::Capturing;
        }
    }
    pub fn stop(&mut self) {
        self.bump();
        self.state = CaptureState::Off;
        self.events.clear();
        self.selected = None;
        self.metrics = Metrics::default();
        self.reveal_parameters = false;
        self.loading = false;
    }
    pub fn clear_local(&mut self) {
        self.bump();
        self.events.clear();
        self.selected = None;
        self.metrics = Metrics::default();
        self.reveal_parameters = false;
        self.loading = false;
    }
    pub fn set_visible(&mut self, v: bool) {
        self.visible = v;
        if !v {
            self.bump();
            self.loading = false;
        }
    }
    pub fn should_poll(&self) -> bool {
        self.visible && self.state == CaptureState::Capturing && !self.loading
    }
    pub fn begin_poll(&mut self) -> Option<u64> {
        if !self.should_poll() {
            return None;
        }
        self.loading = true;
        Some(self.generation)
    }
    pub fn apply(&mut self, g: u64, s: DiagnosticsSnapshotRecord) {
        if g != self.generation || !self.visible || self.state != CaptureState::Capturing {
            return;
        }
        // Engine's disabled snapshot is empty after pause. Never replace the
        // retained local trace with that empty snapshot.
        let mut incoming: Vec<Event> = s.events.into_iter().map(Event::from_record).collect();
        if self.state == CaptureState::Capturing {
            let mut merged = std::mem::take(&mut self.events);
            merged.append(&mut incoming);
            merged.sort_by_key(|event| event.id);
            merged.dedup_by_key(|event| event.id);
            self.events = merged.into_iter().rev().take(EVENT_LIMIT).collect();
            self.events.reverse();
        } else {
            self.events = incoming.into_iter().rev().take(EVENT_LIMIT).collect();
            self.events.reverse();
        }
        let x = s.stats;
        self.metrics.event_count = self.events.len() as u64;
        self.metrics.statements = x.statement_count;
        self.metrics.successes = x.success_count;
        self.metrics.errors = x.error_count;
        self.metrics.timeouts = x.timeout_count;
        self.metrics.p50_us = x.p50_duration_us;
        self.metrics.p95_us = x.p95_duration_us;
        self.metrics.max_us = x.maximum_duration_us;
        self.metrics.rows = x.rows_returned;
        self.metrics.columns = x.columns_returned;
        self.metrics.bytes = x.bytes_returned;
        self.metrics.cache_hits = x.cache_hits;
        self.metrics.cache_misses = x.cache_misses;
        self.metrics.cache_evictions = x.cache_evictions;
        self.metrics.explorer_reused = x.explorer_reused_count;
        self.metrics.explorer_new = x.explorer_new_count;
        self.metrics.dropped = x.dropped_events;
        self.metrics.retained_bytes = x.retained_bytes;
        self.metrics.operation_counts = x
            .operation_counts
            .into_iter()
            .take(100)
            .map(|count| (count.operation, count.count))
            .collect();
        if self
            .selected
            .is_some_and(|id| !self.events.iter().any(|e| e.id == id))
        {
            self.selected = None;
        }
        self.loading = false;
    }
    pub fn parameter_text(&self, e: &Event) -> String {
        if self.reveal_parameters && !e.parameters.is_empty() {
            e.parameters
                .iter()
                .enumerate()
                .map(|(i, p)| format!("{}: {}", i + 1, p))
                .collect::<Vec<_>>()
                .join("\n")
        } else if e.parameters.is_empty() {
            "(none)".into()
        } else {
            format!("{} bound parameter(s)", e.parameters.len())
        }
    }
    pub fn confirmed_sql(&self, id: u64, confirmed: bool) -> Option<String> {
        if !confirmed {
            return None;
        }
        self.events
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.sql.clone())
    }
    pub fn confirmed_parameters(&self, id: u64, confirmed: bool) -> Option<String> {
        if !confirmed || !self.reveal_parameters {
            return None;
        }
        self.events
            .iter()
            .find(|e| e.id == id)
            .map(|e| self.parameter_text(e))
    }
}

pub trait Api: Send + Sync + 'static {
    fn set_enabled(&self, on: bool);
    fn snapshot(&self, limit: u32) -> DiagnosticsSnapshotRecord;
    fn clear(&self);
}
pub struct FfiApi(pub Arc<ExplorerEngine>);
impl Api for FfiApi {
    fn set_enabled(&self, on: bool) {
        self.0.diagnostics_set_enabled(on)
    }
    fn snapshot(&self, limit: u32) -> DiagnosticsSnapshotRecord {
        self.0.diagnostics_snapshot(limit.min(EVENT_LIMIT as u32))
    }
    fn clear(&self) {
        self.0.diagnostics_clear()
    }
}

/// Worker payload is tagged so the UI host can reject stale completions.
pub fn request(
    api: Arc<dyn Api>,
    generation: u64,
) -> std::thread::JoinHandle<(u64, DiagnosticsSnapshotRecord)> {
    std::thread::spawn(move || (generation, api.snapshot(EVENT_LIMIT as u32)))
}
pub enum Action {
    StartAfterWarning,
    Stop,
    Pause,
    Resume,
    ClearAfterConfirmation,
    RevealAfterConfirmation,
    Hide,
    CopySqlAfterConfirmation,
    OpenLogs,
    ChooseLogApp,
    RevealLogFolder,
}

/// Map the Swift window's Cmd-Shift shortcuts without bypassing its dialogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutIntent {
    TogglePause,
    RequestClearConfirmation,
}
pub fn shortcut_intent(key: &str, command: bool, shift: bool) -> Option<ShortcutIntent> {
    if !command || !shift {
        return None;
    }
    match key.to_ascii_lowercase().as_str() {
        "p" => Some(ShortcutIntent::TogglePause),
        "k" => Some(ShortcutIntent::RequestClearConfirmation),
        _ => None,
    }
}
pub enum WorkerResult {
    Done(Action),
    PausedSnapshot(DiagnosticsSnapshotRecord),
}

/// Execute recorder calls off the app thread. Pause takes a final snapshot
/// before disabling because the engine intentionally clears its recorder on
/// disable; the host applies that snapshot, then keeps it locally while paused.
pub fn run_action(
    api: Arc<dyn Api>,
    generation: u64,
    action: Action,
) -> std::thread::JoinHandle<(u64, WorkerResult)> {
    std::thread::spawn(move || {
        (
            generation,
            match action {
                Action::StartAfterWarning | Action::Resume => {
                    api.set_enabled(true);
                    WorkerResult::Done(action)
                }
                Action::Stop => {
                    api.set_enabled(false);
                    WorkerResult::Done(action)
                }
                Action::Pause => {
                    let snapshot = api.snapshot(EVENT_LIMIT as u32);
                    api.set_enabled(false);
                    WorkerResult::PausedSnapshot(snapshot)
                }
                Action::ClearAfterConfirmation => {
                    api.clear();
                    WorkerResult::Done(action)
                }
                _ => WorkerResult::Done(action),
            },
        )
    })
}

/// Apply only local lifecycle changes on the UI thread after confirmation.
pub fn apply_local(m: &mut Model, a: Action) {
    match a {
        Action::StartAfterWarning => m.start(),
        Action::Stop => m.stop(),
        Action::Pause => m.pause(),
        Action::Resume => m.resume(),
        Action::ClearAfterConfirmation => m.clear_local(),
        Action::RevealAfterConfirmation => {
            if m.events.iter().any(|e| !e.parameters.is_empty()) {
                m.reveal_parameters = true
            }
        }
        Action::Hide => m.reveal_parameters = false,
        Action::CopySqlAfterConfirmation
        | Action::OpenLogs
        | Action::ChooseLogApp
        | Action::RevealLogFolder => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifecycle_bounds_filters_and_guards() {
        let mut m = Model::default();
        m.start();
        m.visible = true;
        m.selected = Some(9);
        m.events = (0..EVENT_LIMIT + 50)
            .map(|i| Event {
                id: i as u64,
                timestamp_ms: 0,
                operation: "query".into(),
                database: None,
                table: None,
                sql: "select 1".into(),
                parameters: vec![],
                outcome: "Success".into(),
                duration_us: 500_000,
                rows: None,
                columns: None,
                bytes: None,
                error: None,
                cache: None,
                explorer_reused: None,
            })
            .collect();
        m.events = m.events.into_iter().rev().take(EVENT_LIMIT).collect();
        assert_eq!(m.events.len(), EVENT_LIMIT);
        m.filter.text = "SELECT".into();
        assert_eq!(m.filtered().len(), EVENT_LIMIT);
        m.select(Some(51));
        assert_eq!(m.selected, Some(51));
        m.select(Some(u64::MAX));
        assert_eq!(m.selected, None);
        let old = m.begin_poll().unwrap();
        m.set_visible(false);
        m.apply(old, empty_snapshot());
        assert_eq!(m.events.len(), EVENT_LIMIT);
        m.set_visible(true);
        let g = m.generation;
        m.pause();
        assert!(!m.should_poll());
        m.apply(g, empty_snapshot());
        assert_eq!(m.events.len(), EVENT_LIMIT);
        m.resume();
        let g = m.generation;
        m.clear_local();
        m.apply(g, empty_snapshot());
        assert!(m.events.is_empty());
        m.stop();
        assert!(!m.reveal_parameters);
        assert!(!m.should_poll());
    }
    #[test]
    fn sql_and_parameters_need_confirmation() {
        let mut m = Model::default();
        m.start();
        let e = Event {
            id: 1,
            timestamp_ms: 0,
            operation: "query".into(),
            database: None,
            table: None,
            sql: "select ?".into(),
            parameters: vec!["secret".into()],
            outcome: "Success".into(),
            duration_us: 0,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        };
        m.events.push(e);
        assert!(m.confirmed_sql(1, false).is_none());
        assert!(m.confirmed_parameters(1, false).is_none());
        assert_eq!(m.confirmed_sql(1, true).as_deref(), Some("select ?"));
        assert_eq!(
            m.confirmed_parameters(1, true).as_deref(),
            Some("1: secret")
        );
        m.stop();
        assert!(m.events.is_empty());
    }

    #[derive(Default)]
    struct FakeApi(std::sync::Mutex<Vec<&'static str>>);
    impl Api for FakeApi {
        fn set_enabled(&self, on: bool) {
            self.0.lock().unwrap().push(if on { "on" } else { "off" });
        }
        fn snapshot(&self, _limit: u32) -> DiagnosticsSnapshotRecord {
            self.0.lock().unwrap().push("snapshot");
            empty_snapshot()
        }
        fn clear(&self) {
            self.0.lock().unwrap().push("clear");
        }
    }
    #[test]
    fn ffi_calls_are_worker_actions_and_pause_snapshots_before_disable() {
        let api = Arc::new(FakeApi::default());
        let (generation, result) = run_action(api.clone(), 17, Action::Pause).join().unwrap();
        assert_eq!(generation, 17);
        assert!(matches!(result, WorkerResult::PausedSnapshot(_)));
        assert_eq!(*api.0.lock().unwrap(), vec!["snapshot", "off"]);
        let _ = run_action(api.clone(), 18, Action::ClearAfterConfirmation)
            .join()
            .unwrap();
        assert_eq!(*api.0.lock().unwrap(), vec!["snapshot", "off", "clear"]);
    }
    #[derive(Default)]
    struct FinalSnapshotApi(std::sync::Mutex<Vec<&'static str>>);
    impl Api for FinalSnapshotApi {
        fn set_enabled(&self, on: bool) {
            self.0.lock().unwrap().push(if on { "on" } else { "off" });
        }
        fn snapshot(&self, _limit: u32) -> DiagnosticsSnapshotRecord {
            self.0.lock().unwrap().push("snapshot");
            let mut snapshot = empty_snapshot();
            snapshot.stats.enabled = true;
            snapshot.stats.event_count = 1;
            snapshot.stats.statement_count = 1;
            snapshot.stats.success_count = 1;
            snapshot.events.push(DiagnosticsEventRecord {
                sequence: 44,
                timestamp_ms: 100,
                operation: "Query rows".into(),
                database: Some("tenant_alpha".into()),
                table: Some("invoices".into()),
                sql: Some("SELECT id FROM invoices WHERE id = ?".into()),
                parameter_count: 1,
                parameters: vec!["customer-9182".into()],
                outcome: my_dbms_ffi::DiagnosticsEventOutcome::Success,
                duration_us: 683_000,
                rows: Some(1),
                columns: Some(1),
                bytes: Some(8),
                error_kind: None,
                cache_state: None,
                explorer_reused: Some(true),
            });
            snapshot
        }
        fn clear(&self) {
            self.0.lock().unwrap().push("clear");
        }
    }
    #[test]
    fn pause_keeps_the_workers_final_snapshot_after_the_recorder_is_disabled() {
        let api = Arc::new(FinalSnapshotApi::default());
        let mut model = Model::default();
        model.start();
        model.visible = true;
        let requested_generation = model.generation;

        let (generation, result) = run_action(api.clone(), requested_generation, Action::Pause)
            .join()
            .unwrap();
        let WorkerResult::PausedSnapshot(final_snapshot) = result else {
            panic!("pause must return its final recorder snapshot");
        };
        assert_eq!(generation, requested_generation);
        assert_eq!(*api.0.lock().unwrap(), vec!["snapshot", "off"]);

        model.apply(generation, final_snapshot);
        assert_eq!(model.events.len(), 1);
        assert_eq!(model.events[0].id, 44);
        model.select(Some(44));
        apply_local(&mut model, Action::Pause);
        assert_eq!(model.state, CaptureState::Paused);
        assert_eq!(model.events.len(), 1);
        assert_eq!(model.selected, Some(44));

        // A subsequent empty, disabled-recorder result cannot erase the final
        // local snapshot or overwrite the paused selection.
        model.apply(generation, empty_snapshot());
        assert_eq!(model.events.len(), 1);
        assert_eq!(model.selected, Some(44));
    }
    #[test]
    fn swift_keyboard_shortcuts_keep_pause_and_clear_confirmations_explicit() {
        assert_eq!(
            shortcut_intent("p", true, true),
            Some(ShortcutIntent::TogglePause)
        );
        assert_eq!(
            shortcut_intent("k", true, true),
            Some(ShortcutIntent::RequestClearConfirmation)
        );
        assert_eq!(shortcut_intent("k", true, false), None);
        assert_eq!(shortcut_intent("x", true, true), None);
    }
    fn empty_snapshot() -> DiagnosticsSnapshotRecord {
        use my_dbms_ffi::DiagnosticsStatsRecord as S;
        DiagnosticsSnapshotRecord {
            events: vec![],
            stats: S {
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
                operation_counts: vec![],
            },
        }
    }
}
