//! Estimate-first row-count footer, ported from the Swift browse footer.
//!
//! The host owns only bounded count state. Synchronous FFI work belongs in
//! [`spawn_count_worker`], never in a Rune render or callback on the UI thread.

use my_dbms_ffi::{
    BrowsePageSize, ExplorerEngine, TableBrowseInput, TableFilterInput, TableRowCountRecord,
};
use rune::{row, text, El, Tx};
use rune_kit::{Button, ButtonVariant, Kit};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const MAX_COUNT_CACHE: usize = 64;
const MAX_ID_LEN: usize = 256;
const PENDING_TEXT: &str = "of …";
pub(crate) const EXACT_HELP: &str =
    "Measure the exact rows these filters match. Large tables may take a few seconds.";

#[derive(Clone, Eq, PartialEq)]
pub struct CountContext {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    /// Stable tab/session identity used only to reject callbacks after a switch.
    pub session_id: String,
}

impl CountContext {
    pub fn valid(&self) -> bool {
        [
            &self.profile_id,
            &self.database,
            &self.table,
            &self.session_id,
        ]
        .iter()
        .all(|value| !value.is_empty() && value.len() <= MAX_ID_LEN)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CountValue {
    pub value: u64,
    pub is_exact: bool,
}

impl From<TableRowCountRecord> for CountValue {
    fn from(value: TableRowCountRecord) -> Self {
        Self {
            value: value.value,
            is_exact: value.is_exact,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct FilterKey {
    column: String,
    operator: my_dbms_ffi::TableFilterOperator,
    value: Option<String>,
    second_value: Option<String>,
}

impl Hash for FilterKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.column.hash(state);
        (self.operator as u8).hash(state);
        self.value.hash(state);
        self.second_value.hash(state);
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct CountKey {
    profile_id: String,
    database: String,
    table: String,
    filters: Vec<FilterKey>,
}

impl Hash for CountKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.profile_id.hash(state);
        self.database.hash(state);
        self.table.hash(state);
        self.filters.hash(state);
    }
}

impl CountKey {
    fn new(context: &CountContext, filters: &[TableFilterInput]) -> Self {
        Self {
            profile_id: context.profile_id.clone(),
            database: context.database.clone(),
            table: context.table.clone(),
            filters: filters
                .iter()
                .map(|filter| FilterKey {
                    column: filter.column.clone(),
                    operator: filter.operator,
                    value: filter.value.clone(),
                    second_value: filter.second_value.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RowCountState {
    #[default]
    Unavailable,
    Pending,
    Available(CountValue),
}

impl RowCountState {
    pub fn offers_exact_count(self) -> bool {
        matches!(
            self,
            Self::Available(CountValue {
                is_exact: false,
                ..
            })
        )
    }

    /// Once an exact count is shown the action becomes a bounded recount rather
    /// than disappearing, so the user can re-measure without a refresh.
    pub fn offers_recount(self) -> bool {
        matches!(self, Self::Available(CountValue { is_exact: true, .. }))
    }

    pub fn footer_text(self) -> Option<String> {
        match self {
            Self::Unavailable => None,
            Self::Pending => Some(PENDING_TEXT.to_owned()),
            Self::Available(count) if count.is_exact => Some(format!("of {}", exact(count.value))),
            // An estimate of zero contradicts a loaded page; report no total
            // rather than a confidently wrong "of ~0".
            Self::Available(CountValue { value: 0, .. }) => None,
            Self::Available(count) => Some(format!("of ~{}", abbreviated(count.value))),
        }
    }

    pub fn help_text(self) -> Option<String> {
        match self {
            Self::Unavailable => None,
            Self::Pending => Some("Counting the rows these filters match…".into()),
            Self::Available(count) if count.is_exact => Some(format!(
                "{} rows match the current filters.",
                exact(count.value)
            )),
            Self::Available(count) => Some(format!(
                "Approximately {} rows match the current filters. This is the server's estimate: use Get exact count to measure the matching set.",
                abbreviated(count.value)
            )),
        }
    }
}

fn exact(value: u64) -> String {
    grouped(value)
}

#[allow(clippy::manual_is_multiple_of)] // Keep compatibility with the app's Rust 1.85 floor.
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    result
}

pub(crate) fn abbreviated(value: u64) -> String {
    for (threshold, suffix) in [(1_000_000_000u64, "B"), (1_000_000, "M"), (1_000, "K")] {
        if value >= threshold {
            let scaled = value as f64 / threshold as f64;
            return if scaled < 10.0 {
                format!("{scaled:.1}{suffix}")
            } else {
                format!("{scaled:.0}{suffix}")
            };
        }
    }
    value.to_string()
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ContextToken {
    session_generation: u64,
    operation_generation: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum CountAction {
    Estimate,
    Exact,
}

/// Frozen count input. Its fields are private so consumers cannot accidentally
/// change a filter set after dispatch; only worker entrypoints inspect it.
pub struct WorkerRequest {
    context: CountContext,
    key: CountKey,
    filters: Vec<TableFilterInput>,
    token: ContextToken,
    action: CountAction,
    cancelled: Arc<AtomicBool>,
}

impl WorkerRequest {
    /// Packages a completion for an injected worker/test without exposing its
    /// typed table/filter key or raw identifiers.
    pub fn completion(self, result: Result<CountValue, CountFailure>) -> WorkerCompletion {
        WorkerCompletion {
            token: self.token,
            key: self.key,
            action: self.action,
            result,
        }
    }
}

pub trait CountApi: Send + Sync + 'static {
    fn estimate(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure>;
    fn exact(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure>;
}

/// API-owned input extracted from the immutable worker request.
pub struct WorkerRequestInput {
    profile_id: String,
    database: String,
    table: String,
    filters: Vec<TableFilterInput>,
}

#[derive(Clone, Copy)]
pub struct CountFailure;

pub struct FfiCountApi {
    engine: Arc<ExplorerEngine>,
}

impl FfiCountApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }

    fn count(&self, input: WorkerRequestInput, exact: bool) -> Result<CountValue, CountFailure> {
        let browse = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            sort: None,
            filters: input.filters,
            default_sort: None,
        };
        let result = if exact {
            self.engine
                .count_table_rows(input.profile_id, input.database, input.table, browse)
        } else {
            self.engine
                .estimate_table_rows(input.profile_id, input.database, input.table, browse)
        };
        result.map(Into::into).map_err(|_| CountFailure)
    }
}

impl CountApi for FfiCountApi {
    fn estimate(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure> {
        self.count(request, false)
    }
    fn exact(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure> {
        self.count(request, true)
    }
}

#[derive(Default)]
pub struct HostState {
    context: Option<CountContext>,
    filters: Vec<TableFilterInput>,
    key: Option<CountKey>,
    state: RowCountState,
    cache: HashMap<CountKey, CountValue>,
    order: VecDeque<CountKey>,
    session_generation: u64,
    operation_generation: u64,
    estimate_cancel: Option<Arc<AtomicBool>>,
    exact_cancel: Option<Arc<AtomicBool>>,
    exact_loading: bool,
}

impl HostState {
    pub fn state(&self) -> RowCountState {
        self.state
    }

    /// Test-only: install a resolved count so footer geometry can be exercised
    /// without a live engine round-trip.
    #[cfg(test)]
    pub fn seed_count_for_test(&mut self, value: CountValue) {
        self.state = RowCountState::Available(value);
    }
    pub fn is_resolving_exact_count(&self) -> bool {
        self.exact_loading
    }

    /// Rebinds the visible count context without starting count work. Hosts
    /// call this as soon as navigation or an applied filter changes so an old
    /// worker cannot update the newly selected Browse context while its page
    /// is still loading. A later successful page install calls `set_context`
    /// and starts an estimate only when no cached value exists.
    pub fn reconcile_context(
        &mut self,
        context: Option<CountContext>,
        filters: Vec<TableFilterInput>,
    ) {
        if context.as_ref().is_some_and(|value| !value.valid()) {
            if self.context.is_some() {
                self.invalidate();
            }
            return;
        }
        let key = context.as_ref().map(|value| CountKey::new(value, &filters));
        if context == self.context && key == self.key {
            return;
        }
        if context.is_none() && self.context.is_none() && self.key.is_none() {
            return;
        }

        self.invalidate();
        self.context = context;
        self.filters = filters;
        self.key = key;
        if let Some(key) = self.key.clone() {
            if let Some(cached) = self.cache.get(&key).copied() {
                self.touch(&key);
                self.state = RowCountState::Available(cached);
            }
        }
    }

    /// Installs the displayed table/filter set. Page offset, size, and sort do
    /// not participate in the key, matching Swift's RowCountKey semantics.
    pub fn set_context(
        &mut self,
        context: Option<CountContext>,
        filters: Vec<TableFilterInput>,
    ) -> Option<WorkerRequest> {
        let key = context.as_ref().map(|value| CountKey::new(value, &filters));
        if context.as_ref().is_some_and(|value| !value.valid()) {
            self.reconcile_context(None, Vec::new());
            return None;
        }
        if context != self.context || key != self.key {
            self.reconcile_context(context.clone(), filters.clone());
        }
        let Some(context) = context else {
            self.state = RowCountState::Unavailable;
            return None;
        };
        let key = key?;
        if matches!(
            self.state,
            RowCountState::Available(_) | RowCountState::Pending
        ) {
            return None;
        }
        if let Some(cached) = self.cache.get(&key).copied() {
            self.touch(&key);
            self.state = RowCountState::Available(cached);
            return None;
        }
        self.state = RowCountState::Pending;
        Some(self.begin(context, key, filters, CountAction::Estimate))
    }

    pub fn exact_request(&mut self) -> Option<WorkerRequest> {
        if !(self.state.offers_exact_count() || self.state.offers_recount()) || self.exact_loading {
            return None;
        }
        let context = self.context.clone()?;
        let key = self.key.clone()?;
        self.cancel_exact();
        self.exact_loading = true;
        Some(self.begin(context, key, self.filters.clone(), CountAction::Exact))
    }

    pub fn cancel_exact(&mut self) {
        if let Some(flag) = self.exact_cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.exact_loading = false;
        self.operation_generation = self.operation_generation.wrapping_add(1);
    }

    /// Explicit refresh/filter-apply hook. Drops a displayed exact count and
    /// fences any in-flight one so the cached estimate becomes visible again and
    /// the exact action is offered for the new data. Context, filters, and the
    /// bounded estimate cache are preserved so no page state is lost.
    pub fn invalidate_exact(&mut self) {
        if let Some(flag) = self.exact_cancel.take() {
            flag.store(true, Ordering::Release);
            self.operation_generation = self.operation_generation.wrapping_add(1);
        }
        self.exact_loading = false;
        if matches!(
            self.state,
            RowCountState::Available(CountValue { is_exact: true, .. })
        ) {
            self.state = self
                .key
                .as_ref()
                .and_then(|key| self.cache.get(key).copied())
                .map(RowCountState::Available)
                .unwrap_or(RowCountState::Unavailable);
        }
    }

    pub fn invalidate(&mut self) {
        for flag in [self.estimate_cancel.take(), self.exact_cancel.take()]
            .into_iter()
            .flatten()
        {
            flag.store(true, Ordering::Release);
        }
        self.exact_loading = false;
        self.session_generation = self.session_generation.wrapping_add(1);
        self.operation_generation = self.operation_generation.wrapping_add(1);
        self.context = None;
        self.filters.clear();
        self.key = None;
        self.state = RowCountState::Unavailable;
    }

    /// Applies worker completion only for the current table, filters, session,
    /// and operation. Failures preserve the estimate after an exact attempt.
    pub fn complete(
        &mut self,
        token: ContextToken,
        key: &CountKey,
        action: CountAction,
        result: Result<CountValue, CountFailure>,
    ) -> bool {
        if token.session_generation != self.session_generation
            || token.operation_generation != self.operation_generation
            || self.key.as_ref() != Some(key)
        {
            return false;
        }
        match action {
            CountAction::Estimate => {
                self.estimate_cancel = None;
                if let Ok(value) = result {
                    self.cache.insert(key.clone(), value);
                    self.touch(key);
                    self.evict();
                    self.state = RowCountState::Available(value);
                } else {
                    // A failed re-estimate must not erase a count the user has
                    // already seen. Reuse the cached value so the footer stays
                    // truthful and the exact-count retry remains available.
                    self.state = self
                        .cache
                        .get(key)
                        .copied()
                        .map(RowCountState::Available)
                        .unwrap_or(RowCountState::Unavailable);
                }
            }
            CountAction::Exact => {
                self.exact_cancel = None;
                self.exact_loading = false;
                if let Ok(value) = result {
                    self.state = RowCountState::Available(value);
                }
            }
        }
        true
    }

    pub fn complete_worker(&mut self, completion: WorkerCompletion) -> bool {
        self.complete(
            completion.token,
            &completion.key,
            completion.action,
            completion.result,
        )
    }

    fn begin(
        &mut self,
        context: CountContext,
        key: CountKey,
        filters: Vec<TableFilterInput>,
        action: CountAction,
    ) -> WorkerRequest {
        self.operation_generation = self.operation_generation.wrapping_add(1);
        let token = ContextToken {
            session_generation: self.session_generation,
            operation_generation: self.operation_generation,
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        match action {
            CountAction::Estimate => self.estimate_cancel = Some(cancelled.clone()),
            CountAction::Exact => self.exact_cancel = Some(cancelled.clone()),
        }
        WorkerRequest {
            context,
            key,
            filters,
            token,
            action,
            cancelled,
        }
    }

    fn touch(&mut self, key: &CountKey) {
        self.order.retain(|item| item != key);
        self.order.push_back(key.clone());
    }

    fn evict(&mut self) {
        while self.order.len() > MAX_COUNT_CACHE {
            if let Some(oldest) = self.order.pop_front() {
                self.cache.remove(&oldest);
            }
        }
    }
}

pub struct WorkerCompletion {
    pub token: ContextToken,
    pub key: CountKey,
    pub action: CountAction,
    pub result: Result<CountValue, CountFailure>,
}

/// Executes a frozen request on a detached OS worker. `complete` should post
/// the returned identity and result back through the app's Rune handle.
pub fn spawn_count_worker(
    api: Arc<dyn CountApi>,
    request: WorkerRequest,
    complete: impl FnOnce(WorkerCompletion) + Send + 'static,
) {
    std::thread::spawn(move || {
        let WorkerRequest {
            context,
            key,
            filters,
            token,
            action,
            cancelled,
        } = request;
        let input = WorkerRequestInput {
            profile_id: context.profile_id,
            database: context.database,
            table: context.table,
            filters,
        };
        let result = if cancelled.load(Ordering::Acquire) {
            Err(CountFailure)
        } else {
            let result = match action {
                CountAction::Estimate => api.estimate(input),
                CountAction::Exact => api.exact(input),
            };
            if cancelled.load(Ordering::Acquire) {
                Err(CountFailure)
            } else {
                result
            }
        };
        complete(WorkerCompletion {
            token,
            key,
            action,
            result,
        });
    });
}

/// Minimal mount contract: implement these accessors and exact-action callback.
/// The exact callback should call `HostState::exact_request`, then launch the
/// returned immutable request with `spawn_count_worker`.
pub trait Host: 'static {
    fn row_count_host(&self) -> &HostState;
    // why: part of the Host mount contract; hosts implement it even though this
    // crate only ever reads the state through `row_count_host`.
    #[allow(dead_code)]
    fn row_count_host_mut(&mut self) -> &mut HostState;
    /// Start the explicit exact request and post completion through the Rune
    /// app handle. The module leaves that app-specific plumbing to its owner.
    fn request_exact_row_count(&mut self, tx: &mut Tx);
}

/// Compact footer segment mirroring Swift: count text carries its full help
/// description, and a bounded exact/recount action stays available after a
/// measurement. Kept for the mounted contract test; the app now renders
/// `status_bar::view`.
#[allow(dead_code)]
pub fn control<H: Host>(host: &H, kit: &Kit) -> El {
    let state = host.row_count_host().state();
    let mut content = row().center_y().gap(4.0).key("row-count-control");
    if let Some(label) = state.footer_text() {
        let mut count = text(label)
            .font(kit.ty.caption())
            .color(kit.c.text_muted)
            .key("status-footer-row-count");
        if let Some(help) = state.help_text() {
            count = count.help(help);
        }
        content = content.child(count);
    }
    if state.offers_exact_count() || state.offers_recount() {
        let loading = host.row_count_host().is_resolving_exact_count();
        let label = if loading {
            "Counting…"
        } else if state.offers_recount() {
            "Recount"
        } else {
            "Get exact count"
        };
        let button = Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Mini)
            .help(EXACT_HELP)
            .disabled(loading)
            .on_press_tx(|host: &mut H, tx| host.request_exact_row_count(tx))
            .build(kit)
            .key("status-footer-exact-count");
        content = content.child(button);
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{TableFilterOperator, TableRowCountRecord};
    use rune::{col, Cx, Env, Runtime};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeCountApi {
        called: Mutex<Vec<(bool, WorkerRequestInput)>>,
    }

    impl CountApi for FakeCountApi {
        fn estimate(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure> {
            self.called.lock().unwrap().push((false, request));
            Ok(CountValue {
                value: 4_212,
                is_exact: false,
            })
        }

        fn exact(&self, request: WorkerRequestInput) -> Result<CountValue, CountFailure> {
            self.called.lock().unwrap().push((true, request));
            Ok(CountValue {
                value: 4_209,
                is_exact: true,
            })
        }
    }

    fn context(session_id: &str, table: &str) -> CountContext {
        CountContext {
            profile_id: "profile".into(),
            database: "tenant".into(),
            table: table.into(),
            session_id: session_id.into(),
        }
    }

    #[derive(Default)]
    struct CountControlHost {
        count: HostState,
        exact_calls: usize,
    }

    impl Host for CountControlHost {
        fn row_count_host(&self) -> &HostState {
            &self.count
        }
        fn row_count_host_mut(&mut self) -> &mut HostState {
            &mut self.count
        }
        fn request_exact_row_count(&mut self, _tx: &mut Tx) {
            self.exact_calls += 1;
            if let Some(request) = self.count.exact_request() {
                self.count
                    .complete_worker(request.completion(Ok(CountValue {
                        value: 4_209,
                        is_exact: true,
                    })));
            }
        }
    }

    fn count_control_view(host: &CountControlHost, cx: &mut Cx<CountControlHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        col().padding(8.0).child(control(host, &kit))
    }

    fn click(runtime: &mut Runtime<CountControlHost>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing control {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }
    fn filters(value: &str) -> Vec<TableFilterInput> {
        vec![TableFilterInput {
            column: "status".into(),
            operator: TableFilterOperator::Equal,
            value: Some(value.into()),
            second_value: None,
        }]
    }

    #[test]
    fn keys_include_full_filter_values_and_table_identity_but_ignore_page_controls() {
        let mut host = HostState::default();
        let first = host
            .set_context(Some(context("tab-1", "events")), filters("paid"))
            .unwrap();
        let key = first.key.clone();
        let token = first.token;
        assert!(host.complete(
            token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 12,
                is_exact: false
            })
        ));
        assert!(host
            .set_context(Some(context("tab-2", "events")), filters("paid"))
            .is_none());
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 12,
                is_exact: false
            })
        );
        assert!(host
            .set_context(Some(context("tab-2", "events")), filters("open"))
            .is_some());
        assert!(host
            .set_context(Some(context("tab-2", "customers")), filters("paid"))
            .is_some());
    }

    #[test]
    fn context_change_and_cancel_fence_late_estimate_and_exact_callbacks() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab-1", "events")), vec![])
            .unwrap();
        let old_key = estimate.key.clone();
        host.set_context(Some(context("tab-2", "events")), vec![]);
        assert!(!host.complete(
            estimate.token,
            &old_key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 2,
                is_exact: false
            })
        ));
        let request = host
            .set_context(Some(context("tab-2", "orders")), vec![])
            .unwrap();
        let key = request.key.clone();
        host.complete(
            request.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 20,
                is_exact: false,
            }),
        );
        let exact = host.exact_request().unwrap();
        let flag = exact.cancelled.clone();
        host.cancel_exact();
        assert!(flag.load(Ordering::Acquire));
        assert!(!host.is_resolving_exact_count());
        assert!(!host.complete(
            exact.token,
            &key,
            CountAction::Exact,
            Ok(CountValue {
                value: 19,
                is_exact: true
            })
        ));
        assert!(host.state().offers_exact_count());
    }

    #[test]
    fn reconciliation_fences_old_filter_work_without_fetching_until_page_install() {
        let mut host = HostState::default();
        let old_request = host
            .set_context(Some(context("tab-a", "events")), filters("paid"))
            .unwrap();
        let old_key = old_request.key.clone();

        host.reconcile_context(Some(context("tab-a", "events")), filters("open"));
        assert_eq!(host.state(), RowCountState::Unavailable);
        assert!(!host.complete(
            old_request.token,
            &old_key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 25,
                is_exact: false,
            })
        ));

