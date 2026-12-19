//! Bounded, process-lifetime continuation buffers for ad-hoc SQL results.
//!
//! A continuation decodes a bounded number of rows once, then serves later
//! pages from that immutable in-memory snapshot. It never re-executes or
//! rewrites the user's SQL, so non-deterministic statements keep their meaning.
//! Nothing here is durable or exposed through `UniFFI`.

use crate::{table_page_record, TablePageRecord};
use my_dbms_connectors::{TableCellValue, TablePage};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// Continuations untouched for this long are released by the next store sweep
/// (which runs on every start/fetch). Guarded entries are never swept: a live
/// tab guard means paging can still be requested. No timer or durable state.
pub const CONTINUATION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Byte ceiling for all live SQL continuations, aligned with the 128 MiB
/// process-lifetime table-session budget in the engine.
pub const CONTINUATION_BUDGET_BYTES: usize = 128 * 1024 * 1024;
/// Defense in depth: cap live continuations even with many short-lived tabs.
const MAX_ENTRIES: usize = 8;
/// Bounded memory of recently released ids so a stale request can be told apart
/// from an id that never existed.
const EXPIRED_TOMBSTONES: usize = 32;

struct BufferedQuery {
    /// Immutable snapshot shared with an in-flight page build. Cloning this
    /// under the store lock is O(1); row copying happens after the lock drops.
    page: Arc<TablePage>,
    bytes: usize,
    display_page_size: u32,
    connection_ms: u64,
    pool_reused: bool,
    last_accessed: Instant,
    /// Number of live `QueryContinuationGuard` handles. A guarded entry is
    /// neither idle-swept nor the preferred eviction victim.
    guard_count: usize,
}

/// Shared owner of all live SQL continuations. Held by `ExplorerEngine`; the
/// Rune console holds lightweight [`QueryContinuationGuard`] clones.
pub struct QueryContinuationStore {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, BufferedQuery>>,
    /// `(id, was_live)` tombstones: a sacrificed live tab is told to re-run,
    /// an idle-expired one is merely reported as expired.
    expired: Mutex<VecDeque<(u64, bool)>>,
}

impl Default for QueryContinuationStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a page request did not return a page. Rust-only; a caller that can show
/// UI should prompt for a rerun on `Expired` instead of silently stopping.
#[derive(Debug, PartialEq)]
pub enum ContinuationFetchOutcome {
    Page(TablePageRecord),
    /// The buffer was released by the idle sweep or capacity eviction.
    Expired,
    /// No continuation with this id was ever registered here.
    Unknown,
    /// A live tab's buffer was sacrificed to stay inside the byte/count budget.
    /// The app should show an explicit "re-run to continue" prompt.
    RerunRequired,
}

/// Typed result of buffering a freshly executed statement. `start()` keeps the
/// legacy tuple shape for the FFI call site; new callers should use
/// `start_detailed()` so a sacrificed live tab can be surfaced to the user.
#[derive(Debug, PartialEq)]
pub enum ContinuationStartOutcome {
    /// The result was buffered; `id` is the page-request handle.
    Buffered { id: u64, page: TablePageRecord },
    /// Everything fit on the first page; no continuation was created.
    SinglePage { page: TablePageRecord },
    /// Buffered, but one live tab had to be evicted to honor the budget.
    /// The app must prompt that tab to re-run instead of showing a cryptic
    /// expiry on its next "Load more".
    EvictedLiveTab {
        id: u64,
        page: TablePageRecord,
        evicted_id: u64,
    },
}

