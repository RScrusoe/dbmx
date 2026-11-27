//! Bounded, process-only tab ownership model. Engine work is represented by
//! effects; this module never owns retained pages or claims an effect ran.

use my_dbms_ffi::{BrowsePageSize, TableFilterInput, TableSortInput};
use serde::{Deserialize, Serialize};

pub const MAX_TABS: usize = 8;
pub const HISTORY_CAPACITY: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabIdentity {
    pub profile_id: Option<String>,
    pub database: Option<String>,
    pub table: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseRequest {
    pub offset: u64,
    pub page_size: BrowsePageSize,
    pub filters: Vec<TableFilterInput>,
    pub sort: Option<TableSortInput>,
}

impl Default for BrowseRequest {
    fn default() -> Self {
        Self {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
        }
    }
}

/// UI-only state for one table in one tab. It contains controls and selection,
/// never rows or a snapshot; engine session ownership stays in Rust FFI.
#[derive(Clone, Debug, PartialEq)]
pub struct TableUiContext {
    pub offset: u64,
    pub page_size: BrowsePageSize,
    pub filters: Vec<TableFilterInput>,
    pub sort: Option<TableSortInput>,
    pub widths: Vec<(String, f32)>,
    pub selected_row: Option<String>,
}

impl Default for TableUiContext {
    fn default() -> Self {
        Self {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            widths: Vec::new(),
            selected_row: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableUiKey {
    pub profile_id: String,
    pub database: String,
    pub table: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub id: String,
    /// Independent engine namespace; allocator is injectable for host/test.
    pub session_id: String,
    pub identity: TabIdentity,
    /// Per-tab editor buffer retained across tab switches.
    pub sql: String,
    /// Page-local find control retained with this tab's visible table.
    pub grid_find_text: String,
    /// Per-tab visible route (e.g. browse or SQL).
    pub route: String,
    /// Per-tab, process-lifetime controls keyed by complete table identity.
    pub table_ui: Vec<(TableUiKey, TableUiContext)>,
    /// A duplicate's copied applied request, consumed by the host's first
    /// browse of its target. It starts at offset zero, per Swift behavior.
    pub initial_request: Option<BrowseRequest>,
}

impl Tab {
    fn new(id: String, session_id: String) -> Self {
        Self {
            id,
            session_id,
            identity: TabIdentity::default(),
            sql: String::new(),
            grid_find_text: String::new(),
            route: "browse".into(),
            table_ui: Vec::new(),
            initial_request: None,
        }
    }

    #[cfg(test)]
    pub fn table_context(&self, key: &TableUiKey) -> TableUiContext {
        self.table_ui
            .iter()
            .find(|(stored, _)| stored == key)
            .map(|(_, state)| state.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn save_table_context(&mut self, key: TableUiKey, state: TableUiContext) {
        if let Some((_, existing)) = self.table_ui.iter_mut().find(|(stored, _)| stored == &key) {
            *existing = state;
        } else {
            self.table_ui.push((key, state));
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Install the selected context and ask host to probe/install its retained
    /// page. A host may have to perform engine calls before a page is visible.
    Activate {
        tab_id: String,
        session_id: String,
        identity: TabIdentity,
        initial_request: Option<BrowseRequest>,
    },
    /// Clear only this engine session. Completion/failure belongs to host.
    ClearSession { session_id: String },
    /// Restore a saved identity by resolving profile/database/table catalogs.
    // why: tracked contract for partial saved-tab restoration; emitted by the
    // test-only `restore_session` until production persistence lands.
    #[allow(dead_code)]
    ResolveSavedIdentity {
        tab_id: String,
        session_id: String,
        identity: TabIdentity,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TabError {
    AtLimit,
    MissingTab,
    InvalidIndex,
    MissingNavigationTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabWorkspace {
    tabs: Vec<Tab>,
    active: usize,
    history: TableHistory,
    last_location: Option<HistoryEntry>,
}

impl TabWorkspace {
    pub fn new(mut allocate: impl FnMut() -> (String, String)) -> Self {
        let (id, session) = allocate();
        Self {
            tabs: vec![Tab::new(id, session)],
            active: 0,
            history: TableHistory::default(),
            last_location: None,
        }
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn active_index(&self) -> usize {
        self.active
    }
    pub fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    /// Take a duplicate's copied request exactly once when its new tab first
    /// becomes active. Later activations use the tab's retained UI state.
    pub fn take_active_initial_request(&mut self) -> Option<BrowseRequest> {
        self.active_mut().initial_request.take()
    }
    pub fn can_add(&self) -> bool {
        self.tabs.len() < MAX_TABS
    }
    pub fn can_duplicate(&self) -> bool {
        self.can_add()
            && self.active().identity.profile_id.is_some()
            && self.active().identity.database.is_some()
    }
    pub fn can_cycle(&self) -> bool {
        self.tabs.len() > 1
    }

    pub fn add_blank(
        &mut self,
        mut allocate: impl FnMut() -> (String, String),
    ) -> Result<Effect, TabError> {
        if !self.can_add() {
            return Err(TabError::AtLimit);
        }
        let (id, session) = allocate();
        self.tabs.push(Tab::new(id, session));
        self.active = self.tabs.len() - 1;
        Ok(self.activation_effect())
    }

    pub fn duplicate(
        &mut self,
        request: BrowseRequest,
        mut allocate: impl FnMut() -> (String, String),
    ) -> Result<Effect, TabError> {
        if !self.can_add() {
            return Err(TabError::AtLimit);
        }
        if !self.can_duplicate() {
            return Err(TabError::MissingNavigationTarget);
        }
        let source = self.active().clone();
        let (id, session) = allocate();
        let mut duplicate = Tab::new(id, session);
        duplicate.route = source.route.clone();
        duplicate.sql = source.sql.clone();
        duplicate.grid_find_text = source.grid_find_text.clone();
        duplicate.identity = TabIdentity {
            profile_id: source.identity.profile_id,
            database: source.identity.database,
            table: source.identity.table,
        };
        duplicate.initial_request = duplicate.identity.table.as_ref().map(|_| BrowseRequest {
            offset: 0,
            ..request
        });
        self.tabs.push(duplicate);
        self.active = self.tabs.len() - 1;
        Ok(self.activation_effect())
    }

    fn activation_effect(&self) -> Effect {
        let tab = self.active();
        Effect::Activate {
            tab_id: tab.id.clone(),
            session_id: tab.session_id.clone(),
            identity: tab.identity.clone(),
            initial_request: tab.initial_request.clone(),
        }
    }

    pub fn select(&mut self, index: usize) -> Result<Option<Effect>, TabError> {
        if index >= self.tabs.len() {
            return Err(TabError::InvalidIndex);
        }
        if index == self.active {
            return Ok(None);
        }
        self.active = index;
        Ok(Some(self.activation_effect()))
    }

    pub fn select_id(&mut self, id: &str) -> Result<Option<Effect>, TabError> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or(TabError::MissingTab)?;
        self.select(index)
    }

    pub fn cycle(&mut self, forward: bool) -> Option<Effect> {
        if !self.can_cycle() {
            return None;
        }
        self.active = if forward {
            (self.active + 1) % self.tabs.len()
        } else {
            (self.active + self.tabs.len() - 1) % self.tabs.len()
        };
        Some(self.activation_effect())
    }

    /// Move a tab to a final index without changing its identity or active selection.
    pub fn move_to(&mut self, id: &str, destination: usize) -> Result<bool, TabError> {
        let source = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or(TabError::MissingTab)?;
        let destination = destination.min(self.tabs.len().saturating_sub(1));
        if source == destination {
            return Ok(false);
        }
        let active_id = self.active().id.clone();
        let tab = self.tabs.remove(source);
        self.tabs.insert(destination, tab);
        self.active = self
            .tabs
            .iter()
            .position(|item| item.id == active_id)
            .unwrap_or(0);
        Ok(true)
    }

    /// Move to the target position in the direction of travel.
    #[cfg(test)]
    pub fn move_relative(&mut self, source_id: &str, target_id: &str) -> Result<bool, TabError> {
        let source = self
            .tabs
            .iter()
            .position(|tab| tab.id == source_id)
            .ok_or(TabError::MissingTab)?;
        let target = self
            .tabs
            .iter()
            .position(|tab| tab.id == target_id)
            .ok_or(TabError::MissingTab)?;
        if source == target {
            return Ok(false);
        }
        let active_id = self.active().id.clone();
        let tab = self.tabs.remove(source);
        let adjusted_target = self
            .tabs
            .iter()
            .position(|item| item.id == target_id)
            .ok_or(TabError::MissingTab)?;
        let insertion = if source < target {
            adjusted_target + 1
        } else {
            adjusted_target
        };
        self.tabs.insert(insertion, tab);
        self.active = self
            .tabs
            .iter()
            .position(|item| item.id == active_id)
            .unwrap_or(0);
        Ok(true)
    }

    pub fn close(
        &mut self,
        id: &str,
        mut allocate: impl FnMut() -> (String, String),
    ) -> Result<Effect, TabError> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or(TabError::MissingTab)?;
        let was_active = index == self.active;
        let closed = self.tabs.remove(index);
        let effect = Effect::ClearSession {
            session_id: closed.session_id,
        };
        if self.tabs.is_empty() {
            let (new_id, session) = allocate();
            self.tabs.push(Tab::new(new_id, session));
            self.active = 0;
        } else if was_active {
            self.active = index.min(self.tabs.len() - 1);
        } else if index < self.active {
            self.active -= 1;
        }
        self.history.prune(&self.tabs);
        self.last_location = self
            .last_location
            .take()
            .filter(|entry| self.tabs.iter().any(|tab| tab.id == entry.tab_id));
        Ok(effect)
    }

    pub fn record_visible_table(&mut self) {
        let tab = self.active();
        let (Some(profile), Some(database), Some(table)) = (
            &tab.identity.profile_id,
            &tab.identity.database,
            &tab.identity.table,
        ) else {
            return;
        };
        let entry = HistoryEntry {
            tab_id: tab.id.clone(),
            profile: profile.clone(),
            database: database.clone(),
            table: table.clone(),
        };
        if let Some(previous) = &self.last_location {
            if previous.profile != entry.profile
                || previous.database != entry.database
                || previous.table != entry.table
            {
                self.history.record(previous.clone());
            }
        }
        self.last_location = Some(entry);
    }

    #[cfg(test)]
    pub fn history(&self) -> &TableHistory {
        &self.history
    }

    pub fn step_history(&mut self, forward: bool) -> Option<Effect> {
        let current = self.last_location.clone();
        let reachable = |entry: &HistoryEntry, tabs: &[Tab]| {
            tabs.iter().any(|tab| {
                tab.id == entry.tab_id
                    && tab.identity.profile_id.as_deref() == Some(&entry.profile)
                    && tab.identity.database.as_deref() == Some(&entry.database)
            })
        };
        let dest = if forward {
            self.history.step_forward(current, &self.tabs, reachable)
        } else {
            self.history.step_back(current, &self.tabs, reachable)
        }?;
        let index = self.tabs.iter().position(|tab| tab.id == dest.tab_id)?;
        self.active = index;
        self.tabs[index].identity.table = Some(dest.table.clone());
        self.last_location = Some(dest);
        Some(self.activation_effect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub tab_id: String,
    pub profile: String,
    pub database: String,
    pub table: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableHistory {
    back: Vec<HistoryEntry>,
    forward: Vec<HistoryEntry>,
}

impl TableHistory {
    #[cfg(test)]
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }
    #[cfg(test)]
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
    #[cfg(test)]
    pub fn back_stack(&self) -> &[HistoryEntry] {
        &self.back
    }
    #[cfg(test)]
    pub fn forward_stack(&self) -> &[HistoryEntry] {
        &self.forward
    }
    fn record(&mut self, entry: HistoryEntry) {
        self.back.push(entry);
        if self.back.len() > HISTORY_CAPACITY {
            self.back.remove(0);
        }
        self.forward.clear();
    }
    fn prune(&mut self, tabs: &[Tab]) {
        self.back.retain(|e| tabs.iter().any(|t| t.id == e.tab_id));
        self.forward
            .retain(|e| tabs.iter().any(|t| t.id == e.tab_id));
    }
    fn step_back(
        &mut self,
        current: Option<HistoryEntry>,
        tabs: &[Tab],
        reachable: impl Fn(&HistoryEntry, &[Tab]) -> bool,
    ) -> Option<HistoryEntry> {
        let i = self.back.iter().rposition(|e| reachable(e, tabs));
        let Some(i) = i else {
            self.back.clear();
            return None;
        };
        let dest = self.back[i].clone();
        self.back.drain(i..);
        if let Some(cur) = current {
            self.forward.push(cur);
        }
        Some(dest)
    }
    fn step_forward(
        &mut self,
        current: Option<HistoryEntry>,
        tabs: &[Tab],
        reachable: impl Fn(&HistoryEntry, &[Tab]) -> bool,
    ) -> Option<HistoryEntry> {
        let i = self.forward.iter().rposition(|e| reachable(e, tabs));
        let Some(i) = i else {
            self.forward.clear();
            return None;
        };
        let dest = self.forward[i].clone();
        self.forward.drain(i..);
        if let Some(cur) = current {
            self.back.push(cur);
        }
        Some(dest)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTab {
    #[serde(rename = "profileID")]
    pub profile_id: String,
    pub database_name: Option<String>,
    pub table_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSession {
    pub tabs: Vec<SavedTab>,
    pub active_tab_index: usize,
}

impl SavedSession {
    pub fn new(tabs: Vec<SavedTab>, active_tab_index: usize) -> Self {
        let tabs: Vec<_> = tabs.into_iter().take(MAX_TABS).collect();
        let active_tab_index = if tabs.is_empty() {
            0
        } else {
            active_tab_index.min(tabs.len() - 1)
        };
        Self {
            tabs,
            active_tab_index,
        }
    }
    #[cfg(test)]
    pub fn decode(json: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Decoded {
            tabs: Vec<SavedTab>,
            active_tab_index: i64,
        }
        let decoded: Decoded = serde_json::from_str(json).ok()?;
        if decoded.tabs.is_empty() {
            return None;
        }
        Some(Self::new(
            decoded.tabs,
            decoded.active_tab_index.max(0) as usize,
        ))
    }
    pub fn encode(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }
}

/// Build a tab identity from persisted navigation fields.
///
/// why: Swift never selects a table without a database (ExplorerViewModel.swift),
/// so a saved table must be dropped when its database is absent. Both the
/// production restore and the test-only restore use this single rule.
// why: production restore wiring in `tabs_host::initialize` is landed separately;
// until then only the test-only restore calls this.
#[allow(dead_code)]
pub fn saved_identity(
    profile_id: &str,
    database: Option<String>,
    table: Option<String>,
) -> TabIdentity {
    let table = table.filter(|_| database.is_some());
    TabIdentity {
        profile_id: (!profile_id.is_empty()).then(|| profile_id.to_string()),
        database,
        table,
    }
}

/// Restore assigns fresh independent IDs; persisted slots and active index
/// remain stable. Missing profiles are blanked by the host before resolution.
#[cfg(test)]
pub fn restore_session(
    saved: &SavedSession,
    mut allocate: impl FnMut() -> (String, String),
    mut profile_exists: impl FnMut(&str) -> bool,
) -> (TabWorkspace, Vec<Effect>) {
    let mut tabs = Vec::with_capacity(saved.tabs.len().min(MAX_TABS));
    let mut effects = Vec::new();
    for saved_tab in saved.tabs.iter().take(MAX_TABS) {
        let (id, session) = allocate();
        let mut tab = Tab::new(id, session);
        if !saved_tab.profile_id.is_empty() && profile_exists(&saved_tab.profile_id) {
            tab.identity = saved_identity(
                &saved_tab.profile_id,
                saved_tab.database_name.clone(),
                saved_tab.table_name.clone(),
            );
            if tab.identity.profile_id.is_some() {
                effects.push(Effect::ResolveSavedIdentity {
                    tab_id: tab.id.clone(),
                    session_id: tab.session_id.clone(),
                    identity: tab.identity.clone(),
                });
            }
        }
        tabs.push(tab);
    }
    if tabs.is_empty() {
        return (TabWorkspace::new(allocate), effects);
    }
    let active = saved.active_tab_index.min(tabs.len() - 1);
    let active_tab = &tabs[active];
    effects.push(Effect::Activate {
        tab_id: active_tab.id.clone(),
        session_id: active_tab.session_id.clone(),
        identity: active_tab.identity.clone(),
        initial_request: active_tab.initial_request.clone(),
    });
    (
        TabWorkspace {
            tabs,
            active,
            history: TableHistory::default(),
            last_location: None,
        },
        effects,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn allocator() -> impl FnMut() -> (String, String) {
        let n = Cell::new(0);
        move || {
            let i = n.get();
            n.set(i + 1);
            (format!("tab-{i}"), format!("session-{i}"))
        }
    }
    fn target(ws: &mut TabWorkspace, table: &str) {
        let tab = ws.active_mut();
        tab.identity = TabIdentity {
            profile_id: Some("p".into()),
            database: Some("d".into()),
            table: Some(table.into()),
        };
    }

    #[test]
    fn duplicate_requires_profile_and_database_without_allocating() {
        let mut ws = TabWorkspace::new(allocator());
        assert!(!ws.can_duplicate());
        assert_eq!(
            ws.duplicate(BrowseRequest::default(), || panic!("must not allocate")),
            Err(TabError::MissingNavigationTarget)
        );
        ws.active_mut().identity.profile_id = Some("p".into());
        assert!(!ws.can_duplicate());
        ws.active_mut().identity.database = Some("d".into());
        assert!(ws.can_duplicate());
        assert!(ws
            .duplicate(BrowseRequest::default(), || (
                "new".into(),
                "session-new".into()
            ))
            .is_ok());
        assert!(ws.active().initial_request.is_none());
    }

    #[test]
    fn history_rejects_same_database_name_in_different_profile() {
        let mut ws = TabWorkspace::new(allocator());
        target(&mut ws, "a");
        ws.record_visible_table();
        target(&mut ws, "b");
        ws.record_visible_table();
        ws.active_mut().identity.profile_id = Some("other-profile".into());
        assert!(ws.step_history(false).is_none());
        assert_eq!(ws.active().identity.table.as_deref(), Some("b"));
    }

    #[test]
    fn signed_saved_index_and_public_restore_input_remain_bounded() {
        let saved =
            SavedSession::decode(r#"{"tabs":[{"profileID":"p"}],"activeTabIndex":-7}"#).unwrap();
        assert_eq!(saved.active_tab_index, 0);
        let oversized = SavedSession {
            tabs: vec![
                SavedTab {
                    profile_id: "p".into(),
                    database_name: None,
                    table_name: None
                };
                10
            ],
            active_tab_index: 99,
        };
        let (ws, _) = restore_session(&oversized, allocator(), |_| true);
        assert_eq!(ws.tabs().len(), MAX_TABS);
        assert_eq!(ws.active_index(), MAX_TABS - 1);
    }

    #[test]
    fn max_eight_and_unique_tab_session_allocations() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        for _ in 1..MAX_TABS {
            ws.add_blank(&mut alloc).unwrap();
        }
        assert_eq!(ws.tabs().len(), 8);
        assert!(matches!(ws.add_blank(&mut alloc), Err(TabError::AtLimit)));
        let ids: std::collections::HashSet<_> = ws.tabs().iter().map(|t| &t.session_id).collect();
        assert_eq!(ids.len(), 8);
    }
    #[test]
    fn duplicate_has_fresh_session_visible_identity_and_fresh_ui_with_copied_request() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        target(&mut ws, "orders");
        let key = TableUiKey {
            profile_id: "p".into(),
            database: "d".into(),
            table: "orders".into(),
        };
        ws.active_mut().save_table_context(
            key.clone(),
            TableUiContext {
                offset: 75,
                selected_row: Some("pk1".into()),
                ..Default::default()
            },
        );
        let req = BrowseRequest {
            offset: 100,
            page_size: BrowsePageSize::Fifty,
            filters: vec![],
            sort: None,
        };
        ws.duplicate(req, &mut alloc).unwrap();
        let dup = ws.active();
        assert_eq!(dup.identity.table.as_deref(), Some("orders"));
        assert_ne!(dup.session_id, "session-0");
        assert_eq!(dup.table_context(&key).offset, 0);
        assert_eq!(dup.table_context(&key).selected_row, None);
        assert_eq!(dup.initial_request.as_ref().unwrap().offset, 0);
        assert_eq!(
            dup.initial_request.as_ref().unwrap().page_size,
            BrowsePageSize::Fifty
        );
    }
    #[test]
    fn close_active_uses_right_then_left_boundary_and_nonactive_adjusts_index() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        ws.add_blank(&mut alloc).unwrap();
        ws.add_blank(&mut alloc).unwrap();
        let effect = ws.close("tab-1", &mut alloc).unwrap();
        assert_eq!(ws.active().id, "tab-2");
        assert_eq!(
            effect,
            Effect::ClearSession {
                session_id: "session-1".into()
            }
        );
        ws.close("tab-2", &mut alloc).unwrap();
        assert_eq!(ws.active().id, "tab-0");
        ws.close("tab-0", &mut alloc).unwrap();
        assert_eq!(ws.tabs().len(), 1);
        assert_eq!(ws.active().id, "tab-3");
    }
    #[test]
    fn reorder_selection_and_cycle_preserve_active_identity_and_wrap() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        ws.add_blank(&mut alloc).unwrap();
        ws.add_blank(&mut alloc).unwrap();
        ws.select(0).unwrap();
        ws.move_relative("tab-0", "tab-1").unwrap();
        assert_eq!(
            ws.tabs().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["tab-1", "tab-0", "tab-2"]
        );
        assert_eq!(ws.active().id, "tab-0");
        ws.select_id("tab-2").unwrap();
        assert_eq!(
            ws.cycle(true).unwrap(),
            Effect::Activate {
                tab_id: "tab-1".into(),
                session_id: "session-1".into(),
                identity: TabIdentity::default(),
                initial_request: None
            }
        );
        ws.cycle(false);
        assert_eq!(ws.active().id, "tab-2");
    }
    #[test]
    fn moving_tab_preserves_session_identity_and_retained_context() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        target(&mut ws, "orders");
        let key = TableUiKey {
            profile_id: "p".into(),
            database: "d".into(),
            table: "orders".into(),
        };
        ws.active_mut().save_table_context(
            key.clone(),
            TableUiContext {
                offset: 75,
                selected_row: Some("row-1".into()),
                ..Default::default()
            },
        );
        ws.add_blank(&mut alloc).unwrap();
        ws.add_blank(&mut alloc).unwrap();
        ws.select_id("tab-0").unwrap();
        assert!(ws.move_to("tab-0", 2).unwrap());
        assert_eq!(
            ws.tabs()
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["tab-1", "tab-2", "tab-0"]
        );
        assert_eq!(ws.active().id, "tab-0");
        assert_eq!(ws.active().session_id, "session-0");
        assert_eq!(ws.active().table_context(&key).offset, 75);
        assert_eq!(
            ws.active().table_context(&key).selected_row.as_deref(),
            Some("row-1")
        );
        assert!(ws.move_to("tab-0", 0).unwrap());
        assert_eq!(ws.active().session_id, "session-0");
        assert_eq!(ws.active().table_context(&key).offset, 75);
    }

    #[test]
    fn sql_and_table_ui_are_isolated_by_tab() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        ws.active_mut().sql = "select 1".into();
        let key = TableUiKey {
            profile_id: "p".into(),
            database: "d".into(),
            table: "a".into(),
        };
        ws.active_mut().save_table_context(
            key.clone(),
            TableUiContext {
                offset: 50,
                ..Default::default()
            },
        );
        ws.add_blank(&mut alloc).unwrap();
        assert_eq!(ws.active().sql, "");
        assert_eq!(ws.active().table_context(&key).offset, 0);
        ws.select(0).unwrap();
        assert_eq!(ws.active().sql, "select 1");
        assert_eq!(ws.active().table_context(&key).offset, 50);
    }
    #[test]
    fn restore_preserves_slots_clamps_index_blanks_missing_profiles_and_issues_effects() {
        let saved = SavedSession::new(
            vec![
                SavedTab {
                    profile_id: "gone".into(),
                    database_name: Some("x".into()),
                    table_name: Some("t".into()),
                },
                SavedTab {
                    profile_id: "p".into(),
                    database_name: Some("d".into()),
                    table_name: Some("orders".into()),
                },
            ],
            99,
        );
        let (ws, effects) = restore_session(&saved, allocator(), |id| id == "p");
        assert_eq!(ws.tabs().len(), 2);
        assert_eq!(ws.active_index(), 1);
        assert!(ws.tabs()[0].identity.profile_id.is_none());
        assert_eq!(ws.active().identity.table.as_deref(), Some("orders"));
        assert_eq!(effects.len(), 2);
        assert!(SavedSession::decode(r#"{"tabs":[],"activeTabIndex":0}"#).is_none());
        assert!(SavedSession::decode("bad").is_none());
    }

    #[test]
    fn saved_identity_keeps_table_only_when_database_is_present() {
        let without_database = saved_identity("p", None, Some("orphan".into()));
        assert_eq!(without_database.profile_id.as_deref(), Some("p"));
        assert_eq!(without_database.database, None);
        assert_eq!(without_database.table, None);

        let with_database = saved_identity("p", Some("d".into()), Some("orders".into()));
        assert_eq!(with_database.profile_id.as_deref(), Some("p"));
        assert_eq!(with_database.database.as_deref(), Some("d"));
        assert_eq!(with_database.table.as_deref(), Some("orders"));
    }

    #[test]
    fn restore_blanks_saved_table_without_database_and_keeps_it_with_one() {
        let saved = SavedSession::new(
            vec![
                SavedTab {
                    profile_id: "p".into(),
                    database_name: None,
                    table_name: Some("orphan".into()),
                },
                SavedTab {
                    profile_id: "p".into(),
                    database_name: Some("d".into()),
                    table_name: Some("orders".into()),
                },
            ],
            0,
        );
        let (ws, _) = restore_session(&saved, allocator(), |_| true);
        assert_eq!(ws.tabs()[0].identity.database, None);
        assert_eq!(ws.tabs()[0].identity.table, None);
        assert_eq!(ws.tabs()[1].identity.database.as_deref(), Some("d"));
        assert_eq!(ws.tabs()[1].identity.table.as_deref(), Some("orders"));
    }

    #[test]
    fn history_skips_unreachable_and_prunes_closed_tabs() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        target(&mut ws, "a");
        ws.record_visible_table();
        target(&mut ws, "b");
        ws.record_visible_table();
        assert!(ws.history().can_back());
        let effect = ws.step_history(false).unwrap();
        assert!(matches!(effect, Effect::Activate { .. }));
        assert_eq!(ws.active().identity.table.as_deref(), Some("a"));
    }

    #[test]
    fn history_a_b_c_steps_both_directions_and_branching_discards_forward() {
        let mut ws = TabWorkspace::new(allocator());
        target(&mut ws, "a");
        ws.record_visible_table();
        target(&mut ws, "b");
        ws.record_visible_table();
        target(&mut ws, "c");
        ws.record_visible_table();

        ws.step_history(false).unwrap();
        assert_eq!(ws.active().identity.table.as_deref(), Some("b"));
        ws.step_history(false).unwrap();
        assert_eq!(ws.active().identity.table.as_deref(), Some("a"));
        ws.step_history(true).unwrap();
        assert_eq!(ws.active().identity.table.as_deref(), Some("b"));
        ws.step_history(true).unwrap();
        assert_eq!(ws.active().identity.table.as_deref(), Some("c"));
        assert!(!ws.history().can_forward());

        ws.step_history(false).unwrap();
        target(&mut ws, "branch");
        ws.record_visible_table();
        assert!(!ws.history().can_forward());
    }

    #[test]
    fn history_entries_keep_the_owning_tab_and_drop_unavailable_destinations() {
        let mut alloc = allocator();
        let mut ws = TabWorkspace::new(&mut alloc);
        target(&mut ws, "first");
        ws.record_visible_table();
        ws.add_blank(&mut alloc).unwrap();
        target(&mut ws, "second");
        ws.record_visible_table();
        assert_eq!(ws.history().back_stack()[0].tab_id, "tab-0");
        ws.step_history(false).unwrap();
        assert_eq!(ws.active().id, "tab-0");
        assert_eq!(ws.active().identity.table.as_deref(), Some("first"));

        ws.close("tab-1", &mut alloc).unwrap();
        assert!(ws.history().forward_stack().is_empty());
    }
}
