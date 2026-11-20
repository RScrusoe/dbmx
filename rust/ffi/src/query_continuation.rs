//! Bounded, process-lifetime continuation buffers for ad-hoc SQL results.
//!
//! A continuation decodes a bounded number of rows once, then serves later
//! pages from that immutable in-memory snapshot. It never re-executes or
//! rewrites the user's SQL, so non-deterministic statements keep their meaning.
//! Nothing here is durable or exposed through `UniFFI`.

use crate::{table_page_record, TablePageRecord};
use my_dbms_connectors::TablePage;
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
/// Defense in depth: cap live continuations even with many short-lived tabs.
const MAX_ENTRIES: usize = 8;
/// Bounded memory of recently released ids so a stale request can be told apart
/// from an id that never existed.
const EXPIRED_TOMBSTONES: usize = 32;

struct BufferedQuery {
    page: TablePage,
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
    expired: Mutex<VecDeque<u64>>,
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

    fn remember_expired(&self, id: u64) {
        let mut expired = self.expired.lock().unwrap();
        if expired.len() == EXPIRED_TOMBSTONES {
            expired.pop_front();
        }
        if !expired.contains(&id) {
            expired.push_back(id);
        }
    }

    fn retain_guard(&self, id: u64) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(&id) {
            entry.guard_count += 1;
        }
    }

    /// Buffer `page` and return `(guard_id, first_display_page)`. `guard_id` is
    /// `None` when the whole result already fits on the first page.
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
            return (None, first);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut entries = self.entries.lock().unwrap();
        if entries.len() >= MAX_ENTRIES {
            // Prefer a buffer no tab holds a guard for. Only when every slot is
            // live do we break the hard cap and sacrifice the oldest guard.
            let victim = entries
                .iter()
                .filter(|(_, value)| value.guard_count == 0)
                .min_by_key(|(_, value)| value.last_accessed)
                .map(|(id, _)| *id)
                .or_else(|| {
                    entries
                        .iter()
                        .min_by_key(|(_, value)| value.last_accessed)
                        .map(|(id, _)| *id)
                });
            if let Some(victim) = victim {
                entries.remove(&victim);
                self.remember_expired(victim);
            }
        }
        entries.insert(
            id,
            BufferedQuery {
                page,
                display_page_size,
                connection_ms,
                pool_reused,
                last_accessed: Instant::now(),
                guard_count: 0,
            },
        );
        (Some(id), first)
    }

    /// Return the accumulated snapshot through the next page boundary, with a
    /// typed reason when no page is available. `loaded_rows` is the number of
    /// rows already displayed by the console.
    ///
    /// # Panics
    /// Panics if the internal continuation-lock mutex is poisoned.
    pub fn fetch_more_detailed(&self, id: u64, loaded_rows: u64) -> ContinuationFetchOutcome {
        self.sweep(Instant::now(), CONTINUATION_IDLE_TIMEOUT);
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&id) else {
            let expired = self.expired.lock().unwrap().contains(&id);
            return if expired {
                ContinuationFetchOutcome::Expired
            } else {
                ContinuationFetchOutcome::Unknown
            };
        };
        entry.last_accessed = Instant::now();
        let total = entry.page.rows.len();
        let start = usize::try_from(loaded_rows)
            .unwrap_or(usize::MAX)
            .min(total);
        let end = start
            .saturating_add(entry.display_page_size as usize)
            .min(total);
        // Copy only the needed prefix while the lock is held, then release it
        // before building the FFI record so other continuations are not blocked
        // during column-chunk conversion.
        let prefix = TablePage {
            columns: entry.page.columns.clone(),
            rows: entry.page.rows[..end].to_vec(),
            offset: end as u64,
            page_size: entry.display_page_size,
            has_more: end < total,
            metrics: entry.page.metrics,
            effective_sort: entry.page.effective_sort.clone(),
        };
        let display_page_size = entry.display_page_size;
        let connection_ms = entry.connection_ms;
        let pool_reused = entry.pool_reused;
        drop(entries);
        ContinuationFetchOutcome::Page(page_record(
            &prefix,
            end,
            display_page_size,
            end < total,
            connection_ms,
            pool_reused,
        ))
    }

    /// Compatibility wrapper for the existing `Option`-based FFI call site.
    pub fn fetch_more(&self, id: u64, loaded_rows: u64) -> Option<TablePageRecord> {
        match self.fetch_more_detailed(id, loaded_rows) {
            ContinuationFetchOutcome::Page(page) => Some(page),
            ContinuationFetchOutcome::Expired | ContinuationFetchOutcome::Unknown => None,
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
            self.remember_expired(id);
        }
    }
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