impl QueryContinuationStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            entries: Mutex::new(HashMap::new()),
            expired: Mutex::new(VecDeque::new()),
        }
    }

    fn remember_expired(&self, id: u64, was_live: bool) {
        let mut expired = self.expired.lock().unwrap();
        if expired.len() == EXPIRED_TOMBSTONES {
            expired.pop_front();
        }
        if !expired.iter().any(|(expired_id, _)| *expired_id == id) {
            expired.push_back((id, was_live));
        }
    }

    fn expired_reason(&self, id: u64) -> Option<bool> {
        self.expired
            .lock()
            .unwrap()
            .iter()
            .find(|(expired_id, _)| *expired_id == id)
            .map(|(_, was_live)| *was_live)
    }

    fn retain_guard(&self, id: u64) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(&id) {
            entry.guard_count += 1;
        }
    }

    /// Buffer `page` and return `(guard_id, first_display_page)`. `guard_id` is
    /// `None` when the whole result already fits on the first page. Kept for
    /// the existing FFI call site; see [`Self::start_detailed`] for the typed
    /// outcome that surfaces a sacrificed live tab.
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn start(
        &self,
        page: TablePage,
        display_page_size: u32,
        connection_ms: u64,
        pool_reused: bool,
    ) -> (Option<u64>, TablePageRecord) {
        match self.start_detailed(page, display_page_size, connection_ms, pool_reused) {
            ContinuationStartOutcome::Buffered { id, page }
            | ContinuationStartOutcome::EvictedLiveTab { id, page, .. } => (Some(id), page),
            ContinuationStartOutcome::SinglePage { page } => (None, page),
        }
    }

    /// Buffer `page` under both the entry-count cap and the byte budget. An
    /// unguarded LRU buffer is always evicted first; only when every slot is
    /// live (or the budget cannot otherwise be met) is a guarded buffer
    /// sacrificed, and that is reported as [`ContinuationStartOutcome::EvictedLiveTab`].
    ///
    /// `budget` is a parameter so tests can exercise byte pressure without
    /// transferring 128 MiB; production always passes [`CONTINUATION_BUDGET_BYTES`].
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn start_detailed_with_budget(
        &self,
        page: TablePage,
        display_page_size: u32,
        connection_ms: u64,
        pool_reused: bool,
        budget: usize,
    ) -> ContinuationStartOutcome {
        self.sweep(Instant::now(), CONTINUATION_IDLE_TIMEOUT);
        let total = page.rows.len();
        let first_end = (display_page_size as usize).min(total);
        let first = page_record(
            &page,
            first_end,
            display_page_size,
            total > first_end,
            connection_ms,
            pool_reused,
        );
        if total <= first_end {
            return ContinuationStartOutcome::SinglePage { page: first };
        }

        let bytes = estimate_page_bytes(&page);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut evicted_live: Option<u64> = None;
        let mut entries = self.entries.lock().unwrap();
        loop {
            let used: usize = entries.values().map(|entry| entry.bytes).sum();
            if entries.len() < MAX_ENTRIES && used.saturating_add(bytes) <= budget {
                break;
            }
            let unguarded = entries
                .iter()
                .filter(|(_, value)| value.guard_count == 0)
                .min_by_key(|(_, value)| value.last_accessed)
                .map(|(id, _)| *id);
            let Some(victim) = unguarded.or_else(|| {
                entries
                    .iter()
                    .min_by_key(|(_, value)| value.last_accessed)
                    .map(|(id, _)| *id)
            }) else {
                break;
            };
            let was_live = entries
                .get(&victim)
                .is_some_and(|entry| entry.guard_count > 0);
            if was_live {
                evicted_live = Some(victim);
            }
            entries.remove(&victim);
            self.remember_expired(victim, was_live);
        }
        entries.insert(
            id,
            BufferedQuery {
                page: Arc::new(page),
                bytes,
                display_page_size,
                connection_ms,
                pool_reused,
                last_accessed: Instant::now(),
                guard_count: 0,
            },
        );
        match evicted_live {
            Some(evicted_id) => ContinuationStartOutcome::EvictedLiveTab {
                id,
                page: first,
                evicted_id,
            },
            None => ContinuationStartOutcome::Buffered { id, page: first },
        }
    }

    /// Production entry point; see [`Self::start_detailed_with_budget`].
    pub fn start_detailed(
        &self,
        page: TablePage,
        display_page_size: u32,
        connection_ms: u64,
        pool_reused: bool,
    ) -> ContinuationStartOutcome {
        self.start_detailed_with_budget(
            page,
            display_page_size,
            connection_ms,
            pool_reused,
            CONTINUATION_BUDGET_BYTES,
        )
    }

    /// Return the accumulated snapshot through the next page boundary, with a
    /// typed reason when no page is available. `loaded_rows` is the number of
    /// rows already displayed by the console.
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn fetch_more_detailed(&self, id: u64, loaded_rows: u64) -> ContinuationFetchOutcome {
        let Some(snapshot) = self.snapshot(id, loaded_rows) else {
            return match self.expired_reason(id) {
                Some(true) => ContinuationFetchOutcome::RerunRequired,
                Some(false) => ContinuationFetchOutcome::Expired,
                None => ContinuationFetchOutcome::Unknown,
            };
        };
        // No store lock is held here: the up-to-5000-row prefix copy and column
        // chunk conversion may take milliseconds and must not serialize tabs.
        ContinuationFetchOutcome::Page(page_record(
            &snapshot.page,
            snapshot.end,
            snapshot.display_page_size,
            snapshot.end < snapshot.total,
            snapshot.connection_ms,
            snapshot.pool_reused,
        ))
    }

    /// Take only an O(1) Arc clone and a few scalars under the store lock. The
    /// returned snapshot owns an immutable page; all row copying happens later.
    fn snapshot(&self, id: u64, loaded_rows: u64) -> Option<PageSnapshot> {
        self.sweep(Instant::now(), CONTINUATION_IDLE_TIMEOUT);
        let mut entries = self.entries.lock().unwrap();
        let entry = entries.get_mut(&id)?;
        entry.last_accessed = Instant::now();
        let total = entry.page.rows.len();
        let start = usize::try_from(loaded_rows)
            .unwrap_or(usize::MAX)
            .min(total);
        Some(PageSnapshot {
            page: Arc::clone(&entry.page),
            end: start
                .saturating_add(entry.display_page_size as usize)
                .min(total),
            total,
            display_page_size: entry.display_page_size,
            connection_ms: entry.connection_ms,
            pool_reused: entry.pool_reused,
        })
    }

    /// Compatibility wrapper for the existing `Option`-based FFI call site.
    pub fn fetch_more(&self, id: u64, loaded_rows: u64) -> Option<TablePageRecord> {
        match self.fetch_more_detailed(id, loaded_rows) {
            ContinuationFetchOutcome::Page(page) => Some(page),
            ContinuationFetchOutcome::Expired
            | ContinuationFetchOutcome::Unknown
            | ContinuationFetchOutcome::RerunRequired => None,
        }
    }

    /// Drop one guard's claim. The buffer is released only when the last guard
    /// goes away, so a sibling clone cannot invalidate a live tab.
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn release(&self, id: u64) {
        let mut entries = self.entries.lock().unwrap();
        let remove = match entries.get_mut(&id) {
            Some(entry) => {
                entry.guard_count = entry.guard_count.saturating_sub(1);
                entry.guard_count == 0
            }
            None => false,
        };
        if remove {
            entries.remove(&id);
        }
    }

    /// Create a guard for an externally tracked continuation id. Rust-only;
    /// embedders with their own page source use this to carry the lifetime
    /// signal without depending on the connector types.
    pub fn guard(self: &Arc<Self>, id: u64) -> QueryContinuationGuard {
        QueryContinuationGuard::new(self.clone(), id)
    }

    /// Drop unguarded entries untouched for `timeout`. A live guard keeps its
    /// buffer alive no matter how long the tab has been idle. Public so tests
    /// can use a short timeout without sleeping.
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn sweep(&self, now: Instant, timeout: Duration) {
        let mut entries = self.entries.lock().unwrap();
        let stale: Vec<u64> = entries
            .iter()
            .filter(|(_, value)| {
                value.guard_count == 0
                    && now.saturating_duration_since(value.last_accessed) >= timeout
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            entries.remove(&id);
            self.remember_expired(id, false);
        }
    }
}

