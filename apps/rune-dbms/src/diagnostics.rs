//! Bounded, session-only diagnostics controller for the Rune host.
//!
//! The Rust recorder clears itself when disabled. Keep the last bounded local
//! snapshot across pause; turning capture off and Clear are privacy boundaries.
use crate::ai_context::{build_prompt, PromptContext};
use my_dbms_ffi::{DiagnosticsEventRecord, DiagnosticsSnapshotRecord, ExplorerEngine};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const EVENT_LIMIT: usize = 2_000;
pub const TEXT_LIMIT: usize = 64 * 1024;

/// Fixed, stable operation-kind labels, mirroring Swift's
/// `DiagnosticsOperationKind.allCases` display names. The filter is bounded to
/// this set instead of drifting with whichever operations happen to be seen.
pub const OPERATION_KIND_LABELS: [&str; 10] = [
    "Connection",
    "Catalog",
    "Schema",
    "Browse",
    "Query",
    "Edit",
    "Export",
    "Autocomplete",
    "Cache",
    "Other",
];

/// Map a raw engine operation label onto one of the fixed operation kinds.
/// Mirrors Swift's `DiagnosticsOperationKind.classifyEngineLabel`: cache
/// signals are checked first so cache labels are not misread as browse or
/// catalog work, and the remaining probes keep the same priority order.
pub fn classify_operation(raw: &str) -> &'static str {
    let value = raw.to_lowercase();
    if value.contains("cache") {
        "Cache"
    } else if value.contains("connection") || value.contains("pool") {
        "Connection"
    } else if value.contains("catalog")
        || value.contains("database")
        || (value.contains("table") && value.contains("list"))
    {
        "Catalog"
    } else if value.contains("describe")
        || value.contains("schema")
        || value.contains("create table")
    {
        "Schema"
    } else if value.contains("browse") || value.contains("page") {
        "Browse"
    } else if value.contains("update") || value.contains("edit") {
        "Edit"
    } else if value.contains("export") {
        "Export"
    } else if value.contains("complete") {
        "Autocomplete"
    } else if value.contains("query") || value.contains("select") || value.contains("execute") {
        "Query"
    } else {
        "Other"
    }
}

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
        if let Some(op) = &f.operation {
            // A pill may name a raw engine label or one of the fixed operation
            // kinds. Both select the same event set, so neither form of the
            // filter can silently show an empty timeline.
            if op != &self.operation && op != classify_operation(&self.operation) {
                return false;
            }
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

/// Outcomes card detail. The cancelled segment is omitted while the count is
/// zero so traces captured by an engine without cancellation telemetry keep
/// their established wording.
pub fn outcomes_detail(x: &Metrics) -> String {
    if x.cancellations == 0 {
        format!("{} failed · {} timed out", x.errors, x.timeouts)
    } else {
        format!(
            "{} failed · {} timed out · {} cancelled",
            x.errors, x.timeouts, x.cancellations
        )
    }
}

/// Cache card detail. Byte totals are shown only when the engine supplied
/// them; otherwise the eviction count stands alone as before.
pub fn cache_detail(x: &Metrics) -> String {
    match x.cache_bytes {
        Some(bytes) => format!("{} · {} evictions", bytes_text(bytes), x.cache_evictions),
        None => format!("{} evictions", x.cache_evictions),
    }
}

/// Per-event cache eviction count. The generated record carries a cache state
/// but no per-event eviction counter, so an eviction signal contributes one,
/// matching Swift's boundary mapping.
pub fn event_cache_evictions(e: &Event) -> u64 {
    u64::from(e.cache.as_deref() == Some("Eviction"))
}

/// Per-event cache byte total. The generated record has no such field, so the
/// value is unavailable; the detail row is rendered only when one is present.
pub fn event_cache_bytes(_e: &Event) -> Option<u64> {
    None
}

#[allow(dead_code)] // consumed by the view wiring in a later round
fn opt_duration_us(v: Option<u64>) -> String {
    v.map(duration_text).unwrap_or_else(|| "—".into())
}

#[allow(dead_code)] // consumed by the view wiring in a later round
fn bytes_text(v: u64) -> String {
    if v < 1000 {
        format!("{v} bytes")
    } else if v < 1_000_000 {
        format!("{:.1} kB", v as f64 / 1000.0)
    } else {
        format!("{:.1} MB", v as f64 / 1_000_000.0)
    }
}

/// UTC display text. Deterministic: no local time zone is loaded.
#[allow(dead_code)] // consumed by the view wiring in a later round
pub fn format_event_time(timestamp_ms: u64) -> String {
    i64::try_from(timestamp_ms)
        .ok()
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
        .map(|time| time.to_string().replace('T', " ").replace('Z', " UTC"))
        .unwrap_or_else(|| format!("{timestamp_ms} ms since epoch"))
}

/// Cache and explorer-pool summary shared by the detail pane and the AI prompt.
pub fn cache_explorer_text(e: &Event) -> String {
    let mut parts = vec![format!(
        "Cache state: {}",
        e.cache.as_deref().unwrap_or("Not applicable")
    )];
    if let Some(bytes) = event_cache_bytes(e) {
        parts.push(format!("Cache bytes: {}", bytes_text(bytes)));
    }
    parts.push(format!("Cache evictions: {}", event_cache_evictions(e)));
    parts.push(format!(
        "Explorer pool reused: {}",
        e.explorer_reused
            .map(|v| if v { "yes" } else { "no" })
            .unwrap_or("unavailable")
    ));
    parts.join(" · ")
}

#[allow(dead_code)] // consumed by the lazy AI prompt helper
fn opt_count(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "—".into())
}

