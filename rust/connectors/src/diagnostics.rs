//! Runtime-gated, memory-only diagnostics for database investigations.
//!
//! The producer-side contract is intentionally small: callers first check an
//! atomic flag, and only the enabled path allocates, reads the clock, or takes
//! the recorder lock. Events are retained in a bounded ring so a long-running
//! investigation cannot grow memory without limit.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Maximum number of retained diagnostic events.
pub const MAX_DIAGNOSTIC_EVENTS: usize = 2_000;
/// Maximum approximate retained diagnostic payload, including event text.
pub const MAX_DIAGNOSTIC_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAGNOSTIC_TEXT_BYTES: usize = 64 * 1024;
const MAX_DIAGNOSTIC_IDENTIFIER_BYTES: usize = 512;
const MAX_DIAGNOSTIC_OPERATION_BYTES: usize = 96;
const MAX_DIAGNOSTIC_ERROR_BYTES: usize = 128;
const MAX_DIAGNOSTIC_BUCKETS: [u64; 12] = [
    100,
    500,
    1_000,
    2_500,
    5_000,
    10_000,
    25_000,
    50_000,
    100_000,
    250_000,
    1_000_000,
    u64::MAX,
];

/// Result category for one observed operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticOutcome {
    Success,
    Error,
    Timeout,
}

/// Cache relationship attached to a diagnostic signal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticCacheState {
    Hit,
    Miss,
    Eviction,
}

/// Optional bounded result details supplied by the operation owner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticDetails {
    pub rows: Option<u64>,
    pub columns: Option<u64>,
    pub bytes: Option<u64>,
    pub cache_state: Option<DiagnosticCacheState>,
    /// Whether the FFI explorer memo was reused. This is deliberately not a
    /// physical `MySQL` connection-reuse claim; the connector does not expose
    /// that lower-level pool fact here.
    pub explorer_reused: Option<bool>,
}

/// One retained operation event. SQL is the statement template sent by the
/// client; bound values are retained only while capture is explicitly enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticEvent {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub operation: String,
    pub database: Option<String>,
    pub table: Option<String>,
    pub sql: Option<String>,
    pub parameter_count: u32,
    pub parameters: Vec<String>,
    pub outcome: DiagnosticOutcome,
    pub duration_us: u64,
    pub rows: Option<u64>,
    pub columns: Option<u64>,
    pub bytes: Option<u64>,
    pub error_kind: Option<String>,
    pub cache_state: Option<DiagnosticCacheState>,
    /// Whether the FFI explorer memo was reused. A physical connection reuse
    /// signal is not populated by this recorder.
    pub explorer_reused: Option<bool>,
}

/// Count for one operation name in the aggregate snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticOperationCount {
    pub operation: String,
    pub count: u64,
}

/// Aggregate statistics captured without rescanning retained events.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticStats {
    pub enabled: bool,
    /// Number of events currently retained in the bounded timeline.
    pub event_count: u32,
    pub retained_bytes: u64,
    /// Lifetime counters since the last clear. `recorded_events` includes
    /// events that were observed but later rejected by the byte bound.
    pub recorded_events: u64,
    pub evicted_events: u64,
    pub oversize_dropped_events: u64,
    pub contention_dropped_events: u64,
    /// Sum of all event drops. Kept as a convenience/compatibility field; the
    /// cause-specific counters above are the source of truth.
    pub dropped_events: u64,
    pub statement_count: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub timeout_count: u64,
    pub total_duration_us: u64,
    pub minimum_duration_us: Option<u64>,
    pub maximum_duration_us: Option<u64>,
    pub average_duration_us: Option<u64>,
    pub p50_duration_us: Option<u64>,
    pub p95_duration_us: Option<u64>,
    pub rows_returned: u64,
    pub columns_returned: u64,
    /// Bytes are optional because many `MySQL` result paths do not expose a
    /// measured payload size without adding work to the live path.
    pub bytes_returned: Option<u64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub explorer_reused_count: u64,
    pub explorer_new_count: u64,
    pub operation_counts: Vec<DiagnosticOperationCount>,
}

/// One bounded transfer containing events and aggregates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot {
    pub events: Vec<DiagnosticEvent>,
    pub stats: DiagnosticStats,
}