/// Everything needed to build a page record, captured without copying rows.
struct PageSnapshot {
    page: Arc<TablePage>,
    end: usize,
    total: usize,
    display_page_size: u32,
    connection_ms: u64,
    pool_reused: bool,
}

/// Conservative in-memory charge for one buffered page. Cell previews are
/// already bounded by the connector, so this stays proportional to the decoded
/// snapshot rather than to the unbounded server-side result.
fn estimate_page_bytes(page: &TablePage) -> usize {
    let mut bytes = 1_024usize;
    for column in &page.columns {
        bytes = bytes
            .saturating_add(column.name.len().saturating_add(32))
            .saturating_add(column.data_type.len().saturating_add(32))
            .saturating_add(column.column_key.len().saturating_add(32));
    }
    for row in &page.rows {
        bytes = bytes.saturating_add(32);
        for cell in row {
            bytes = bytes.saturating_add(match cell {
                TableCellValue::Null | TableCellValue::Boolean(_) => 16,
                TableCellValue::SignedInteger(_)
                | TableCellValue::UnsignedInteger(_)
                | TableCellValue::FloatingPoint(_) => 24,
                TableCellValue::Decimal(value)
                | TableCellValue::Text { value, .. }
                | TableCellValue::Date(value)
                | TableCellValue::DateTime(value)
                | TableCellValue::Time(value)
                | TableCellValue::Json { value, .. } => value.len().saturating_add(48),
                TableCellValue::Bytes { value, .. } => value.len().saturating_add(48),
            });
        }
    }
    bytes
}