#[allow(dead_code)] // consumed by the lazy AI prompt helper
fn generic_explanation(e: &Event) -> String {
    if e.sql.starts_with("(engine signal") {
        "This is an internal Rust engine signal recorded while serving a UI request. It describes cache, lifecycle, or coordination work and does not necessarily represent a SQL statement sent to MySQL."
    } else {
        "The UI requested database work, Rust executed this bounded SQL operation through the MySQL driver, and returned typed data or an error. SQL and ordered bound values below show exactly what the client supplied."
    }
    .to_string()
}

#[allow(dead_code)] // consumed by the lazy AI prompt helper
fn explanation(e: &Event) -> String {
    match e.operation.as_str() {
        "table_page_cache" => "Rust served this table page from its retained browse-session cache. The UI asked for the page, but no SQL statement was sent to MySQL. A hit means faster navigation back to recently viewed data.",
        "schema_cache" | "table_catalog_cache" | "database_catalog_cache" => "Rust resolved schema or catalog data from a bounded cache instead of fetching it again. The UI requested metadata; MySQL is involved only on a cache miss or explicit refresh.",
        "explorer_pool_acquire" => "The Swift UI requested database work and Rust acquired or reused its per-profile explorer object. This describes engine-level reuse; it does not prove whether the MySQL driver reused a physical network connection.",
        "fetch table page" => "Rust built and executed the paginated SELECT shown below, then decoded a bounded result page for the UI. UI → Rust → MySQL are all involved; filters, limit, and offset appear as ordered bound values.",
        "prepare query" => "Rust asked MySQL to prepare and validate the statement before execution. This can expose invalid SQL early and lets the driver reuse its prepared-statement machinery.",
        "run query" => "Rust sent this user-entered statement to MySQL and decoded its bounded result for the UI. The duration shown is end-to-end connector time, not server execution time alone.",
        "list databases" | "resolve database" | "list tables" => "Rust queried MySQL's information_schema to resolve navigation data for the UI. The SQL template and its ordered bound values are shown below.",
        "describe table" | "describe table indexes" | "describe table statistics" | "describe primary key" | "show create table" => "Rust queried MySQL metadata needed to describe this table, its keys, or storage details. The UI uses this information for columns, browsing, and safe row actions.",
        "read table cell" => "Rust executed a primary-key-bounded SELECT to load one complete cell value for the detail panel. The ordered values identify the selected row without interpolating them into SQL.",
        "update table cell" => "Rust executed a primary-key-bounded UPDATE after client policy checks. The first bound value is the new cell value; the remaining values identify the target row.",
        "select database" => "Rust selected the active MySQL database on a connection before preparing or running the requested statement. This is connector setup work, not a result-producing query.",
        "test connection" => "Rust sent a minimal SELECT 1 through the MySQL driver to verify that the profile can connect and execute a statement.",
        _ => return generic_explanation(e),
    }
    .to_string()
}

/// Build the same redacted prompt the Detail pane shows, on demand. The view
/// must call this inside its copy callback instead of on every frame.
#[allow(dead_code)] // wired into the view's copy callback in a later round
pub fn event_ai_prompt(e: &Event) -> String {
    let mut details = vec![
        ("operation", e.operation.clone()),
        ("context", context_text(e)),
        ("outcome", e.outcome.clone()),
        ("duration", duration_text(e.duration_us)),
        (
            "rows / columns / bytes",
            format!(
                "{} / {} / {}",
                opt_count(e.rows),
                opt_count(e.columns),
                e.bytes.map(bytes_text).unwrap_or_else(|| "—".into()),
            ),
        ),
        ("meaning", explanation(e)),
        ("cache and pool", cache_explorer_text(e)),
        (
            "parameters",
            if e.parameters.is_empty() {
                "(none)".to_owned()
            } else {
                format!("{} bound parameter(s), values masked", e.parameters.len())
            },
        ),
    ];
    if let Some(err) = &e.error {
        details.push(("error category", err.clone()));
    }
    build_prompt(&PromptContext {
        title: "Diagnostics event review",
        sql: Some(&e.sql),
        mode: None,
        details,
        raw: None,
        ask: "Explain what happened here in beginner terms, whether this outcome looks expected, and 2-3 concrete checks I should run next. Do not invent schema details.",
    })
}

/// Convenience for a copy callback that captures only the event id.
#[allow(dead_code)] // wired into the view's copy callback in a later round
pub fn event_ai_prompt_for_id(model: &Model, event_id: u64) -> Option<String> {
    model
        .events
        .iter()
        .find(|e| e.id == event_id)
        .map(event_ai_prompt)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub event_count: u64,
    pub statements: u64,
    pub successes: u64,
    pub errors: u64,
    pub timeouts: u64,
    pub cancellations: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub max_us: Option<u64>,
    pub rows: u64,
    pub columns: u64,
    pub bytes: Option<u64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// Sum of event-level cache byte totals, `None` when the engine reports no
    /// such value. The engine currently exposes retained trace bytes instead,
    /// which is a different population and is not presented as cache bytes.
    pub cache_bytes: Option<u64>,
    pub cache_evictions: u64,
    pub explorer_reused: u64,
    pub explorer_new: u64,
    pub dropped: u64,
    pub retained_bytes: u64,
    pub operation_counts: Vec<(String, u64)>,
}

