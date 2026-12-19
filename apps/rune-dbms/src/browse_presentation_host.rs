//! Bounded presentation state for Browse pages. Raw diff preparation is done
//! on the page worker; this host retains only the latest baseline per tab/table.
use crate::snapshot_diff::{DiffBaseline, DiffPage, SnapshotDiff};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

const MAX_BASELINES: usize = 10;

#[derive(Default)]
pub struct BrowsePresentationHost {
    baselines: HashMap<String, DiffBaseline>,
    order: VecDeque<String>,
}

impl BrowsePresentationHost {
    pub fn comparison_baseline(&mut self, key: &str) -> Option<Arc<DiffPage>> {
        let baseline = self
            .baselines
            .get(key)
            .and_then(DiffBaseline::comparison_baseline);
        if baseline.is_some() {
            self.touch(key);
        }
        baseline
    }

    pub fn install_prepared(
        &mut self,
        key: String,
        page: Arc<DiffPage>,
        compared_to: Option<Arc<DiffPage>>,
        visible: Option<Arc<SnapshotDiff>>,
    ) -> Option<Arc<SnapshotDiff>> {
        self.touch(&key);
        let result =
            self.baselines
                .entry(key)
                .or_default()
                .install_prepared(page, compared_to, visible);
        self.evict_oldest();
        result
    }

    fn touch(&mut self, key: &str) {
        self.order.retain(|item| item != key);
        self.order.push_back(key.to_owned());
    }

    fn evict_oldest(&mut self) {
        while self.order.len() > MAX_BASELINES {
            if let Some(oldest) = self.order.pop_front() {
                self.baselines.remove(&oldest);
            }
        }
    }

    pub fn controls_changed(&mut self, key: &str) {
        if let Some(baseline) = self.baselines.get_mut(key) {
            baseline.controls_changed();
        }
    }

    pub fn forget_baseline(&mut self, key: &str) {
        self.baselines.remove(key);
        self.order.retain(|item| item != key);
    }

    pub fn reset_tab(&mut self, tab_id: &str) {
        let prefix = format!("{tab_id}:");
        self.baselines.retain(|key, _| !key.starts_with(&prefix));
        self.order.retain(|key| !key.starts_with(&prefix));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{
        BrowsePageSize, ColumnChunk, ColumnKind, TableBrowseInput, TableColumnRecord,
        TablePageRecord,
    };

    fn page(context: &str) -> Arc<DiffPage> {
        Arc::new(
            DiffPage::from_record(
                context,
                TableBrowseInput {
                    offset: 0,
                    page_size: BrowsePageSize::TwentyFive,
                    sort: None,
                    filters: vec![],
                    default_sort: None,
                },
                vec![],
                &[],
                &TablePageRecord {
                    columns: Some(vec![TableColumnRecord {
                        name: "id".into(),
                        data_type: "BIGINT".into(),
                        nullable: false,
                        column_key: "PRI".into(),
                        is_auto_increment: false,
                    }]),
                    column_chunks: vec![ColumnChunk {
                        kind: ColumnKind::SignedInteger,
                        null_bitmap: Vec::new(),
                        int64_values: Vec::new(),
                        float64_values: Vec::new(),
                        string_values: Vec::new(),
                        binary_values: Vec::new(),
                        truncated_bitmap: Vec::new(),
                    }],
                    offset: 0,
                    page_size: 25,
                    has_more: false,
                    connection_acquire_ms: 0,
                    metadata_ms: 0,
                    query_decode_ms: 0,
                    pool_reused: false,
                    row_count: 0,
                    column_count: 1,
                    schema_generation: 1,
                    effective_sort: None,
                },
            )
            .expect("synthetic page is valid"),
        )
    }

    fn install(host: &mut BrowsePresentationHost, key: &str) {
        host.install_prepared(key.to_owned(), page(key), None, None);
    }

    #[test]
    fn baselines_bounded_to_ten_lru_touch_and_reset_tab_isolate() {
        let mut host = BrowsePresentationHost::default();

        for index in 0..10 {
            install(&mut host, &format!("k{index}"));
        }
        install(&mut host, "k10");
        assert_eq!(host.baselines.len(), 10);
        assert_eq!(host.order.len(), 10);
        assert!(!host.baselines.contains_key("k0"), "oldest must be evicted");

        // k1 is now the oldest. Reading its baseline promotes it, so the next
        // install evicts k2 instead of the just-touched k1.
        assert!(host.comparison_baseline("k1").is_some());
        install(&mut host, "k11");
        assert_eq!(host.baselines.len(), 10);
        assert!(
            host.baselines.contains_key("k1"),
            "comparison_baseline must promote the touched key to most-recent"
        );
        assert!(!host.baselines.contains_key("k2"));

        let mut scoped = BrowsePresentationHost::default();
        for key in ["tabA:p:d:t1", "tabA:p:d:t2", "tabAB:p:d:t1", "tabB:p:d:t1"] {
            install(&mut scoped, key);
        }
        scoped.reset_tab("tabA");
        assert!(!scoped.baselines.contains_key("tabA:p:d:t1"));
        assert!(!scoped.baselines.contains_key("tabA:p:d:t2"));
        assert!(
            scoped.baselines.contains_key("tabAB:p:d:t1"),
            "reset_tab must match the full 'tabA:' prefix, not a partial id"
        );
        assert!(scoped.baselines.contains_key("tabB:p:d:t1"));
        assert!(
            !scoped.order.iter().any(|key| key.starts_with("tabA:")),
            "eviction order must be pruned alongside the baselines"
        );
        assert!(scoped.order.iter().any(|key| key.starts_with("tabB:")));
        assert!(scoped.comparison_baseline("tabB:p:d:t1").is_some());
        assert!(scoped.comparison_baseline("tabA:p:d:t1").is_none());
    }
}