fn page_record(
    source: &TablePage,
    end: usize,
    display_page_size: u32,
    has_more: bool,
    connection_ms: u64,
    pool_reused: bool,
) -> TablePageRecord {
    let rows = source.rows[..end].to_vec();
    table_page_record(
        TablePage {
            columns: source.columns.clone(),
            rows,
            offset: end as u64,
            page_size: display_page_size,
            has_more,
            metrics: source.metrics,
            effective_sort: source.effective_sort.clone(),
        },
        pool_reused,
        connection_ms,
    )
}

struct Lease {
    store: Arc<QueryContinuationStore>,
    id: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.store.release(self.id);
    }
}

/// Cloneable handle to one buffered result. The buffer lives until the last
/// clone drops (rerun, cancel, app/tab teardown) or the idle sweep releases it.
#[derive(Clone)]
pub struct QueryContinuationGuard {
    lease: Arc<Lease>,
}

impl std::fmt::Debug for QueryContinuationGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryContinuationGuard")
            .field("id", &self.lease.id)
            .finish()
    }
}

impl QueryContinuationGuard {
    pub fn new(store: Arc<QueryContinuationStore>, id: u64) -> Self {
        store.retain_guard(id);
        Self {
            lease: Arc::new(Lease { store, id }),
        }
    }

    #[must_use]
    pub fn id(&self) -> u64 {
        self.lease.id
    }
}

/// First page plus an optional continuation handle for later pages.
pub struct QueryContinuationStart {
    pub page: TablePageRecord,
    pub guard: Option<QueryContinuationGuard>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_connectors::{ColumnDescription, TableCellValue, TableLoadMetrics};

    fn buffered_page(rows: usize) -> TablePage {
        let columns = vec![ColumnDescription {
            name: "id".into(),
            data_type: "bigint".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }];
        TablePage {
            rows: (0..rows)
                .map(|n| {
                    vec![TableCellValue::SignedInteger(
                        i64::try_from(n).expect("test row index fits in i64"),
                    )]
                })
                .collect(),
            columns,
            offset: 0,
            page_size: u32::try_from(rows).expect("test row count fits in u32"),
            has_more: false,
            metrics: TableLoadMetrics::default(),
            effective_sort: None,
        }
    }

    #[test]
    fn start_pages_the_buffered_rows_and_reports_has_more() {
        let store = QueryContinuationStore::new();
        let (id, first) = store.start(buffered_page(5), 2, 0, false);
        let id = id.expect("five rows over a two-row page needs a continuation");
        assert_eq!(first.row_count, 2);
        assert!(first.has_more);

        let second = store.fetch_more(id, 2).expect("continuation is live");
        assert_eq!(second.row_count, 4);
        assert_eq!(second.offset, 4);
        assert!(second.has_more);

        let third = store.fetch_more(id, 4).expect("continuation is live");
        assert_eq!(third.row_count, 5);
        assert!(!third.has_more);
    }