type FilterMemoKey = (u64, u64, usize, Option<u64>, Option<u64>, Filter);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FilterMemo {
    key: Option<FilterMemoKey>,
    indices: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DerivedMemo {
    valid: bool,
    generation: u64,
    revision: u64,
    len: usize,
    first: Option<u64>,
    last: Option<u64>,
    filter: Filter,
    operations: Vec<String>,
    any_parameters: bool,
}

/// One rendered metric card. Formatting is keyed by `Metrics`, so the strings
/// are built once per snapshot instead of once per frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetricCard {
    pub value: String,
    pub sub: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MetricsMemo {
    valid: bool,
    generation: u64,
    metrics: Metrics,
    cards: Vec<MetricCard>,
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
    data_revision: u64,
    filtered_memo: RefCell<FilterMemo>,
    derived_memo: RefCell<DerivedMemo>,
    metrics_memo: RefCell<MetricsMemo>,
    event_time_cache: RefCell<HashMap<u64, (u64, String)>>,
}
impl Model {
    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        *self.filtered_memo.borrow_mut() = FilterMemo::default();
        *self.derived_memo.borrow_mut() = DerivedMemo::default();
        *self.metrics_memo.borrow_mut() = MetricsMemo::default();
    }

    fn filter_memo_key(&self) -> FilterMemoKey {
        (
            self.generation,
            self.data_revision,
            self.events.len(),
            self.events.first().map(|e| e.id),
            self.events.last().map(|e| e.id),
            self.filter.clone(),
        )
    }

    pub fn filtered(&self) -> Vec<&Event> {
        let key = self.filter_memo_key();
        if let Some(memo) = self.filtered_memo.borrow().key.as_ref() {
            if memo == &key {
                return self
                    .filtered_memo
                    .borrow()
                    .indices
                    .iter()
                    .filter_map(|&i| self.events.get(i))
                    .collect();
            }
        }
        let q = self.filter.text.trim();
        let q_lower = q.to_lowercase();
        let indices: Vec<usize> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| e.matches_prepared(&self.filter, q, &q_lower, self.cache.get(&e.id)))
            .map(|(i, _)| i)
            .collect();
        let result = indices.iter().filter_map(|&i| self.events.get(i)).collect();
        let mut memo = self.filtered_memo.borrow_mut();
        memo.key = Some(key);
        memo.indices = indices;
        result
    }

    #[allow(dead_code)] // consumed by the view wiring in a later round
    fn derived_valid(&self) -> bool {
        let memo = self.derived_memo.borrow();
        memo.valid
            && memo.generation == self.generation
            && memo.revision == self.data_revision
            && memo.len == self.events.len()
            && memo.first == self.events.first().map(|e| e.id)
            && memo.last == self.events.last().map(|e| e.id)
            && memo.filter == self.filter
    }

    #[allow(dead_code)] // consumed by the view wiring in a later round
    fn refresh_derived(&self) {
        let mut names: Vec<String> = self.events.iter().map(|e| e.operation.clone()).collect();
        names.sort();
        names.dedup();
        let mut operations: Vec<String> = names.into_iter().take(12).collect();
        if let Some(selected) = self.filter.operation.as_ref() {
            if !operations.iter().any(|n| n == selected) {
                operations.push(selected.clone());
            }
        }
        let any_parameters = self.events.iter().any(|e| !e.parameters.is_empty());
        let mut memo = self.derived_memo.borrow_mut();
        memo.valid = true;
        memo.generation = self.generation;
        memo.revision = self.data_revision;
        memo.len = self.events.len();
        memo.first = self.events.first().map(|e| e.id);
        memo.last = self.events.last().map(|e| e.id);
        memo.filter = self.filter.clone();
        memo.operations = operations;
        memo.any_parameters = any_parameters;
    }

    /// First 12 distinct operation names, plus the active filter even when it
    /// sorts beyond that window so it can always be deselected.
    #[allow(dead_code)] // called by the view's operation_filter_names in a later round
    pub fn operations(&self) -> Vec<String> {
        if !self.derived_valid() {
            self.refresh_derived();
        }
        self.derived_memo.borrow().operations.clone()
    }

    #[allow(dead_code)] // called by the view's any_event_has_parameters in a later round
    pub fn any_event_has_parameters(&self) -> bool {
        if !self.derived_valid() {
            self.refresh_derived();
        }
        self.derived_memo.borrow().any_parameters
    }

    /// Pre-formatted metric cards, recomputed only when the snapshot changes.
    #[allow(dead_code)] // called by the view's metric_strip in a later round
    pub fn metric_cards(&self) -> Vec<MetricCard> {
        {
            let memo = self.metrics_memo.borrow();
            if memo.valid && memo.generation == self.generation && memo.metrics == self.metrics {
                return memo.cards.clone();
            }
        }
        let x = &self.metrics;
        let cards = vec![
            MetricCard {
                value: format!("{}", x.event_count),
                sub: format!("{} lifetime SQL statements", x.statements),
            },
            MetricCard {
                value: format!(
                    "{} / {}",
                    opt_duration_us(x.p50_us),
                    opt_duration_us(x.p95_us)
                ),
                sub: format!("max {}", opt_duration_us(x.max_us)),
            },
            MetricCard {
                value: format!("{} / {}", x.rows, x.columns),
                sub: format!(
                    "{} total bytes",
                    x.bytes.map(bytes_text).unwrap_or_else(|| "—".into())
                ),
            },
            MetricCard {
                value: format!("{} successes", x.successes),
                sub: outcomes_detail(x),
            },
            MetricCard {
                value: if x.operation_counts.is_empty() {
                    "—".into()
                } else {
                    format!("{} kinds", x.operation_counts.len())
                },
                sub: {
                    let visible = x
                        .operation_counts
                        .iter()
                        .take(3)
                        .map(|(name, count)| format!("{name} {count}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let remaining = x.operation_counts.len().saturating_sub(3);
                    if remaining > 0 {
                        format!("{visible} · +{remaining} more")
                    } else {
                        visible
                    }
                },
            },
            MetricCard {
                value: format!("{} hits · {} misses", x.cache_hits, x.cache_misses),
                sub: cache_detail(x),
            },
            MetricCard {
                value: if x.explorer_reused + x.explorer_new == 0 {
                    "—".into()
                } else {
                    format!("{} reused", x.explorer_reused)
                },
                sub: if x.explorer_reused + x.explorer_new == 0 {
                    "reuse telemetry unavailable".into()
                } else {
                    format!("{} acquisition signals", x.explorer_reused + x.explorer_new)
                },
            },
            MetricCard {
                value: format!("{} failures", x.errors),
                sub: format!("{} dropped events", x.dropped),
            },
        ];
        let mut memo = self.metrics_memo.borrow_mut();
        memo.valid = true;
        memo.generation = self.generation;
        memo.metrics = self.metrics.clone();
        memo.cards = cards.clone();
        cards
    }

    /// UTC display text for one event, keyed by id and timestamp.
    #[allow(dead_code)] // called by the view's timeline renderer in a later round
    pub fn cached_event_time(&self, e: &Event) -> String {
        if let Some((timestamp, text)) = self.event_time_cache.borrow().get(&e.id) {
            if *timestamp == e.timestamp_ms {
                return text.clone();
            }
        }
        let text = format_event_time(e.timestamp_ms);
        self.event_time_cache
            .borrow_mut()
            .insert(e.id, (e.timestamp_ms, text.clone()));
        text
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
        self.event_time_cache.borrow_mut().clear();
        self.selected = None;
        self.metrics = Metrics::default();
        self.reveal_parameters = false;
        self.loading = false;
    }
    pub fn clear_local(&mut self) {
        self.bump();
        self.events.clear();
        self.cache.clear();
        self.event_time_cache.borrow_mut().clear();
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
        //
        // A poll returns the same bounded window until new events arrive. The
        // merge keeps the existing event for a repeated sequence id, so those
        // records can be skipped before any conversion, lowercase key, cache
        // insert, sort, or dedup work happens.
        let existing: HashSet<u64> = self.events.iter().map(|e| e.id).collect();
        let mut incoming: Vec<Event> = Vec::new();
        for record in s.events {
            if existing.contains(&record.sequence) {
                continue;
            }
            let event = Event::from_record(record);
            self.cache.insert(event.id, Cached::from_event(&event));
            incoming.push(event);
        }
        if !incoming.is_empty() {
            let mut merged = std::mem::take(&mut self.events);
            merged.append(&mut incoming);
            merged.sort_by_key(|event| event.id);
            merged.dedup_by_key(|event| event.id);
            let evicted = merged.len() > EVENT_LIMIT;
            self.events = merged.into_iter().rev().take(EVENT_LIMIT).collect();
            self.events.reverse();
            // Only cap eviction can strand a cache entry: no new id was
            // inserted for a record already in the retained window.
            if evicted {
                self.prune_cache();
            }
            self.data_revision = self.data_revision.wrapping_add(1);
            *self.filtered_memo.borrow_mut() = FilterMemo::default();
        }
        let x = s.stats;
        self.metrics.event_count = self.events.len() as u64;
        self.metrics.statements = x.statement_count;
        self.metrics.successes = x.success_count;
        self.metrics.errors = x.error_count;
        self.metrics.timeouts = x.timeout_count;
        // The generated aggregate has no cancellation counter (Swift's bridge
        // reports zero for the same reason). Derive it from retained outcomes
        // so a future Cancelled outcome is reflected rather than dropped.
        self.metrics.cancellations = self
            .events
            .iter()
            .filter(|e| e.outcome == "Cancelled")
            .count() as u64;
        self.metrics.p50_us = x.p50_duration_us;
        self.metrics.p95_us = x.p95_duration_us;
        self.metrics.max_us = x.maximum_duration_us;
        self.metrics.rows = x.rows_returned;
        self.metrics.columns = x.columns_returned;
        self.metrics.bytes = x.bytes_returned;
        self.metrics.cache_hits = x.cache_hits;
        self.metrics.cache_misses = x.cache_misses;
        // DiagnosticsEventRecord carries a cache state but no per-event cache
        // byte total, so no honest value can be imported yet.
        self.metrics.cache_bytes = None;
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

// ---------------------------------------------------------------------------
// Query plan lab (F-121 / T-114)
//
// The plan lab is a separate, bounded projection of an EXPLAIN plan. It never
// shares the SQL console's controller, token, or cancellation path. All state
// here is session-only and fenced by generation, diagnostics session, and the
// browse context that produced the statement.
// ---------------------------------------------------------------------------

use crate::explain_learning::{self, PlanInsight, PlanSummary};
use crate::query::QueryExecutionToken;
use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};

pub const PLAN_RAW_LIMIT: usize = 16 * 1024;
const MAX_INSIGHT_NODES: usize = 512;
const MAX_RAW_DEPTH: usize = 24;
const MAX_RAW_CHILDREN: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanLabPhase {
    #[default]
    Idle,
    Running,
    Done,
    Error,
}

/// Identity of the browse context the lab statement was rendered from. Route
/// is deliberately absent: the lab runs from Diagnostics over a Browse page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanLabContext {
    pub tab: String,
    pub tab_session: String,
    pub profile: String,
    pub database: String,
    pub table: String,
}

#[derive(Clone, Debug)]
pub struct PlanLabResult {
    pub sql: String,
    pub analyze: bool,
    pub database: String,
    pub table: String,
    pub engine: String,
    pub summary: PlanSummary,
    pub insights: Vec<PlanInsight>,
    pub glossary: Vec<(String, String)>,
    pub raw: Option<String>,
    pub plan_truncated: bool,
}

pub type PlanLabOutcome = Result<PlanLabResult, String>;

#[derive(Clone, Debug)]
pub struct PlanLabState {
    pub context: Option<PlanLabContext>,
    pub phase: PlanLabPhase,
    pub result: Option<PlanLabResult>,
    pub error: Option<String>,
    pub raw_expanded: bool,
    /// Set the moment Cancel is pressed and cleared only when the worker
    /// actually returns. Explain and Analyze stay disabled while it is set so
    /// a cancelled SELECT cannot overlap a newly dispatched one.
    pub cancel_pending: bool,
    pub generation: u64,
    pub session: u64,
    pub running_analyze: bool,
    /// Generation of the fenced request whose late completion settles Cancel.
    cancel_generation: Option<u64>,
    token: Option<QueryExecutionToken>,
}

impl Default for PlanLabState {
    fn default() -> Self {
        Self {
            context: None,
            phase: PlanLabPhase::Idle,
            result: None,
            error: None,
            raw_expanded: false,
            cancel_pending: false,
            generation: 0,
            session: 0,
            running_analyze: false,
            cancel_generation: None,
            token: None,
        }
    }
}

impl PlanLabState {
    /// Arm one request. Returns the generation and the fresh token the worker
    /// must carry; no other query path sees either value.
    pub fn begin(
        &mut self,
        context: PlanLabContext,
        session: u64,
        analyze: bool,
    ) -> (u64, QueryExecutionToken) {
        self.context = Some(context);
        self.session = session;
        self.generation = self.generation.wrapping_add(1);
        self.phase = PlanLabPhase::Running;
        self.result = None;
        self.error = None;
        self.raw_expanded = false;
        self.running_analyze = analyze;
        self.cancel_pending = false;
        self.cancel_generation = None;
        let token = QueryExecutionToken::new();
        self.token = Some(token.clone());
        (self.generation, token)
    }

    pub fn is_current(&self, generation: u64, session: u64, context: &PlanLabContext) -> bool {
        self.phase == PlanLabPhase::Running
            && self.generation == generation
            && self.session == session
            && self.context.as_ref() == Some(context)
    }

    pub fn settle(
        &mut self,
        generation: u64,
        session: u64,
        context: &PlanLabContext,
        outcome: PlanLabOutcome,
    ) -> bool {
        // A worker can return with a result (for example a connector error that
        // raced the Cancel). Its generation is already fenced, so the outcome is
        // discarded, but the return still settles the pending cancel.
        if self.cancel_pending && self.cancel_generation == Some(generation) {
            self.cancel_pending = false;
            self.cancel_generation = None;
        }
        if !self.is_current(generation, session, context) {
            return false;
        }
        self.token = None;
        match outcome {
            Ok(result) => {
                self.result = Some(result);
                self.error = None;
                self.phase = PlanLabPhase::Done;
            }
            Err(message) => {
                self.result = None;
                self.error = Some(message);
                self.phase = PlanLabPhase::Error;
            }
        }
        true
    }

    pub fn settle_cancelled(
        &mut self,
        generation: u64,
        session: u64,
        context: &PlanLabContext,
    ) -> bool {
        if !self.cancel_pending
            || self.cancel_generation != Some(generation)
            || self.session != session
            || self.context.as_ref() != Some(context)
        {
            return false;
        }
        self.token = None;
        self.cancel_pending = false;
        self.cancel_generation = None;
        true
    }

    /// Explicit Cancel: fence the in-flight worker's late result and hold the
    /// actions disabled until that worker reports that it actually returned.
    /// The blocking FFI call cannot be interrupted, so the SELECT may still be
    /// running after this returns.
    pub fn cancel(&mut self) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
        if self.phase == PlanLabPhase::Running {
            self.cancel_pending = true;
            self.cancel_generation = Some(self.generation);
        }
        self.generation = self.generation.wrapping_add(1);
        self.phase = PlanLabPhase::Idle;
        self.result = None;
        self.error = None;
        self.raw_expanded = false;
    }

    /// Context, route, tab, profile, or database changed. Drop retained work
    /// and results so nothing from the previous context can be displayed.
    pub fn invalidate(&mut self) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.context = None;
        self.phase = PlanLabPhase::Idle;
        self.result = None;
        self.error = None;
        self.raw_expanded = false;
        self.cancel_pending = false;
        self.cancel_generation = None;
    }
}