/// An enabled operation that has not yet been committed to the ring.
pub struct DiagnosticSpan {
    /// Capture generation/state observed at begin. A span from an older
    /// generation is discarded if capture is paused or disabled before it
    /// completes.
    capture_token: u64,
    started: Instant,
    operation: String,
    database: Option<String>,
    table: Option<String>,
    sql: Option<String>,
    parameter_count: u32,
    parameters: Vec<String>,
}

#[derive(Default)]
struct AggregateState {
    statement_count: u64,
    success_count: u64,
    error_count: u64,
    timeout_count: u64,
    total_duration_us: u64,
    minimum_duration_us: Option<u64>,
    maximum_duration_us: Option<u64>,
    latency_buckets: [u64; MAX_DIAGNOSTIC_BUCKETS.len()],
    rows_returned: u64,
    columns_returned: u64,
    bytes_returned: Option<u64>,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    explorer_reused_count: u64,
    explorer_new_count: u64,
    operation_counts: BTreeMap<String, u64>,
}

struct RecorderState {
    events: VecDeque<(DiagnosticEvent, usize)>,
    retained_bytes: usize,
    aggregate: AggregateState,
    recorded_events: u64,
    evicted_events: u64,
    oversize_dropped_events: u64,
}

impl Default for RecorderState {
    fn default() -> Self {
        Self {
            events: VecDeque::with_capacity(MAX_DIAGNOSTIC_EVENTS),
            retained_bytes: 0,
            aggregate: AggregateState::default(),
            recorded_events: 0,
            evicted_events: 0,
            oversize_dropped_events: 0,
        }
    }
}

/// Shared per-engine recorder. It is off by default and does not write to
/// disk, Unified Logging, tracing, or crash reports.
pub struct DiagnosticsRecorder {
    /// Bit 0 is enabled; all higher bits form the capture generation. A
    /// single atomic load is the complete disabled fast path and the token
    /// invalidates spans crossing a pause/disable transition.
    capture_state: AtomicU64,
    next_sequence: AtomicU64,
    contention_dropped_events: AtomicU64,
    state: Mutex<RecorderState>,
}

impl Default for DiagnosticsRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticsRecorder {
    #[must_use]
    pub fn new() -> Self {
        Self {
            capture_state: AtomicU64::new(0),
            next_sequence: AtomicU64::new(1),
            contention_dropped_events: AtomicU64::new(0),
            state: Mutex::new(RecorderState::default()),
        }
    }