    #[test]
    fn prefix_clone_matches_full_clone_then_truncate() {
        let page = buffered_page(5_000);
        let old_page_record = |source: &TablePage,
                               end: usize,
                               display_page_size: u32,
                               has_more: bool,
                               connection_ms: u64,
                               pool_reused: bool| {
            let mut rows = source.rows.clone();
            rows.truncate(end);
            table_page_record(
                TablePage {
                    columns: source.columns.clone(),
                    rows,
                    offset: end as u64,
                    page_size: display_page_size,
                    has_more,
                    metrics: source.metrics,
                    effective_sort: source.effective_sort.clone(),
                },
                pool_reused,
                connection_ms,
            )
        };
        for end in [0, 1, 2, 4_999, 5_000] {
            let has_more = end < 5_000;
            let via_prefix = page_record(&page, end, 25, has_more, 7, true);
            let via_full = old_page_record(&page, end, 25, has_more, 7, true);
            assert_eq!(via_prefix, via_full, "prefix clone must be byte-identical");
        }
    }

    #[test]
    fn a_result_that_fits_on_one_page_has_no_continuation() {
        let store = QueryContinuationStore::new();
        let (id, first) = store.start(buffered_page(2), 2, 0, false);
        assert!(id.is_none());
        assert_eq!(first.row_count, 2);
        assert!(!first.has_more);
    }

    #[test]
    fn dropping_the_last_guard_releases_the_continuation() {
        let store = Arc::new(QueryContinuationStore::new());
        let (id, _) = store.start(buffered_page(5), 2, 0, false);
        let id = id.unwrap();
        let guard = QueryContinuationGuard::new(store.clone(), id);
        let clone = guard.clone();
        drop(guard);
        assert!(store.fetch_more(id, 2).is_some(), "clone keeps it alive");
        drop(clone);
        assert!(store.fetch_more(id, 2).is_none());
    }

    #[test]
    fn idle_sweep_releases_stale_continuations() {
        let store = QueryContinuationStore::new();
        let (id, _) = store.start(buffered_page(5), 2, 0, false);
        let id = id.unwrap();
        let now = Instant::now();
        store.sweep(now + Duration::from_secs(301), CONTINUATION_IDLE_TIMEOUT);
        assert!(store.fetch_more(id, 2).is_none());
    }

    #[test]
    fn capacity_eviction_prefers_unguarded_entries_and_keeps_live_tabs() {
        let store = Arc::new(QueryContinuationStore::new());
        let mut ids = Vec::new();
        for _ in 0..MAX_ENTRIES {
            let (id, _) = store.start(buffered_page(5), 2, 0, false);
            ids.push(id.unwrap());
        }
        let guarded = *ids.last().unwrap();
        let guard = store.guard(guarded);
        let now = Instant::now();
        {
            let mut entries = store.entries.lock().unwrap();
            for (index, id) in ids.iter().enumerate() {
                entries.get_mut(id).unwrap().last_accessed = now
                    .checked_sub(Duration::from_secs((MAX_ENTRIES - index) as u64))
                    .expect("test timestamps stay within the Instant range");
            }
        }

        let (new_id, _) = store.start(buffered_page(5), 2, 0, false);
        let new_id = new_id.unwrap();
        assert!(
            store.fetch_more(guarded, 2).is_some(),
            "a live tab must keep paging after the cap is reached"
        );
        assert!(store.fetch_more(new_id, 2).is_some());
        assert!(
            ids[..MAX_ENTRIES - 1]
                .iter()
                .copied()
                .any(|id| store.fetch_more(id, 2).is_none()),
            "an unguarded entry should have been evicted"
        );
        drop(guard);
    }

    #[test]
    fn idle_sweep_keeps_entries_with_a_live_guard() {
        let store = Arc::new(QueryContinuationStore::new());
        let (id, _) = store.start(buffered_page(5), 2, 0, false);
        let id = id.unwrap();
        let guard = store.guard(id);

        let now = Instant::now();
        store.sweep(now + Duration::from_secs(301), CONTINUATION_IDLE_TIMEOUT);
        assert!(
            store.fetch_more(id, 2).is_some(),
            "an idle but still-guarded tab must not lose its page"
        );
        drop(guard);
        assert!(store.fetch_more(id, 2).is_none());
    }