/// Turn a bounded typed plan into the presentation data the lab renders. All
/// text is derived from the already-bounded model; no engine or SQL is touched.
pub fn build_plan_lab_result(
    plan: &ExplainPlan,
    sql: String,
    analyze: bool,
    database: String,
    table: String,
    engine: String,
) -> PlanLabResult {
    let summary = explain_learning::summarize(plan);
    let mut insights: Vec<PlanInsight> = Vec::new();
    let mut counts: Vec<usize> = Vec::new();
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    if let Some(root) = &plan.root {
        let mut stack: Vec<&ExplainPlanNode> = vec![root];
        let mut visited = 0usize;
        while let Some(node) = stack.pop() {
            if visited >= MAX_INSIGHT_NODES {
                break;
            }
            visited += 1;
            if let Some(insight) = explain_learning::node_insight(node, analyze) {
                let key = (insight.title.clone(), insight.meaning.clone());
                if let Some(&index) = seen.get(&key) {
                    counts[index] += 1;
                } else {
                    seen.insert(key, insights.len());
                    insights.push(insight);
                    counts.push(1);
                }
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
    }
    for (insight, count) in insights.iter_mut().zip(counts) {
        if count > 1 {
            insight.title.push_str(&format!(" ×{count}"));
        }
    }
    let glossary = explain_learning::glossary(plan);
    let raw = raw_plan_json(plan);
    PlanLabResult {
        sql,
        analyze,
        database,
        table,
        engine,
        summary,
        insights,
        glossary,
        raw,
        plan_truncated: plan.truncated,
    }
}

fn raw_node(
    node: &ExplainPlanNode,
    depth: usize,
    remaining: &mut usize,
    shorten: bool,
) -> serde_json::Value {
    *remaining -= 1;
    let mut children = Vec::new();
    if depth < MAX_RAW_DEPTH {
        for child in node.children.iter().take(MAX_RAW_CHILDREN) {
            if *remaining == 0 {
                break;
            }
            children.push(raw_node(child, depth + 1, remaining, shorten));
        }
    }
    let excerpt = |text: &str, limit| {
        if shorten && text.len() > limit {
            let mut cut = limit;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            format!("{}…", &text[..cut])
        } else {
            text.to_owned()
        }
    };
    let omitted_children = node.children.len() - children.len();
    serde_json::json!({
        "operation": excerpt(&node.operation, 256),
        "detail": node.detail.as_deref().map(|detail| excerpt(detail, 512)),
        "estimated_cost": node.estimated_cost,
        "estimated_rows": node.estimated_rows,
        "actual_rows": node.actual_rows,
        "actual_time_ms": node.actual_time_ms,
        "omitted_children": omitted_children,
        "children": children,
    })
}

/// The typed plan carries no raw server text, so expose a bounded JSON
/// projection of exactly the fields the engine returned.
pub(crate) fn raw_plan_json(plan: &ExplainPlan) -> Option<String> {
    let root = plan.root.as_ref()?;
    let mut budget = (plan.node_count as usize).clamp(1, MAX_INSIGHT_NODES);
    let mut shorten = false;
    loop {
        let mut remaining = budget;
        let root = raw_node(root, 0, &mut remaining, shorten);
        let included = budget - remaining;
        let value = serde_json::json!({
            "analyze": plan.analyze,
            "node_count": plan.node_count,
            "truncated": plan.truncated,
            "projection_truncated": included < plan.node_count as usize || shorten,
            "root": root,
        });
        let text = serde_json::to_string_pretty(&value).ok()?;
        if text.len() <= PLAN_RAW_LIMIT {
            return Some(text);
        }
        budget = (included / 2).max(1);
        shorten = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_lab_node() -> ExplainPlanNode {
        ExplainPlanNode {
            id: 1,
            operation: "TABLE".into(),
            detail: Some("orders · ALL · NULL · Using filesort".into()),
            estimated_rows: Some(10.0),
            actual_rows: Some(200),
            ..Default::default()
        }
    }

    fn plan_lab_plan(analyze: bool) -> ExplainPlan {
        ExplainPlan {
            root: Some(plan_lab_node()),
            node_count: 1,
            truncated: false,
            analyze,
        }
    }

    #[test]
    fn plan_lab_result_uses_explain_learning_and_bounds_raw() {
        let result = build_plan_lab_result(
            &plan_lab_plan(true),
            "SELECT * FROM orders".into(),
            true,
            "tenant".into(),
            "orders".into(),
            "MySql".into(),
        );
        assert!(result.summary.headline.contains("1 full scan"));
        assert!(!result.insights.is_empty());
        assert_eq!(result.insights[0].title, "Full table scan");
        assert!(!result.glossary.is_empty());
        let raw = result.raw.unwrap();
        assert!(raw.contains("\"operation\": \"TABLE\""));
        assert!(raw.len() <= PLAN_RAW_LIMIT);
        assert!(result.sql.contains("SELECT"));
    }

    #[test]
    fn large_projection_is_valid_json_and_counts_omitted_children() {
        let child = ExplainPlanNode {
            operation: "🚀".repeat(1_000),
            detail: Some("\n".repeat(1_000)),
            ..Default::default()
        };
        let plan = ExplainPlan {
            root: Some(ExplainPlanNode {
                children: vec![child; 40],
                ..plan_lab_node()
            }),
            node_count: 41,
            ..plan_lab_plan(false)
        };
        let raw = raw_plan_json(&plan).unwrap();
        let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(raw.len() <= PLAN_RAW_LIMIT);
        assert_eq!(data["truncated"], false);
        assert_eq!(data["projection_truncated"], true);
        let root = &data["root"];
        let kept = root["children"].as_array().unwrap().len();
        assert!(kept > 0 && kept < 40);
        assert_eq!(root["omitted_children"], 40 - kept);
    }

    #[test]
    fn plan_lab_begin_settle_and_cancel_are_generation_and_session_fenced() {
        let mut lab = PlanLabState::default();
        let context = PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        };
        let (generation, token) = lab.begin(context.clone(), 7, false);
        assert_eq!(lab.phase, PlanLabPhase::Running);
        assert!(lab.is_current(generation, 7, &context));
        assert!(!lab.is_current(generation, 8, &context));

        let outcome = Ok(build_plan_lab_result(
            &plan_lab_plan(false),
            "SELECT 1".into(),
            false,
            "db".into(),
            "orders".into(),
            "MySql".into(),
        ));
        assert!(!lab.settle(generation, 8, &context, outcome.clone()));
        assert!(lab.settle(generation, 7, &context, outcome));
        assert_eq!(lab.phase, PlanLabPhase::Done);
        assert!(token.is_cancelled() == false);

        let (generation, token) = lab.begin(context.clone(), 7, true);
        lab.cancel();
        assert!(token.is_cancelled());
        assert_eq!(lab.phase, PlanLabPhase::Idle);
        assert!(!lab.settle(generation, 7, &context, Err("late".into())));
    }

    #[test]
    fn plan_lab_invalidate_clears_context_result_and_pending() {
        let mut lab = PlanLabState::default();
        let context = PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        };
        let (generation, token) = lab.begin(context.clone(), 3, false);
        lab.invalidate();
        assert!(token.is_cancelled());
        assert!(lab.context.is_none());
        assert!(lab.result.is_none());
        assert!(!lab.settle(
            generation,
            3,
            &context,
            Ok(build_plan_lab_result(
                &plan_lab_plan(false),
                "SELECT 1".into(),
                false,
                "db".into(),
                "orders".into(),
                "MySql".into()
            ))
        ));
    }

    #[test]
    fn plan_lab_cancel_pending_holds_until_the_worker_settles() {
        let mut lab = PlanLabState::default();
        let context = PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        };
        let (generation, token) = lab.begin(context.clone(), 7, true);
        assert!(!lab.cancel_pending);

        lab.cancel();
        assert!(token.is_cancelled());
        assert!(lab.cancel_pending);
        assert_eq!(lab.phase, PlanLabPhase::Idle);

        // A late error result from the cancelled worker is fenced from display
        // but still counts as the worker settling, releasing the pending flag.
        assert!(!lab.settle(generation, 7, &context, Err("late".into())));
        assert!(!lab.cancel_pending);
        assert!(lab.error.is_none());
        assert!(lab.result.is_none());
    }

    #[test]
    fn plan_lab_settle_cancelled_is_generation_session_and_context_fenced() {
        let mut lab = PlanLabState::default();
        let context = PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        };
        let (generation, _token) = lab.begin(context.clone(), 7, false);
        lab.cancel();
        assert!(lab.cancel_pending);

        assert!(!lab.settle_cancelled(generation, 8, &context));
        assert!(!lab.settle_cancelled(generation.wrapping_add(1), 7, &context));
        assert!(!lab.settle_cancelled(generation, 7, &PlanLabContext::default()));
        assert!(
            lab.cancel_pending,
            "mismatched settles must not release cancel"
        );

        assert!(lab.settle_cancelled(generation, 7, &context));
        assert!(!lab.cancel_pending);
    }

    #[test]
    fn stale_cancelled_completion_does_not_release_a_newer_request() {
        let mut lab = PlanLabState::default();
        let context = PlanLabContext {
            table: "orders".into(),
            ..Default::default()
        };
        let (first, _) = lab.begin(context.clone(), 7, false);
        lab.cancel();
        assert!(lab.cancel_pending);

        // Arming a new request clears the old cancel state; a fresh Cancel then
        // tracks only the newer generation.
        let (second, _) = lab.begin(context.clone(), 7, false);
        assert!(!lab.cancel_pending);
        lab.cancel();
        assert!(lab.cancel_pending);

        assert!(!lab.settle_cancelled(first, 7, &context));
        assert!(
            lab.cancel_pending,
            "the first worker's completion must not release the second cancel"
        );
        assert!(lab.settle_cancelled(second, 7, &context));
        assert!(!lab.cancel_pending);
    }

    #[test]
    fn plan_lab_result_dedups_identical_insights_and_keeps_distinct_signals() {
        fn scan_node(id: u64) -> ExplainPlanNode {
            ExplainPlanNode {
                id,
                operation: "TABLE".into(),
                detail: Some("orders · ALL · NULL · Using filesort".into()),
                ..Default::default()
            }
        }
        let mut root = scan_node(1);
        root.children = vec![
            scan_node(2),
            scan_node(3),
            ExplainPlanNode {
                id: 4,
                operation: "Sort".into(),
                detail: Some("Using filesort".into()),
                ..Default::default()
            },
        ];
        let plan = ExplainPlan {
            root: Some(root),
            node_count: 4,
            truncated: false,
            analyze: false,
        };
        let result = build_plan_lab_result(
            &plan,
            "SELECT 1".into(),
            false,
            "db".into(),
            "orders".into(),
            "MySql".into(),
        );
        assert_eq!(
            result.summary.full_scans, 3,
            "summary counters stay per-node"
        );
        assert_eq!(
            result.insights.len(),
            2,
            "identical scans collapse while the filesort signal stays distinct"
        );
        assert_eq!(result.insights[0].title, "Full table scan ×3");
        assert_eq!(result.insights[1].title, "Filesort");
    }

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

    fn simple_event(id: u64, operation: &str) -> Event {
        Event {
            id,
            timestamp_ms: 1_794_147_600_123,
            operation: operation.into(),
            database: None,
            table: None,
            sql: "SELECT 1".into(),
            parameters: vec![],
            outcome: "Success".into(),
            duration_us: 1_000,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        }
    }

    #[test]
    fn operation_classification_matches_the_fixed_kind_set() {
        assert_eq!(classify_operation("table_page_cache hit"), "Cache");
        assert_eq!(classify_operation("explorer_pool_acquire"), "Connection");
        assert_eq!(classify_operation("list databases"), "Catalog");
        assert_eq!(classify_operation("describe table"), "Schema");
        assert_eq!(classify_operation("fetch table page"), "Browse");
        assert_eq!(classify_operation("update table cell"), "Edit");
        assert_eq!(classify_operation("export rows"), "Export");
        assert_eq!(classify_operation("autocomplete names"), "Autocomplete");
        assert_eq!(classify_operation("run query"), "Query");
        assert_eq!(classify_operation("op-14"), "Other");
        assert_eq!(OPERATION_KIND_LABELS.len(), 10);
    }

    #[test]
    fn fixed_kind_filter_preserves_raw_label_matching() {
        let mut m = Model::default();
        m.events = vec![
            simple_event(1, "run query"),
            simple_event(2, "fetch table page"),
            simple_event(3, "table_page_cache hit"),
        ];
        let ids = |m: &Model| m.filtered().iter().map(|e| e.id).collect::<Vec<_>>();
        m.filter.operation = Some("Query".into());
        assert_eq!(ids(&m), vec![1]);
        m.filter.operation = Some("run query".into());
        assert_eq!(ids(&m), vec![1]);
        m.filter.operation = Some("Browse".into());
        assert_eq!(ids(&m), vec![2]);
        m.filter.operation = Some("Cache".into());
        assert_eq!(ids(&m), vec![3]);
        m.filter.operation = Some("missing".into());
        assert!(ids(&m).is_empty());
    }

    #[test]
    fn outcome_and_cache_details_include_new_segments() {
        let x = Metrics {
            errors: 2,
            timeouts: 1,
            cache_hits: 4,
            cache_misses: 5,
            cache_evictions: 6,
            ..Default::default()
        };
        assert_eq!(outcomes_detail(&x), "2 failed · 1 timed out");
        assert_eq!(cache_detail(&x), "6 evictions");

        let x = Metrics {
            cancellations: 3,
            cache_bytes: Some(864),
            ..x
        };
        assert_eq!(outcomes_detail(&x), "2 failed · 1 timed out · 3 cancelled");
        assert_eq!(cache_detail(&x), "864 bytes · 6 evictions");
    }

    #[test]
    fn unchanged_snapshot_reimports_nothing_and_keeps_the_same_model() {
        use my_dbms_ffi::DiagnosticsEventOutcome as Outcome;

        fn imported_snapshot(ids: std::ops::Range<u64>) -> DiagnosticsSnapshotRecord {
            let mut snapshot = empty_snapshot();
            snapshot.events = ids
                .map(|id| DiagnosticsEventRecord {
                    sequence: id,
                    timestamp_ms: id * 1_000,
                    operation: "execute_query".into(),
                    database: Some(format!("tenant_{}", id % 3)),
                    table: Some("orders".into()),
                    sql: Some(format!("select {id} from orders")),
                    parameter_count: 0,
                    parameters: vec![],
                    outcome: Outcome::Success,
                    duration_us: id * 100,
                    rows: None,
                    columns: None,
                    bytes: None,
                    error_kind: None,
                    cache_state: None,
                    explorer_reused: None,
                })
                .collect();
            snapshot
        }

        let mut m = Model::default();
        m.start();
        m.visible = true;
        let generation = m.generation;
        m.apply(generation, imported_snapshot(1..6));

        let events_before = m.events.clone();
        let metrics_before = m.metrics.clone();
        let revision_before = m.data_revision;
        assert_eq!(events_before.len(), 5);

        // Sentinels detect cache rewrites and an unnecessary prune pass.
        let first_id = events_before[0].id;
        m.cache.get_mut(&first_id).unwrap().sql_one_line = "SENTINEL".into();
        m.cache.insert(
            u64::MAX,
            Cached {
                sql_one_line: "STALE".into(),
                ..Default::default()
            },
        );

        m.apply(generation, imported_snapshot(1..6));

        assert_eq!(
            m.events, events_before,
            "an unchanged snapshot must leave the event list identical"
        );
        assert_eq!(m.metrics, metrics_before);
        assert_eq!(m.data_revision, revision_before);
        assert_eq!(
            m.cache[&first_id].sql_one_line, "SENTINEL",
            "a retained id must not be converted or reinserted into the cache"
        );
        assert!(
            m.cache.contains_key(&u64::MAX),
            "prune_cache must be skipped when no event was evicted"
        );
        assert_eq!(m.cache.len(), events_before.len() + 1);
    }

    #[test]
    fn filtered_memo_reuses_indices_until_the_key_changes() {
        let mut m = Model::default();
        m.events = vec![
            simple_event(1, "b"),
            simple_event(2, "a"),
            simple_event(3, "c"),
        ];
        m.filter.text = "A".into();
        assert_eq!(
            m.filtered().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(m.filtered_memo.borrow().indices, vec![1]);
        m.filtered();
        assert_eq!(m.filtered_memo.borrow().indices, vec![1]);

        m.filter.text.clear();
        assert_eq!(
            m.filtered().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(m.filtered_memo.borrow().indices.len(), 3);

        m.bump();
        assert!(m.filtered_memo.borrow().key.is_none());
    }

    #[test]
    fn derived_accessors_cache_by_generation_snapshot_and_filter() {
        let mut m = Model::default();
        m.events = vec![
            simple_event(1, "z"),
            simple_event(2, "a"),
            simple_event(3, "a"),
        ];
        assert_eq!(m.operations(), vec!["a", "z"]);
        assert!(!m.any_event_has_parameters());
        assert!(m.derived_memo.borrow().valid);

        m.filter.operation = Some("missing".into());
        assert_eq!(m.operations(), vec!["a", "z", "missing"]);
        m.filter.operation = None;

        m.bump();
        assert!(!m.derived_memo.borrow().valid);
        assert_eq!(m.operations(), vec!["a", "z"]);

        m.events[0].parameters.push("secret".into());
        m.bump();
        assert!(m.any_event_has_parameters());
    }

    #[test]
    fn metric_cards_and_event_time_follow_their_inputs() {
        let mut m = Model::default();
        let first = m.metric_cards();
        assert_eq!(first.len(), 8);
        assert_eq!(first[0].value, "0");
        assert_eq!(first[0].sub, "0 lifetime SQL statements");
        assert_eq!(m.metric_cards(), first);

        m.metrics.event_count = 7;
        let second = m.metric_cards();
        assert_eq!(second[0].value, "7");
        assert_ne!(second, first);

        let event = simple_event(42, "run query");
        let time = m.cached_event_time(&event);
        assert_eq!(time, format_event_time(event.timestamp_ms));
        assert_eq!(m.cached_event_time(&event), time);
        assert_eq!(m.event_time_cache.borrow().len(), 1);
        m.stop();
        assert!(m.event_time_cache.borrow().is_empty());
    }

    #[test]
    fn lazy_event_prompt_is_redacted_and_id_lookup_is_bounded() {
        let mut event = simple_event(9, "run query");
        event.parameters.push("supersecret123xyz".into());
        event.error = Some("Timeout".into());
        let prompt = event_ai_prompt(&event);
        assert!(prompt.starts_with("# Diagnostics event review\n"));
        assert!(prompt.contains("outcome: Success"));
        assert!(prompt.contains("error category: Timeout"));
        assert!(prompt.contains("values masked"));
        assert!(!prompt.contains("supersecret123xyz"));

        let mut m = Model::default();
        m.events.push(event);
        assert_eq!(event_ai_prompt_for_id(&m, 9), Some(prompt));
        assert!(event_ai_prompt_for_id(&m, 10).is_none());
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
