//! Bounded, session-only diagnostics controller for the Rune host.
//!
//! The Rust recorder clears itself when disabled. Keep the last bounded local
//! snapshot across pause; turning capture off and Clear are privacy boundaries.
use my_dbms_ffi::{DiagnosticsEventRecord, DiagnosticsSnapshotRecord, ExplorerEngine};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    pub operation: Option<String>,
    pub failures_only: bool,
    pub slow_only: bool,
    pub slow_threshold_us: u64,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            text: String::new(),
            operation: None,
            failures_only: false,
            slow_only: false,
            slow_threshold_us: 500_000,
        }
    }
}

/// Derived display text and lowercase search keys for one event, computed once
/// at import time so timeline rendering and filtering never allocate per frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Cached {
    sql_one_line: String,
    duration: String,
    context: String,
    search: [String; 5],
}

impl Cached {
    fn from_event(e: &Event) -> Self {
        Self {
            sql_one_line: e.sql.replace('\n', " "),
            duration: duration_text(e.duration_us),
            context: context_text(e),
            search: [
                e.operation.to_lowercase(),
                e.database.as_deref().unwrap_or("").to_lowercase(),
                e.table.as_deref().unwrap_or("").to_lowercase(),
                e.sql.to_lowercase(),
                e.error.as_deref().unwrap_or("").to_lowercase(),
            ],
        }
    }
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
    /// Prepared matching: `q` is the trimmed query and `q_lower` its single
    /// lowercase form. `cache` supplies precomputed lowercase search keys when
    /// the event came through the importer; otherwise keys are derived here.
    fn matches_prepared(&self, f: &Filter, q: &str, q_lower: &str, cache: Option<&Cached>) -> bool {
        if f.operation.as_ref().is_some_and(|x| x != &self.operation) {
            return false;
        }
        if f.failures_only && self.outcome == "Success" {
            return false;
        }
        if f.slow_only && self.duration_us < f.slow_threshold_us {
            return false;
        }
        if q.is_empty() {
            return true;
        }
        let fields: [Cow<'_, str>; 5] = match cache {
            Some(c) => [
                Cow::Borrowed(c.search[0].as_str()),
                Cow::Borrowed(c.search[1].as_str()),
                Cow::Borrowed(c.search[2].as_str()),
                Cow::Borrowed(c.search[3].as_str()),
                Cow::Borrowed(c.search[4].as_str()),
            ],
            None => [
                Cow::Owned(self.operation.to_lowercase()),
                Cow::Owned(self.database.as_deref().unwrap_or("").to_lowercase()),
                Cow::Owned(self.table.as_deref().unwrap_or("").to_lowercase()),
                Cow::Owned(self.sql.to_lowercase()),
                Cow::Owned(self.error.as_deref().unwrap_or("").to_lowercase()),
            ],
        };
        fields.iter().any(|s| s.contains(q_lower))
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

pub(crate) fn duration_text(us: u64) -> String {
    if us < 1000 {
        format!("{us} μs")
    } else if us < 1_000_000 {
        format!("{:.1} ms", us as f64 / 1000.0)
    } else {
        format!("{:.2} s", us as f64 / 1_000_000.0)
    }
}

pub(crate) fn context_text(e: &Event) -> String {
    match (&e.database, &e.table) {
        (Some(d), Some(t)) => format!("{d} · {t}"),
        (Some(d), None) => d.clone(),
        _ => "Database context unavailable".into(),
    }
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
    cache: HashMap<u64, Cached>,
}
impl Model {
    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn filtered(&self) -> Vec<&Event> {
        let q = self.filter.text.trim();
        let q_lower = q.to_lowercase();
        self.events
            .iter()
            .filter(|e| e.matches_prepared(&self.filter, q, &q_lower, self.cache.get(&e.id)))
            .collect()
    }

    pub(crate) fn cached_sql_one_line<'a>(&'a self, e: &'a Event) -> Cow<'a, str> {
        match self.cache.get(&e.id) {
            Some(c) => Cow::Borrowed(c.sql_one_line.as_str()),
            None => Cow::Owned(e.sql.replace('\n', " ")),
        }
    }

    pub(crate) fn cached_duration<'a>(&'a self, e: &'a Event) -> Cow<'a, str> {
        match self.cache.get(&e.id) {
            Some(c) => Cow::Borrowed(c.duration.as_str()),
            None => Cow::Owned(duration_text(e.duration_us)),
        }
    }

    pub(crate) fn cached_context<'a>(&'a self, e: &'a Event) -> Cow<'a, str> {
        match self.cache.get(&e.id) {
            Some(c) => Cow::Borrowed(c.context.as_str()),
            None => Cow::Owned(context_text(e)),
        }
    }

    fn prune_cache(&mut self) {
        let retained: HashSet<u64> = self.events.iter().map(|e| e.id).collect();
        self.cache.retain(|id, _| retained.contains(id));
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
        self.cache.clear();
        self.selected = None;
        self.metrics = Metrics::default();
        self.reveal_parameters = false;
        self.loading = false;
    }
    pub fn clear_local(&mut self) {
        self.bump();
        self.events.clear();
        self.cache.clear();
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
        for e in &incoming {
            self.cache.insert(e.id, Cached::from_event(e));
        }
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
        self.prune_cache();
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

pub enum Action {
    StartAfterWarning,
    Stop,
    Pause,
    Resume,
    ClearAfterConfirmation,
    RevealAfterConfirmation,
    Hide,
}

pub enum WorkerResult {
    Done,
    PausedSnapshot(DiagnosticsSnapshotRecord),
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_filter_defaults_to_500ms_threshold() {
        assert_eq!(Filter::default().slow_threshold_us, 500_000);

        fn event(id: u64, duration_us: u64) -> Event {
            Event {
                id,
                timestamp_ms: 0,
                operation: "query".into(),
                database: None,
                table: None,
                sql: "select 1".into(),
                parameters: vec![],
                outcome: "Success".into(),
                duration_us,
                rows: None,
                columns: None,
                bytes: None,
                error: None,
                cache: None,
                explorer_reused: None,
            }
        }

        let mut m = Model::default();
        m.events = vec![
            event(1, 200_000),
            event(2, 499_999),
            event(3, 500_000),
            event(4, 600_000),
            event(5, 750_000),
        ];
        m.filter.slow_only = true;

        let ids: Vec<u64> = m.filtered().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![3, 4, 5]);
    }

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
    fn filtered_matches_legacy_behavior_for_mixed_events() {
        use my_dbms_ffi::DiagnosticsEventOutcome as Outcome;

        // Verbatim copy of the pre-optimization filter logic: it lowercases the
        // query and every candidate field on each pass. Serves as the oracle.
        fn legacy_matches(e: &Event, f: &Filter) -> bool {
            if f.operation.as_ref().is_some_and(|x| x != &e.operation) {
                return false;
            }
            if f.failures_only && e.outcome == "Success" {
                return false;
            }
            if f.slow_only && e.duration_us < f.slow_threshold_us {
                return false;
            }
            let q = f.text.trim();
            q.is_empty()
                || [
                    e.operation.as_str(),
                    e.database.as_deref().unwrap_or(""),
                    e.table.as_deref().unwrap_or(""),
                    e.sql.as_str(),
                    e.error.as_deref().unwrap_or(""),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(&q.to_lowercase()))
        }

        fn record(
            id: u64,
            operation: &str,
            database: Option<&str>,
            table: Option<&str>,
            sql: &str,
            outcome: Outcome,
            duration_us: u64,
            error_kind: Option<&str>,
        ) -> DiagnosticsEventRecord {
            DiagnosticsEventRecord {
                sequence: id,
                timestamp_ms: 0,
                operation: operation.into(),
                database: database.map(str::to_string),
                table: table.map(str::to_string),
                sql: Some(sql.into()),
                parameter_count: 0,
                parameters: vec![],
                outcome,
                duration_us,
                rows: None,
                columns: None,
                bytes: None,
                error_kind: error_kind.map(str::to_string),
                cache_state: None,
                explorer_reused: None,
            }
        }

        let records = vec![
            record(
                1,
                "execute_query",
                Some("tenant_alpha"),
                Some("orders"),
                "SELECT id FROM ORDERS WHERE customer = ?",
                Outcome::Success,
                18_400,
                None,
            ),
            record(
                2,
                "execute_query",
                Some("tenant_beta"),
                Some("invoices"),
                "SELECT line\nFROM invoices WHERE total > ?",
                Outcome::Error,
                683_000,
                Some("QueryFailed"),
            ),
            record(
                3,
                "fetch_rows",
                Some("tenant_beta"),
                None,
                "FETCH 100 rows FROM invoices",
                Outcome::Success,
                5_000,
                None,
            ),
            record(
                4,
                "execute_query",
                None,
                None,
                "(engine signal) connection TIMED OUT",
                Outcome::Timeout,
                900_000,
                Some("Timeout"),
            ),
            record(
                5,
                "update_rows",
                Some("tenant_alpha"),
                Some("orders"),
                "UPDATE ORDERS SET status = ? WHERE id = ?",
                Outcome::Success,
                25_000,
                None,
            ),
            record(
                6,
                "execute_query",
                Some("tenant_beta"),
                Some("invoices"),
                "select id from invoices where flag = true",
                Outcome::Error,
                12_000,
                Some("Deadlock"),
            ),
        ];
        let events: Vec<Event> = records
            .iter()
            .map(|r| Event::from_record(r.clone()))
            .collect();
        let filters = [
            Filter {
                text: "orders".into(),
                ..Default::default()
            },
            Filter {
                text: "line\nFROM".into(),
                ..Default::default()
            },
            Filter {
                operation: Some("execute_query".into()),
                ..Default::default()
            },
            Filter {
                failures_only: true,
                ..Default::default()
            },
            Filter {
                text: "invoice".into(),
                operation: Some("execute_query".into()),
                failures_only: true,
                ..Default::default()
            },
            Filter {
                text: "  TIMEOUT  ".into(),
                failures_only: true,
                ..Default::default()
            },
            Filter {
                text: String::new(),
                ..Default::default()
            },
            Filter {
                text: "tenant_beta\n".into(),
                ..Default::default()
            },
            Filter {
                text: "missing".into(),
                ..Default::default()
            },
        ];

        // Events injected directly (no import-time cache) must match the old
        // behavior through the on-the-fly fallback.
        let mut injected = Model::default();
        injected.events = events.clone();
        for (i, f) in filters.iter().enumerate() {
            injected.filter = f.clone();
            let actual: Vec<u64> = injected.filtered().into_iter().map(|e| e.id).collect();
            let expected: Vec<u64> = events
                .iter()
                .filter(|e| legacy_matches(e, f))
                .map(|e| e.id)
                .collect();
            assert_eq!(actual, expected, "injected filter #{i}: {f:?}");
        }

        // Events that came through the importer use precomputed lowercase keys
        // and must produce the same result as before.
        let mut imported = Model::default();
        imported.start();
        imported.visible = true;
        let generation = imported.generation;
        let mut snapshot = empty_snapshot();
        snapshot.events = records;
        imported.apply(generation, snapshot);
        assert_eq!(
            imported.cache.len(),
            events.len(),
            "importer precomputes a cache entry per event"
        );
        for e in &imported.events {
            let c = &imported.cache[&e.id];
            assert_eq!(c.sql_one_line, e.sql.replace('\n', " "));
            assert_eq!(c.duration, duration_text(e.duration_us));
            assert_eq!(c.context, context_text(e));
        }
        for (i, f) in filters.iter().enumerate() {
            imported.filter = f.clone();
            let actual: Vec<u64> = imported.filtered().into_iter().map(|e| e.id).collect();
            let expected: Vec<u64> = imported
                .events
                .iter()
                .filter(|e| legacy_matches(e, f))
                .map(|e| e.id)
                .collect();
            assert_eq!(actual, expected, "imported filter #{i}: {f:?}");
        }
    }

    #[test]
    fn cache_prunes_evicted_event_ids_and_clears_on_stop() {
        use my_dbms_ffi::DiagnosticsEventOutcome as Outcome;

        fn record(id: u64) -> DiagnosticsEventRecord {
            DiagnosticsEventRecord {
                sequence: id,
                timestamp_ms: id,
                operation: "execute_query".into(),
                database: Some(format!("tenant_{}", id % 7)),
                table: Some("orders".into()),
                sql: Some(format!("select {id} from orders")),
                parameter_count: 0,
                parameters: vec![],
                outcome: Outcome::Success,
                duration_us: id * 1_000,
                rows: None,
                columns: None,
                bytes: None,
                error_kind: None,
                cache_state: None,
                explorer_reused: None,
            }
        }

        // Import past the ring capacity: apply() evicts the oldest ids from
        // events and prune_cache() must drop their cached display text too.
        let mut m = Model::default();
        m.start();
        m.visible = true;
        let total = EVENT_LIMIT as u64 + 25;
        let generation = m.generation;
        let mut snapshot = empty_snapshot();
        snapshot.events = (1..=total).map(record).collect();
        m.apply(generation, snapshot);

        let expected_oldest_retained = total - EVENT_LIMIT as u64 + 1;
        assert_eq!(m.events.len(), EVENT_LIMIT);
        assert_eq!(m.cache.len(), EVENT_LIMIT);
        assert_eq!(m.events.first().unwrap().id, expected_oldest_retained);
        for e in &m.events {
            assert!(
                m.cache.contains_key(&e.id),
                "retained id {} lost its cache",
                e.id
            );
        }
        for id in 1..expected_oldest_retained {
            assert!(!m.cache.contains_key(&id), "evicted id {id} still cached");
        }
        // Retained events serve freshly derived text, not a stale entry.
        let e = &m.events[0];
        assert_eq!(
            m.cached_duration(e).as_ref(),
            duration_text(e.duration_us).as_str()
        );
        assert_eq!(m.cached_context(e).as_ref(), context_text(e).as_str());

        // stop() is a privacy boundary: no cache entry survives.
        let mut stop_model = Model::default();
        stop_model.start();
        stop_model.visible = true;
        let generation = stop_model.generation;
        let mut snapshot = empty_snapshot();
        snapshot.events = (1..=3).map(record).collect();
        stop_model.apply(generation, snapshot);
        assert_eq!(stop_model.cache.len(), 3);
        stop_model.stop();
        assert!(stop_model.cache.is_empty(), "stop() must clear the cache");

        // clear_local() clears the cache as well.
        let mut clear_model = Model::default();
        clear_model.start();
        clear_model.visible = true;
        let generation = clear_model.generation;
        let mut snapshot = empty_snapshot();
        snapshot.events = (1..=4).map(record).collect();
        clear_model.apply(generation, snapshot);
        assert_eq!(clear_model.cache.len(), 4);
        clear_model.clear_local();
        assert!(
            clear_model.cache.is_empty(),
            "clear_local() must clear the cache"
        );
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