        let installed = host
            .set_context(Some(context("tab-a", "events")), filters("open"))
            .expect("successful page installation starts its estimate");
        assert_eq!(installed.filters[0].value.as_deref(), Some("open"));
        assert_eq!(host.state(), RowCountState::Pending);
    }

    #[test]
    fn same_table_page_and_sort_reinstalls_reuse_pending_or_cached_count() {
        let mut host = HostState::default();
        let first = host
            .set_context(Some(context("tab-a", "events")), filters("paid"))
            .unwrap();
        assert!(host
            .set_context(Some(context("tab-a", "events")), filters("paid"))
            .is_none());
        assert!(host.complete_worker(first.completion(Ok(CountValue {
            value: 321,
            is_exact: false,
        }))));

        host.reconcile_context(Some(context("tab-b", "events")), filters("paid"));
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 321,
                is_exact: false,
            })
        );
        assert!(host
            .set_context(Some(context("tab-b", "events")), filters("paid"))
            .is_none());
    }

    #[test]
    fn invalid_context_clears_the_old_count_and_fences_its_worker() {
        let mut host = HostState::default();
        let request = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = request.key.clone();
        let invalid = CountContext {
            table: String::new(),
            ..context("tab", "orders")
        };
        assert!(host.set_context(Some(invalid), vec![]).is_none());
        assert_eq!(host.state(), RowCountState::Unavailable);
        assert!(!host.complete(
            request.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 5,
                is_exact: false
            })
        ));
    }

    #[test]
    fn exact_failure_or_estimate_fallback_preserves_a_truthful_estimate() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = estimate.key.clone();
        host.complete(
            estimate.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 1_200,
                is_exact: false,
            }),
        );
        let exact = host.exact_request().unwrap();
        host.complete(exact.token, &key, CountAction::Exact, Err(CountFailure));
        assert!(host.state().offers_exact_count());
        let exact = host.exact_request().unwrap();
        host.complete(
            exact.token,
            &key,
            CountAction::Exact,
            Ok(CountValue {
                value: 1_100,
                is_exact: false,
            }),
        );
        assert!(host.state().offers_exact_count());
        let exact = host.exact_request().unwrap();
        host.complete(
            exact.token,
            &key,
            CountAction::Exact,
            Ok(CountValue {
                value: 1_100,
                is_exact: true,
            }),
        );
        assert!(!host.state().offers_exact_count());
        assert_eq!(
            RowCountState::Available(CountValue::from(TableRowCountRecord {
                value: 1_234_567,
                is_exact: true
            }))
            .footer_text()
            .as_deref(),
            Some("of 1,234,567")
        );
    }

    #[test]
    fn estimate_failure_keeps_the_last_known_count_and_stays_retryable() {
        let mut host = HostState::default();
        let first = host
            .set_context(Some(context("tab", "events")), vec![])
            .expect("first estimate");
        let key = first.key.clone();
        let estimate = CountValue {
            value: 1_200,
            is_exact: false,
        };
        assert!(host.complete_worker(first.completion(Ok(estimate))));

        let retry = host.begin(
            context("tab", "events"),
            key.clone(),
            vec![],
            CountAction::Estimate,
        );
        assert!(host.complete(retry.token, &key, CountAction::Estimate, Err(CountFailure)));
        assert_eq!(host.state(), RowCountState::Available(estimate));
        assert!(host.state().offers_exact_count());

        let retry = host.begin(
            context("tab", "events"),
            key.clone(),
            vec![],
            CountAction::Estimate,
        );
        let fresh = CountValue {
            value: 1_400,
            is_exact: false,
        };
        assert!(host.complete(retry.token, &key, CountAction::Estimate, Ok(fresh)));
        assert_eq!(host.state(), RowCountState::Available(fresh));
    }

    #[test]
    fn first_estimate_failure_reports_unavailable_without_inventing_a_count() {
        let mut host = HostState::default();
        let first = host
            .set_context(Some(context("tab", "events")), vec![])
            .expect("first estimate");
        let key = first.key.clone();
        assert!(host.complete(first.token, &key, CountAction::Estimate, Err(CountFailure)));
        assert_eq!(host.state(), RowCountState::Unavailable);
        assert_eq!(host.state().footer_text(), None);
    }

    #[test]
    fn labels_mark_estimates_and_never_claim_a_zero_total() {
        for (value, label) in [
            (999, "of ~999"),
            (1_200, "of ~1.2K"),
            (45_000, "of ~45K"),
            (1_234_567, "of ~1.2M"),
            (3_400_000_000, "of ~3.4B"),
        ] {
            assert_eq!(
                RowCountState::Available(CountValue {
                    value,
                    is_exact: false
                })
                .footer_text()
                .as_deref(),
                Some(label)
            );
        }
        assert_eq!(
            RowCountState::Available(CountValue {
                value: 0,
                is_exact: false
            })
            .footer_text(),
            None
        );
        assert_eq!(
            RowCountState::Pending.footer_text().as_deref(),
            Some("of …")
        );
        assert_eq!(RowCountState::Unavailable.footer_text(), None);
    }

    #[test]
    fn footer_and_help_text_match_the_swift_wording_exactly() {
        let estimate = RowCountState::Available(CountValue {
            value: 1_200,
            is_exact: false,
        });
        assert_eq!(estimate.footer_text().as_deref(), Some("of ~1.2K"));
        assert_eq!(
            estimate.help_text().as_deref(),
            Some("Approximately 1.2K rows match the current filters. This is the server's estimate: use Get exact count to measure the matching set.")
        );

        assert_eq!(
            RowCountState::Pending.footer_text().as_deref(),
            Some("of …")
        );
        assert_eq!(
            RowCountState::Pending.help_text().as_deref(),
            Some("Counting the rows these filters match…")
        );

        let exact = RowCountState::Available(CountValue {
            value: 1_240,
            is_exact: true,
        });
        assert_eq!(exact.footer_text().as_deref(), Some("of 1,240"));
        assert_eq!(
            exact.help_text().as_deref(),
            Some("1,240 rows match the current filters.")
        );

        assert_eq!(
            EXACT_HELP,
            "Measure the exact rows these filters match. Large tables may take a few seconds."
        );
    }

    #[test]
    fn worker_uses_fake_api_and_returns_fenced_key_callback() {
        let api = Arc::new(FakeCountApi::default());
        let mut host = HostState::default();
        let request = host
            .set_context(Some(context("tab-a", "events")), filters("paid"))
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_count_worker(api.clone(), request, move |completion| {
            tx.send(completion).unwrap()
        });
        let completion = rx.recv().unwrap();
        assert_eq!(api.called.lock().unwrap().len(), 1);
        let called = api.called.lock().unwrap();
        assert!(!called[0].0);
        assert_eq!(called[0].1.profile_id, "profile");
        assert_eq!(called[0].1.filters[0].value.as_deref(), Some("paid"));
        drop(called);
        assert!(host.complete_worker(completion));
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 4_212,
                is_exact: false
            })
        );
    }

    #[test]
    fn mounted_exact_count_control_only_dispatches_after_explicit_click() {
        let mut count = HostState::default();
        let estimate = count
            .set_context(Some(context("tab-a", "events")), vec![])
            .unwrap();
        assert!(count.complete_worker(estimate.completion(Ok(CountValue {
            value: 4_212,
            is_exact: false,
        }))));
        let mut runtime = Runtime::new(
            CountControlHost {
                count,
                exact_calls: 0,
            },
            count_control_view,
            (420.0, 90.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("Get exact count")));
        assert_eq!(runtime.state.exact_calls, 0);
        click(&mut runtime, "status-footer-exact-count");
        assert_eq!(runtime.state.exact_calls, 1);
        assert_eq!(
            runtime.state.count.state(),
            RowCountState::Available(CountValue {
                value: 4_209,
                is_exact: true,
            })
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("Recount")));
        click(&mut runtime, "status-footer-exact-count");
        assert_eq!(runtime.state.exact_calls, 2);
    }

    #[test]
    fn completed_exact_count_survives_unrelated_page_installs() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = estimate.key.clone();
        host.complete(
            estimate.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 1_200,
                is_exact: false,
            }),
        );
        let exact = host.exact_request().unwrap();
        host.complete_worker(exact.completion(Ok(CountValue {
            value: 1_100,
            is_exact: true,
        })));
        let settled = RowCountState::Available(CountValue {
            value: 1_100,
            is_exact: true,
        });
        assert_eq!(host.state(), settled);

        for _ in 0..3 {
            host.reconcile_context(Some(context("tab", "events")), vec![]);
            assert_eq!(host.state(), settled);
            assert!(host
                .set_context(Some(context("tab", "events")), vec![])
                .is_none());
            assert_eq!(host.state(), settled);
        }

        host.invalidate_exact();
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 1_200,
                is_exact: false,
            })
        );
        assert!(host.state().offers_exact_count());
    }

    #[test]
    fn mounted_exact_count_stays_visible_until_an_explicit_refresh() {
        let mut count = HostState::default();
        let estimate = count
            .set_context(Some(context("tab-a", "events")), vec![])
            .unwrap();
        assert!(count.complete_worker(estimate.completion(Ok(CountValue {
            value: 4_212,
            is_exact: false,
        }))));
        let exact = count.exact_request().unwrap();
        assert!(count.complete_worker(exact.completion(Ok(CountValue {
            value: 4_209,
            is_exact: true,
        }))));

        let mut runtime = Runtime::new(
            CountControlHost {
                count,
                exact_calls: 0,
            },
            count_control_view,
            (420.0, 90.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let action = |rt: &Runtime<CountControlHost>| {
            rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("status-footer-exact-count"))
                .and_then(|element| element.label.as_deref().map(str::to_owned))
        };
        let has_text = |rt: &Runtime<CountControlHost>, text: &str| {
            rt.elements()
                .iter()
                .any(|element| element.text.as_deref() == Some(text))
        };
        assert_eq!(action(&runtime).as_deref(), Some("Recount"));
        assert!(has_text(&runtime, "of 4,209"));

        // An unrelated page install for the same context keeps the result.
        runtime.update(|state, _| {
            state
                .count
                .reconcile_context(Some(context("tab-a", "events")), vec![]);
            assert!(state
                .count
                .set_context(Some(context("tab-a", "events")), vec![])
                .is_none());
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(action(&runtime).as_deref(), Some("Recount"));
        assert!(has_text(&runtime, "of 4,209"));

        runtime.update(|state, _| state.count.invalidate_exact());
        runtime.frame(1.0 / 60.0);
        assert_eq!(action(&runtime).as_deref(), Some("Get exact count"));
        assert!(has_text(&runtime, "of ~4.2K"));
    }

    #[test]
    fn fake_pageworker_completion_after_filter_reconcile_is_ignored() {
        let api = Arc::new(FakeCountApi::default());
        let mut host = HostState::default();
        let request = host
            .set_context(Some(context("tab-a", "events")), filters("paid"))
            .unwrap();
        let old_key = request.key.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_count_worker(api, request, move |completion| tx.send(completion).unwrap());

        host.reconcile_context(Some(context("tab-b", "events")), filters("paid"));
        let completion = rx.recv().unwrap();
        assert!(!host.complete_worker(completion));
        assert!(host.key.as_ref() == Some(&old_key));
        assert_eq!(
            host.context
                .as_ref()
                .map(|context| context.session_id.as_str()),
            Some("tab-b")
        );
        assert_eq!(host.state(), RowCountState::Unavailable);
    }

    #[test]
    fn completed_exact_count_can_be_requested_again_with_a_new_token() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = estimate.key.clone();
        host.complete(
            estimate.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 1_200,
                is_exact: false,
            }),
        );
        let first = host
            .exact_request()
            .expect("estimate offers an exact count");
        let first_token = first.token;
        assert!(host.complete_worker(first.completion(Ok(CountValue {
            value: 1_100,
            is_exact: true,
        }))));
        assert!(host.state().offers_recount());

        let second = host
            .exact_request()
            .expect("a completed exact count can be re-measured");
        assert!(second.token != first_token);
        assert!(host.is_resolving_exact_count());
        assert!(host.complete_worker(second.completion(Ok(CountValue {
            value: 999,
            is_exact: true,
        }))));
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 999,
                is_exact: true,
            })
        );
        assert!(!host.is_resolving_exact_count());
    }

    #[test]
    fn invalidate_exact_drops_the_result_and_restores_the_estimate() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = estimate.key.clone();
        host.complete(
            estimate.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 1_200,
                is_exact: false,
            }),
        );
        let exact = host.exact_request().unwrap();
        host.complete_worker(exact.completion(Ok(CountValue {
            value: 1_100,
            is_exact: true,
        })));
        assert!(host.state().offers_recount());

        host.invalidate_exact();
        assert_eq!(
            host.state(),
            RowCountState::Available(CountValue {
                value: 1_200,
                is_exact: false,
            })
        );
        assert!(host.state().offers_exact_count());
        assert!(host.exact_request().is_some());
    }

    #[test]
    fn invalidate_exact_fences_an_inflight_exact_worker() {
        let mut host = HostState::default();
        let estimate = host
            .set_context(Some(context("tab", "events")), vec![])
            .unwrap();
        let key = estimate.key.clone();
        host.complete(
            estimate.token,
            &key,
            CountAction::Estimate,
            Ok(CountValue {
                value: 1_200,
                is_exact: false,
            }),
        );
        let exact = host.exact_request().unwrap();
        let flag = exact.cancelled.clone();

        host.invalidate_exact();
        assert!(flag.load(Ordering::Acquire));
        assert!(!host.is_resolving_exact_count());
        assert!(host.state().offers_exact_count());
        assert!(!host.complete(
            exact.token,
            &key,
            CountAction::Exact,
            Ok(CountValue {
                value: 1_100,
                is_exact: true,
            })
        ));
    }

    #[test]
    fn count_cache_evicts_old_filter_keys_at_its_bound() {
        let mut host = HostState::default();
        let first_filter = filters("value-0");
        for index in 0..(MAX_COUNT_CACHE + 1) {
            let filter = filters(&format!("value-{index}"));
            let request = host
                .set_context(Some(context("tab", "events")), filter)
                .unwrap();
            let completion = request.completion(Ok(CountValue {
                value: index as u64,
                is_exact: false,
            }));
            assert!(host.complete_worker(completion));
        }
        assert!(host
            .set_context(Some(context("tab", "events")), first_filter)
            .is_some());
    }
}
