//! Bounded per-tab retention of decoded browse pages.
//!
//! Switching tabs must not pay an FFI page transfer and a full decode when the
//! page it returns to is unchanged. Each entry keeps the decoded [`GridState`]
//! plus the identity of the request that produced it, and the table's data
//! revision. A restore is only valid when the identity and the revision both
//! still match; every new page request bumps the revision, so an in-flight or
//! completed refresh can never be shadowed by a stale retained page.

use crate::grid::GridState;
use my_dbms_ffi::{PrimaryKeyValueInput, TableBrowseInput, TableSortInput};
use std::collections::HashMap;
use std::time::Duration;

/// Same bound as the UI sessions they restore: a common session moves among
/// roughly 5-10 tables, and each retained page is one bounded page of rows.
pub const MAX_RETAINED_PAGES: usize = crate::browse::MAX_UI_SESSIONS;

/// One tab's decoded browse page and the identity of the request behind it.
pub struct RetainedBrowsePage {
    pub grid: GridState,
    /// `grid_table_key` of the page, without the tab prefix.
    pub table_key: String,
    /// The request inputs that produced the page.
    pub input: TableBrowseInput,
    pub secondary_sorts: Vec<TableSortInput>,
    /// Continuation cursor handed out with the page, if any.
    pub keyset_cursor: Option<Vec<PrimaryKeyValueInput>>,
    pub has_more: bool,
    pub status: String,
    pub retained_data_error: Option<String>,
    pub page_loaded_at: Option<Duration>,
    /// Data revision the page was installed at.
    pub data_revision: u64,
}

impl RetainedBrowsePage {
    fn matches(
        &self,
        table_key: &str,
        input: &TableBrowseInput,
        secondary_sorts: &[TableSortInput],
        keyset_cursor: Option<&[PrimaryKeyValueInput]>,
        data_revision: u64,
    ) -> bool {
        self.table_key == table_key
            && self.input == *input
            && self.secondary_sorts == secondary_sorts
            && self.keyset_cursor.as_deref() == keyset_cursor
            && self.data_revision == data_revision
    }
}

/// LRU of retained pages plus the per-table revisions that invalidate them.
/// A revision advances when a page request starts for that table, so a page
/// retained before the request can never be restored after it.
#[derive(Default)]
pub struct RetainedBrowsePages {
    items: HashMap<String, RetainedBrowsePage>,
    order: Vec<String>,
    revisions: HashMap<String, u64>,
}

impl RetainedBrowsePages {
    pub fn insert(&mut self, key: String, page: RetainedBrowsePage) {
        if let Some(index) = self.order.iter().position(|item| item == &key) {
            self.order.remove(index);
        }
        self.order.push(key.clone());
        self.items.insert(key, page);
        while self.order.len() > MAX_RETAINED_PAGES {
            if let Some(oldest) = self.order.first().cloned() {
                self.order.remove(0);
                self.items.remove(&oldest);
            }
        }
    }

    /// Remove and return the page for `key` only when it still describes the
    /// given request. A mismatched entry is dropped too: the revision or the
    /// inputs moved on, and the same tab can only revisit them by refetching.
    pub fn take_if_matches(
        &mut self,
        key: &str,
        table_key: &str,
        input: &TableBrowseInput,
        secondary_sorts: &[TableSortInput],
        keyset_cursor: Option<&[PrimaryKeyValueInput]>,
        data_revision: u64,
    ) -> Option<RetainedBrowsePage> {
        let matches = self.items.get(key).is_some_and(|page| {
            page.matches(
                table_key,
                input,
                secondary_sorts,
                keyset_cursor,
                data_revision,
            )
        });
        let page = self.items.remove(key);
        if let Some(index) = self.order.iter().position(|item| item == key) {
            self.order.remove(index);
        }
        page.filter(|_| matches)
    }

    pub fn remove(&mut self, key: &str) {
        if let Some(index) = self.order.iter().position(|item| item == key) {
            self.order.remove(index);
        }
        self.items.remove(key);
    }

    /// Current data revision for one table. Absent means zero: nothing has
    /// requested a page for it in this process yet.
    pub fn revision(&self, table_key: &str) -> u64 {
        self.revisions.get(table_key).copied().unwrap_or(0)
    }

    /// Invalidate every page retained for a table whose data is about to be
    /// requested again.
    pub fn note_request(&mut self, table_key: &str) {
        let revision = self.revisions.entry(table_key.to_owned()).or_insert(0);
        *revision = revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::BrowsePageSize;

    fn input(offset: u64) -> TableBrowseInput {
        TableBrowseInput {
            offset,
            page_size: BrowsePageSize::TwentyFive,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    fn page(table_key: &str, offset: u64, revision: u64) -> RetainedBrowsePage {
        RetainedBrowsePage {
            grid: GridState::default(),
            table_key: table_key.into(),
            input: input(offset),
            secondary_sorts: Vec::new(),
            keyset_cursor: None,
            has_more: false,
            status: "Rows 1–2 loaded".into(),
            retained_data_error: None,
            page_loaded_at: None,
            data_revision: revision,
        }
    }

    #[test]
    fn a_page_is_restored_only_for_its_exact_request_and_revision() {
        let mut pages = RetainedBrowsePages::default();
        pages.insert("tab:t".into(), page("t", 0, 0));
        assert!(pages
            .take_if_matches("tab:t", "t", &input(25), &[], None, 0)
            .is_none());
        assert_eq!(pages.len(), 0, "a mismatched entry is dropped");

        pages.insert("tab:t".into(), page("t", 0, 3));
        assert!(pages
            .take_if_matches("tab:t", "t", &input(0), &[], None, 4)
            .is_none());
        pages.insert("tab:t".into(), page("t", 0, 3));
        let restored = pages
            .take_if_matches("tab:t", "t", &input(0), &[], None, 3)
            .expect("matching identity and revision restore");
        assert_eq!(restored.table_key, "t");
    }

    #[test]
    fn a_new_request_invalidates_the_retained_page() {
        let mut pages = RetainedBrowsePages::default();
        pages.insert("tab:t".into(), page("t", 0, pages.revision("t")));
        pages.note_request("t");
        let revision = pages.revision("t");
        assert!(pages
            .take_if_matches("tab:t", "t", &input(0), &[], None, revision)
            .is_none());
    }

    #[test]
    fn retention_is_bounded_like_the_ui_sessions_it_restores() {
        let mut pages = RetainedBrowsePages::default();
        for index in 0..MAX_RETAINED_PAGES + 3 {
            pages.insert(format!("tab:{index}"), page("t", 0, 0));
        }
        assert_eq!(pages.len(), MAX_RETAINED_PAGES);
        assert!(pages
            .take_if_matches("tab:0", "t", &input(0), &[], None, 0)
            .is_none());
    }
}