    /// Returns the disabled fast-path state using one relaxed atomic load.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.capture_state.load(Ordering::Relaxed) & 1 == 1
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.advance_capture_state(enabled);
        if !enabled {
            // Capture-off is the privacy boundary. Retained events and
            // aggregate counters must not survive a stop, even when the
            // caller only uses the generated enable/disable seam.
            self.reset_state();
        }
    }

    /// Clears retained events and aggregates while preserving the enabled
    /// state. Clearing never touches external or persistent application state.
    pub fn clear(&self) {
        // Clearing also invalidates spans that were started against the
        // previous snapshot. Preserve whether capture is currently enabled.
        self.advance_capture_state(self.is_enabled());
        self.reset_state();
    }

    fn reset_state(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = RecorderState::default();
            self.contention_dropped_events.store(0, Ordering::Relaxed);
        }
    }

    /// Begins a SQL operation. All string copies and the clock read are behind
    /// the atomic gate; callers may pass the existing SQL template by borrow.
    #[must_use]
    pub fn begin_statement(
        &self,
        operation: &'static str,
        database: Option<&str>,
        table: Option<&str>,
        sql: &str,
        parameter_count: usize,
    ) -> Option<DiagnosticSpan> {
        let capture_token = self.capture_state.load(Ordering::Relaxed);
        if capture_token & 1 == 0 {
            return None;
        }
        Some(DiagnosticSpan {
            capture_token,
            started: Instant::now(),
            operation: bounded_text(operation, MAX_DIAGNOSTIC_OPERATION_BYTES),
            database: database.map(|value| bounded_text(value, MAX_DIAGNOSTIC_IDENTIFIER_BYTES)),
            table: table.map(|value| bounded_text(value, MAX_DIAGNOSTIC_IDENTIFIER_BYTES)),
            sql: Some(bounded_text(sql, MAX_DIAGNOSTIC_TEXT_BYTES)),
            parameter_count: u32::try_from(parameter_count).unwrap_or(u32::MAX),
            parameters: Vec::new(),
        })
    }

    /// Adds ordered display values to an already-enabled span. Callers must
    /// invoke this only inside `if let Some(span)` so formatting and copying
    /// remain completely behind the disabled fast-path gate.
    pub fn set_parameters<I, S>(&self, span: &mut DiagnosticSpan, values: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        span.parameters = values
            .into_iter()
            .take(64)
            .map(|value| bounded_text(value.as_ref(), 512))
            .collect();
    }

    /// Commits an enabled operation. The producer performs one short mutex
    /// update and never waits on the UI or a background consumer.
    pub fn finish(
        &self,
        span: DiagnosticSpan,
        outcome: DiagnosticOutcome,
        error_kind: Option<&str>,
        details: DiagnosticDetails,
    ) {
        // Keep this before the clock, event allocation, and lock. A span from
        // an older generation is discarded when capture is paused or disabled.
        let capture_state = self.capture_state.load(Ordering::Acquire);
        if capture_state != span.capture_token || capture_state & 1 == 0 {
            return;
        }
        let event = DiagnosticEvent {
            sequence: self.next_sequence.fetch_add(1, Ordering::Relaxed),
            timestamp_ms: now_ms(),
            operation: span.operation,
            database: span.database,
            table: span.table,
            sql: span.sql,
            parameter_count: span.parameter_count,
            parameters: span.parameters,
            outcome,
            duration_us: elapsed_us(span.started),
            rows: details.rows,
            columns: details.columns,
            bytes: details.bytes,
            error_kind: error_kind.map(|value| bounded_text(value, MAX_DIAGNOSTIC_ERROR_BYTES)),
            cache_state: details.cache_state,
            explorer_reused: details.explorer_reused,
        };
        self.commit(event, span.capture_token);
    }

    /// Records a non-SQL signal such as a cache hit, miss, eviction, or
    /// explorer-pool acquisition. It uses the same bounded event and
    /// aggregate path.
    pub fn record_signal(
        &self,
        operation: &'static str,
        database: Option<&str>,
        table: Option<&str>,
        outcome: DiagnosticOutcome,
        details: DiagnosticDetails,
    ) {
        if !self.is_enabled() {
            return;
        }
        let span = DiagnosticSpan {
            capture_token: self.capture_state.load(Ordering::Relaxed),
            started: Instant::now(),
            operation: bounded_text(operation, MAX_DIAGNOSTIC_OPERATION_BYTES),
            database: database.map(|value| bounded_text(value, MAX_DIAGNOSTIC_IDENTIFIER_BYTES)),
            table: table.map(|value| bounded_text(value, MAX_DIAGNOSTIC_IDENTIFIER_BYTES)),
            sql: None,
            parameter_count: 0,
            parameters: Vec::new(),
        };
        self.finish(span, outcome, None, details);
    }

    /// Returns at most `limit` newest events plus aggregates in one snapshot.
    #[must_use]
    pub fn snapshot(&self, limit: usize) -> DiagnosticSnapshot {
        let limit = limit.min(MAX_DIAGNOSTIC_EVENTS);
        let Ok(state) = self.state.lock() else {
            return DiagnosticSnapshot {
                events: Vec::new(),
                stats: empty_stats(
                    self.is_enabled(),
                    self.contention_dropped_events.load(Ordering::Relaxed),
                ),
            };
        };
        let skip = state.events.len().saturating_sub(limit);
        let events = state
            .events
            .iter()
            .skip(skip)
            .map(|(event, _)| event.clone())
            .collect();
        DiagnosticSnapshot {
            events,
            stats: state.stats(
                self.is_enabled(),
                self.contention_dropped_events.load(Ordering::Relaxed),
            ),
        }
    }

    fn commit(&self, event: DiagnosticEvent, capture_token: u64) {
        // Recheck after event construction so a concurrent pause/disable
        // cannot retain an event from an older generation.
        if self.capture_state.load(Ordering::Acquire) != capture_token {
            return;
        }
        let event_size = estimate_event_bytes(&event);
        let Ok(mut state) = self.state.try_lock() else {
            self.contention_dropped_events
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        if self.capture_state.load(Ordering::Acquire) != capture_token {
            return;
        }
        state.recorded_events = state.recorded_events.saturating_add(1);
        state.aggregate.observe(&event);
        if event_size > MAX_DIAGNOSTIC_BYTES {
            state.oversize_dropped_events = state.oversize_dropped_events.saturating_add(1);
            return;
        }
        while state.events.len() >= MAX_DIAGNOSTIC_EVENTS
            || state.retained_bytes.saturating_add(event_size) > MAX_DIAGNOSTIC_BYTES
        {
            let Some((_, removed_size)) = state.events.pop_front() else {
                break;
            };
            state.retained_bytes = state.retained_bytes.saturating_sub(removed_size);
            state.evicted_events = state.evicted_events.saturating_add(1);
        }
        state.retained_bytes = state.retained_bytes.saturating_add(event_size);
        state.events.push_back((event, event_size));
    }

    fn advance_capture_state(&self, enabled: bool) {
        let mut current = self.capture_state.load(Ordering::Acquire);
        loop {
            // Bit 0 is the enabled flag; advancing the higher bits creates a
            // fresh generation for every state transition.
            let generation = current & !1;
            let next = generation.wrapping_add(2) | u64::from(enabled);
            match self.capture_state.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }
}

impl RecorderState {
    fn stats(&self, enabled: bool, contended_drops: u64) -> DiagnosticStats {
        let aggregate = &self.aggregate;
        DiagnosticStats {
            enabled,
            event_count: u32::try_from(self.events.len()).unwrap_or(u32::MAX),
            retained_bytes: u64::try_from(self.retained_bytes).unwrap_or(u64::MAX),
            recorded_events: self.recorded_events,
            evicted_events: self.evicted_events,
            oversize_dropped_events: self.oversize_dropped_events,
            contention_dropped_events: contended_drops,
            dropped_events: self
                .evicted_events
                .saturating_add(self.oversize_dropped_events)
                .saturating_add(contended_drops),
            statement_count: aggregate.statement_count,
            success_count: aggregate.success_count,
            error_count: aggregate.error_count,
            timeout_count: aggregate.timeout_count,
            total_duration_us: aggregate.total_duration_us,
            minimum_duration_us: aggregate.minimum_duration_us,
            maximum_duration_us: aggregate.maximum_duration_us,
            average_duration_us: (aggregate.statement_count > 0)
                .then(|| aggregate.total_duration_us / aggregate.statement_count),
            p50_duration_us: percentile_duration(&aggregate.latency_buckets, 50),
            p95_duration_us: percentile_duration(&aggregate.latency_buckets, 95),
            rows_returned: aggregate.rows_returned,
            columns_returned: aggregate.columns_returned,
            bytes_returned: aggregate.bytes_returned,
            cache_hits: aggregate.cache_hits,
            cache_misses: aggregate.cache_misses,
            cache_evictions: aggregate.cache_evictions,
            explorer_reused_count: aggregate.explorer_reused_count,
            explorer_new_count: aggregate.explorer_new_count,
            operation_counts: aggregate
                .operation_counts
                .iter()
                .map(|(operation, count)| DiagnosticOperationCount {
                    operation: operation.clone(),
                    count: *count,
                })
                .collect(),
        }
    }
}

impl AggregateState {
    fn observe(&mut self, event: &DiagnosticEvent) {
        if event.sql.is_some() {
            self.statement_count = self.statement_count.saturating_add(1);
            match event.outcome {
                DiagnosticOutcome::Success => {
                    self.success_count = self.success_count.saturating_add(1);
                }
                DiagnosticOutcome::Error => self.error_count = self.error_count.saturating_add(1),
                DiagnosticOutcome::Timeout => {
                    self.timeout_count = self.timeout_count.saturating_add(1);
                }
            }
            self.total_duration_us = self.total_duration_us.saturating_add(event.duration_us);
            self.minimum_duration_us = Some(
                self.minimum_duration_us
                    .map_or(event.duration_us, |value| value.min(event.duration_us)),
            );
            self.maximum_duration_us = Some(
                self.maximum_duration_us
                    .map_or(event.duration_us, |value| value.max(event.duration_us)),
            );
            let bucket = MAX_DIAGNOSTIC_BUCKETS
                .iter()
                .position(|bound| event.duration_us <= *bound)
                .unwrap_or(MAX_DIAGNOSTIC_BUCKETS.len() - 1);
            self.latency_buckets[bucket] = self.latency_buckets[bucket].saturating_add(1);
            if let Some(rows) = event.rows {
                self.rows_returned = self.rows_returned.saturating_add(rows);
            }
            if let Some(columns) = event.columns {
                self.columns_returned = self.columns_returned.saturating_add(columns);
            }
            if let Some(bytes) = event.bytes {
                self.bytes_returned = Some(
                    self.bytes_returned
                        .unwrap_or_default()
                        .saturating_add(bytes),
                );
            }
        }
        match event.cache_state {
            Some(DiagnosticCacheState::Hit) => self.cache_hits = self.cache_hits.saturating_add(1),
            Some(DiagnosticCacheState::Miss) => {
                self.cache_misses = self.cache_misses.saturating_add(1);
            }
            Some(DiagnosticCacheState::Eviction) => {
                self.cache_evictions = self.cache_evictions.saturating_add(1);
            }
            None => {}
        }
        match event.explorer_reused {
            Some(true) => {
                self.explorer_reused_count = self.explorer_reused_count.saturating_add(1);
            }
            Some(false) => {
                self.explorer_new_count = self.explorer_new_count.saturating_add(1);
            }
            None => {}
        }
        let count = self
            .operation_counts
            .entry(event.operation.clone())
            .or_default();
        *count = count.saturating_add(1);
    }
}

fn percentile_duration(
    buckets: &[u64; MAX_DIAGNOSTIC_BUCKETS.len()],
    percentile: u64,
) -> Option<u64> {
    let total = buckets.iter().copied().sum::<u64>();
    if total == 0 {
        return None;
    }
    let rank = total.saturating_mul(percentile).saturating_add(99) / 100;
    let mut seen = 0_u64;
    for (index, count) in buckets.iter().copied().enumerate() {
        seen = seen.saturating_add(count);
        if seen >= rank.max(1) {
            return Some(MAX_DIAGNOSTIC_BUCKETS[index]);
        }
    }
    MAX_DIAGNOSTIC_BUCKETS.last().copied()
}

fn empty_stats(enabled: bool, contention_dropped_events: u64) -> DiagnosticStats {
    DiagnosticStats {
        enabled,
        event_count: 0,
        retained_bytes: 0,
        recorded_events: 0,
        evicted_events: 0,
        oversize_dropped_events: 0,
        contention_dropped_events,
        dropped_events: contention_dropped_events,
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
    }
}

fn bounded_text(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes.saturating_sub("… [truncated]".len());
    while !value.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let mut result = value[..end].to_owned();
    result.push_str("… [truncated]");
    result
}

fn estimate_event_bytes(event: &DiagnosticEvent) -> usize {
    128usize
        .saturating_add(event.operation.len())
        .saturating_add(event.database.as_ref().map_or(0, String::len))
        .saturating_add(event.table.as_ref().map_or(0, String::len))
        .saturating_add(event.sql.as_ref().map_or(0, String::len))
        .saturating_add(
            event
                .parameters
                .iter()
                .fold(0usize, |bytes, value| bytes.saturating_add(value.len())),
        )
        .saturating_add(event.error_kind.as_ref().map_or(0, String::len))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().try_into().unwrap_or(u64::MAX)
        })
}

