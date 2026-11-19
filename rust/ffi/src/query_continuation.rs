//! Bounded, process-lifetime continuation buffers for ad-hoc SQL results.
//!
//! A continuation decodes a bounded number of rows once, then serves later
//! pages from that immutable in-memory snapshot. It never re-executes or
//! rewrites the user's SQL, so non-deterministic statements keep their meaning.
//! Nothing here is durable or exposed through UniFFI.

use crate::{table_page_record, TablePageRecord};
use my_dbms_connectors::TablePage;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// Continuations untouched for this long are released by the next store sweep
/// (which runs on every start/fetch). No background timer or durable state.
pub const CONTINUATION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Defense in depth: cap live continuations even with many short-lived tabs.
const MAX_ENTRIES: usize = 8;

struct BufferedQuery {
    page: TablePage,
    display_page_size: u32,
    connection_ms: u64,
    pool_reused: bool,
    last_accessed: Instant,
}

/// Shared owner of all live SQL continuations. Held by `ExplorerEngine`; the
/// Rune console holds lightweight [`QueryContinuationGuard`] clones.
pub struct QueryContinuationStore {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, BufferedQuery>>,
}

impl Default for QueryContinuationStore {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryContinuationStore {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Buffer `page` and return `(guard_id, first_display_page)`. `guard_id` is
    /// `None` when the whole result already fits on the first page.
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
            let oldest = entries
                .iter()
                .min_by_key(|(_, value)| value.last_accessed)
                .map(|(id, _)| *id);
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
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
            },
        );
        (Some(id), first)
    }

    /// Return the accumulated snapshot through the next page boundary.
    /// `loaded_rows` is the number of rows already displayed by the console.
    pub fn fetch_more(&self, id: u64, loaded_rows: u64) -> Option<TablePageRecord> {
        self.sweep(Instant::now(), CONTINUATION_IDLE_TIMEOUT);
        let mut entries = self.entries.lock().unwrap();
        let entry = entries.get_mut(&id)?;
        entry.last_accessed = Instant::now();
        let total = entry.page.rows.len();
        let start = (loaded_rows as usize).min(total);
        let end = start
            .saturating_add(entry.display_page_size as usize)
            .min(total);
        Some(page_record(
            &entry.page,
            end,
            entry.display_page_size,
            end < total,
            entry.connection_ms,
            entry.pool_reused,
        ))
    }

    pub fn release(&self, id: u64) {
        self.entries.lock().unwrap().remove(&id);
    }

    /// Create a guard for an externally tracked continuation id. Rust-only;
    /// embedders with their own page source use this to carry the lifetime
    /// signal without depending on the connector types.
    pub fn guard(self: &Arc<Self>, id: u64) -> QueryContinuationGuard {
        QueryContinuationGuard::new(self.clone(), id)
    }

    /// Drop entries untouched for `timeout`. Public so tests can use a short
    /// timeout without sleeping.
    pub fn sweep(&self, now: Instant, timeout: Duration) {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, value| now.saturating_duration_since(value.last_accessed) < timeout);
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
        Self {
            lease: Arc::new(Lease { store, id }),
        }
    }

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
                .map(|n| vec![TableCellValue::SignedInteger(n as i64)])
                .collect(),
            columns,
            offset: 0,
            page_size: rows as u32,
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
