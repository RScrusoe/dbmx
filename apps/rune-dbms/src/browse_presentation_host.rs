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

    pub fn reset_tab(&mut self, tab_id: &str) {
        let prefix = format!("{tab_id}:");
        self.baselines.retain(|key, _| !key.starts_with(&prefix));
        self.order.retain(|key| !key.starts_with(&prefix));
    }
}