    #[test]
    fn expired_and_unknown_page_requests_are_distinguishable() {
        let store = QueryContinuationStore::new();
        let (id, _) = store.start(buffered_page(5), 2, 0, false);
        let id = id.unwrap();
        store.sweep(
            Instant::now() + Duration::from_secs(301),
            CONTINUATION_IDLE_TIMEOUT,
        );
        assert_eq!(
            store.fetch_more_detailed(id, 2),
            ContinuationFetchOutcome::Expired
        );
        assert_eq!(
            store.fetch_more_detailed(id + 10_000, 2),
            ContinuationFetchOutcome::Unknown
        );
    }

    #[test]
    fn nine_live_guards_report_an_explicit_rerun_required_outcome() {
        let store = Arc::new(QueryContinuationStore::new());
        let mut guards = Vec::new();
        for _ in 0..MAX_ENTRIES {
            let (id, _) = store.start(buffered_page(5), 2, 0, false);
            guards.push(store.guard(id.unwrap()));
        }
        let outcome = store.start_detailed(buffered_page(5), 2, 0, false);
        let evicted_id = match &outcome {
            ContinuationStartOutcome::EvictedLiveTab { evicted_id, .. } => *evicted_id,
            other => panic!("expected a typed live-tab eviction, got {other:?}"),
        };
        assert!(guards.iter().any(|guard| guard.id() == evicted_id));
        assert_eq!(
            store.fetch_more_detailed(evicted_id, 2),
            ContinuationFetchOutcome::RerunRequired
        );
    }

    #[test]
    fn byte_budget_evicts_an_unguarded_entry_before_a_live_guard() {
        let per_page = estimate_page_bytes(&buffered_page(5));
        let budget = per_page.saturating_mul(2).saturating_add(16);
        let store = Arc::new(QueryContinuationStore::new());
        let (guarded_id, _) = store.start(buffered_page(5), 2, 0, false);
        let guarded_id = guarded_id.unwrap();
        let guard = store.guard(guarded_id);
        let (unguarded_id, _) = store.start(buffered_page(5), 2, 0, false);
        let unguarded_id = unguarded_id.unwrap();

        let outcome = store.start_detailed_with_budget(buffered_page(5), 2, 0, false, budget);
        assert!(
            matches!(outcome, ContinuationStartOutcome::Buffered { .. }),
            "an unguarded victim should keep this a normal start: {outcome:?}"
        );
        assert!(
            store.fetch_more(guarded_id, 2).is_some(),
            "live tab must survive byte-pressure eviction"
        );
        assert_eq!(
            store.fetch_more_detailed(unguarded_id, 2),
            ContinuationFetchOutcome::Expired
        );
        drop(guard);
    }

    #[test]
    fn snapshot_copies_only_the_arc_under_the_lock() {
        let store = Arc::new(QueryContinuationStore::new());
        let (id, _) = store.start(buffered_page(5_000), 25, 0, false);
        let id = id.unwrap();
        let stored = Arc::clone(&store.entries.lock().unwrap().get(&id).unwrap().page);
        let snapshot = store.snapshot(id, 0).expect("continuation is live");
        assert!(
            Arc::ptr_eq(&stored, &snapshot.page),
            "the lock section must not clone rows"
        );
        let built = page_record(
            &snapshot.page,
            snapshot.end,
            snapshot.display_page_size,
            snapshot.end < snapshot.total,
            snapshot.connection_ms,
            snapshot.pool_reused,
        );
        assert_eq!(built, store.fetch_more(id, 0).unwrap());
    }

    #[test]
    fn a_fetched_page_reuses_the_original_column_schema_and_page_size() {
        let store = QueryContinuationStore::new();
        let (id, first) = store.start(buffered_page(5), 2, 0, false);
        let id = id.unwrap();
        let more = store.fetch_more(id, 2).unwrap();
        assert_eq!(more.page_size, 2);
        assert_eq!(more.column_count, 1);
        assert_eq!(more.column_chunks.len(), 1);
        assert_eq!(first.schema_generation, more.schema_generation);
    }
}