fn elapsed_us(started: Instant) -> u64 {
    started.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{atomic::Ordering, Arc, Barrier},
        thread,
    };

    use super::{
        DiagnosticCacheState, DiagnosticDetails, DiagnosticEvent, DiagnosticOutcome,
        DiagnosticsRecorder, MAX_DIAGNOSTIC_BYTES, MAX_DIAGNOSTIC_EVENTS,
    };

    fn record(recorder: &DiagnosticsRecorder, sequence: usize, sql: &str) {
        let span = recorder
            .begin_statement("run query", Some("tenant"), Some("events"), sql, sequence)
            .expect("diagnostics should be enabled");
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails {
                rows: Some(sequence as u64),
                columns: Some(3),
                ..DiagnosticDetails::default()
            },
        );
    }

    #[test]
    fn disabled_recorder_has_no_events_and_enabled_capture_retains_bounded_values() {
        let recorder = DiagnosticsRecorder::new();
        assert!(!recorder.is_enabled());
        assert!(recorder
            .begin_statement("run query", None, None, "SELECT secret", 1)
            .is_none());
        recorder.set_enabled(true);
        let mut span = recorder
            .begin_statement("run query", None, None, "SELECT ?", 1)
            .expect("diagnostics should be enabled");
        recorder.set_parameters(&mut span, ["visible value"]);
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails::default(),
        );
        let snapshot = recorder.snapshot(10);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.events[0].parameter_count, 1);
        assert_eq!(snapshot.events[0].parameters, ["visible value"]);
        assert!(!snapshot.events[0]
            .sql
            .as_deref()
            .unwrap_or_default()
            .contains("value"));
    }

    #[test]
    fn disabled_call_site_does_not_evaluate_lazy_diagnostic_arguments() {
        let recorder = DiagnosticsRecorder::new();
        let mut evaluated = false;
        let mut build_arguments = || {
            evaluated = true;
            ("run query", "SELECT secret", 1_usize)
        };

        // Expensive diagnostic-only argument construction belongs behind the
        // same single gate as the recorder call. The production connector
        // already has its SQL templates for dispatch, so this protects future
        // call sites that would otherwise format diagnostic-only values.
        let span = if recorder.is_enabled() {
            let (operation, sql, parameter_count) = build_arguments();
            recorder.begin_statement(operation, None, None, sql, parameter_count)
        } else {
            None
        };

        assert!(span.is_none());
        assert!(!evaluated);
        assert!(recorder.snapshot(10).events.is_empty());
    }

    #[test]
    fn events_are_ordered_and_bounded_by_count() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        for sequence in 0..(MAX_DIAGNOSTIC_EVENTS + 5) {
            record(&recorder, sequence, "SELECT 1");
        }
        let snapshot = recorder.snapshot(MAX_DIAGNOSTIC_EVENTS + 5);
        assert_eq!(snapshot.events.len(), MAX_DIAGNOSTIC_EVENTS);
        assert!(snapshot.stats.dropped_events >= 5);
        assert_eq!(
            snapshot.stats.recorded_events,
            (MAX_DIAGNOSTIC_EVENTS + 5) as u64
        );
        assert_eq!(snapshot.stats.evicted_events, 5);
        assert_eq!(snapshot.stats.oversize_dropped_events, 0);
        assert_eq!(snapshot.stats.contention_dropped_events, 0);
        assert!(snapshot
            .events
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence));
        assert!(snapshot.stats.statement_count >= (MAX_DIAGNOSTIC_EVENTS + 5) as u64);
    }

    #[test]
    fn oversized_sql_is_truncated_and_retained_payload_is_bounded() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        for _ in 0..MAX_DIAGNOSTIC_EVENTS {
            record(&recorder, 1, &"x".repeat(MAX_DIAGNOSTIC_BYTES));
        }
        let snapshot = recorder.snapshot(MAX_DIAGNOSTIC_EVENTS);
        assert!(snapshot.stats.retained_bytes <= MAX_DIAGNOSTIC_BYTES as u64);
        assert!(snapshot.events.iter().all(|event| {
            event
                .sql
                .as_deref()
                .is_some_and(|sql| sql.contains("truncated"))
        }));
    }

    #[test]
    fn aggregates_track_outcomes_cache_and_pool_signals() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        recorder.record_signal(
            "table_page_cache",
            Some("tenant"),
            Some("events"),
            DiagnosticOutcome::Success,
            DiagnosticDetails {
                cache_state: Some(DiagnosticCacheState::Hit),
                explorer_reused: Some(true),
                ..DiagnosticDetails::default()
            },
        );
        let span = recorder
            .begin_statement("run query", None, None, "SELECT 1", 0)
            .expect("diagnostics should be enabled");
        recorder.finish(
            span,
            DiagnosticOutcome::Timeout,
            Some("fetch table page"),
            DiagnosticDetails {
                explorer_reused: Some(false),
                ..DiagnosticDetails::default()
            },
        );
        let stats = recorder.snapshot(10).stats;
        assert_eq!(stats.cache_hits, 1);
        assert_eq!(stats.explorer_reused_count, 1);
        assert_eq!(stats.explorer_new_count, 1);
        assert_eq!(stats.timeout_count, 1);
        assert!(stats.p50_duration_us.is_some());
        assert!(stats.p95_duration_us.is_some());
    }

    #[test]
    fn a_span_from_an_old_capture_generation_is_discarded_without_retention() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        let span = recorder
            .begin_statement("run query", None, None, "SELECT 1", 0)
            .expect("diagnostics should be enabled");

        recorder.set_enabled(false);
        // Re-enabling must not make the old span valid again.
        recorder.set_enabled(true);
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails::default(),
        );

        let snapshot = recorder.snapshot(10);
        assert!(snapshot.events.is_empty());
        assert_eq!(snapshot.stats.recorded_events, 0);
        assert_eq!(snapshot.stats.statement_count, 0);
    }

    #[test]
    fn disabling_capture_clears_retained_events_and_aggregate_counters() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        record(&recorder, 1, "SELECT 1");
        assert_eq!(recorder.snapshot(10).stats.statement_count, 1);

        recorder.set_enabled(false);
        let stopped = recorder.snapshot(10);
        assert!(!stopped.stats.enabled);
        assert!(stopped.events.is_empty());
        assert_eq!(stopped.stats.recorded_events, 0);
        assert_eq!(stopped.stats.statement_count, 0);

        // Re-enabling starts a fresh session trace rather than reviving the
        // data captured before the stop.
        recorder.set_enabled(true);
        let restarted = recorder.snapshot(10);
        assert!(restarted.events.is_empty());
        assert_eq!(restarted.stats.recorded_events, 0);
    }

    #[test]
    fn clear_invalidates_in_flight_spans_and_resets_lifetime_counters() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        record(&recorder, 1, "SELECT 1");
        let span = recorder
            .begin_statement("run query", None, None, "SELECT stale", 0)
            .expect("diagnostics should be enabled");

        recorder.clear();
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails::default(),
        );

        let snapshot = recorder.snapshot(10);
        assert!(snapshot.events.is_empty());
        assert_eq!(snapshot.stats.recorded_events, 0);
        assert_eq!(snapshot.stats.dropped_events, 0);
    }

    #[test]
    fn oversize_and_contention_drops_are_reported_separately() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        let capture_token = recorder.capture_state.load(Ordering::Acquire);
        recorder.commit(
            DiagnosticEvent {
                sequence: 1,
                timestamp_ms: 0,
                operation: "run query".to_owned(),
                database: None,
                table: None,
                sql: Some("x".repeat(MAX_DIAGNOSTIC_BYTES)),
                parameter_count: 0,
                parameters: Vec::new(),
                outcome: DiagnosticOutcome::Success,
                duration_us: 1,
                rows: None,
                columns: None,
                bytes: None,
                error_kind: None,
                cache_state: None,
                explorer_reused: None,
            },
            capture_token,
        );
        let span = recorder
            .begin_statement("run query", None, None, "SELECT 2", 0)
            .expect("diagnostics should be enabled");
        let state_guard = recorder.state.lock().expect("state lock should succeed");
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails::default(),
        );
        drop(state_guard);

        let stats = recorder.snapshot(10).stats;
        assert_eq!(stats.recorded_events, 1);
        assert_eq!(stats.event_count, 0);
        assert_eq!(stats.oversize_dropped_events, 1);
        assert_eq!(stats.contention_dropped_events, 1);
        assert_eq!(stats.evicted_events, 0);
        assert_eq!(stats.dropped_events, 2);
    }

    #[test]
    fn unknown_bytes_remain_absent_and_explorer_reuse_is_explicit() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        recorder.record_signal(
            "explorer_pool_acquire",
            None,
            None,
            DiagnosticOutcome::Success,
            DiagnosticDetails {
                explorer_reused: Some(true),
                ..DiagnosticDetails::default()
            },
        );
        let first = recorder.snapshot(10);
        assert_eq!(first.stats.bytes_returned, None);
        assert_eq!(first.stats.explorer_reused_count, 1);
        assert!(first
            .stats
            .operation_counts
            .iter()
            .any(|entry| entry.operation == "explorer_pool_acquire"));

        let span = recorder
            .begin_statement("run query", None, None, "SELECT 3", 0)
            .expect("diagnostics should be enabled");
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails {
                bytes: Some(42),
                ..DiagnosticDetails::default()
            },
        );
        assert_eq!(recorder.snapshot(10).stats.bytes_returned, Some(42));
    }

    #[test]
    fn concurrent_producers_snapshots_and_clears_stay_bounded() {
        const PRODUCER_COUNT: usize = 4;
        const EVENTS_PER_PRODUCER: usize = 600;
        const SNAPSHOT_COUNT: usize = 256;
        const CLEAR_COUNT: usize = 32;

        let recorder = Arc::new(DiagnosticsRecorder::new());
        recorder.set_enabled(true);
        let start = Arc::new(Barrier::new(PRODUCER_COUNT + 2));
        let mut workers = Vec::with_capacity(PRODUCER_COUNT + 2);

        for producer_id in 0..PRODUCER_COUNT {
            let recorder = Arc::clone(&recorder);
            let start = Arc::clone(&start);
            workers.push(thread::spawn(move || {
                start.wait();
                for event_id in 0..EVENTS_PER_PRODUCER {
                    let Some(span) = recorder.begin_statement(
                        "stress query",
                        Some("tenant"),
                        Some("events"),
                        "SELECT ?",
                        1,
                    ) else {
                        panic!("capture remains enabled during the stress run");
                    };
                    recorder.finish(
                        span,
                        DiagnosticOutcome::Success,
                        None,
                        DiagnosticDetails {
                            rows: Some((producer_id * EVENTS_PER_PRODUCER + event_id) as u64),
                            ..DiagnosticDetails::default()
                        },
                    );
                    if event_id % 32 == 0 {
                        thread::yield_now();
                    }
                }
            }));
        }

        let recorder_for_snapshots = Arc::clone(&recorder);
        let start_for_snapshots = Arc::clone(&start);
        workers.push(thread::spawn(move || {
            start_for_snapshots.wait();
            for _ in 0..SNAPSHOT_COUNT {
                let snapshot = recorder_for_snapshots.snapshot(MAX_DIAGNOSTIC_EVENTS);
                assert_snapshot_invariants(&snapshot);
                thread::yield_now();
            }
        }));

        let recorder_for_clears = Arc::clone(&recorder);
        let start_for_clears = Arc::clone(&start);
        workers.push(thread::spawn(move || {
            start_for_clears.wait();
            for _ in 0..CLEAR_COUNT {
                recorder_for_clears.clear();
                thread::yield_now();
            }
        }));

        for worker in workers {
            worker.join().expect("diagnostics worker should not panic");
        }

        let final_snapshot = recorder.snapshot(MAX_DIAGNOSTIC_EVENTS);
        assert_snapshot_invariants(&final_snapshot);
        recorder.clear();
        let cleared = recorder.snapshot(MAX_DIAGNOSTIC_EVENTS);
        assert!(cleared.events.is_empty());
        assert_eq!(cleared.stats.event_count, 0);
        assert_eq!(cleared.stats.recorded_events, 0);
        assert_eq!(cleared.stats.dropped_events, 0);
    }

    fn assert_snapshot_invariants(snapshot: &super::DiagnosticSnapshot) {
        assert!(snapshot.events.len() <= MAX_DIAGNOSTIC_EVENTS);
        assert_eq!(snapshot.stats.event_count as usize, snapshot.events.len());
        assert!(snapshot.stats.retained_bytes <= MAX_DIAGNOSTIC_BYTES as u64);
        assert!(snapshot.stats.recorded_events >= u64::from(snapshot.stats.event_count));
        assert_eq!(
            snapshot.stats.dropped_events,
            snapshot
                .stats
                .evicted_events
                .saturating_add(snapshot.stats.oversize_dropped_events)
                .saturating_add(snapshot.stats.contention_dropped_events)
        );
        assert!(snapshot.stats.statement_count >= snapshot.stats.recorded_events);

        // Sequence allocation is atomic, but lock acquisition can commit
        // events in a different order. Verify uniqueness without assuming
        // that concurrent commit order is the sequence order.
        let mut sequences = snapshot
            .events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>();
        sequences.sort_unstable();
        assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
