//! Debounced SQL completion state for the mounted Rune console.
//!
//! The host supplies immutable editor/context snapshots and dispatches the
//! synchronous FFI call on a worker. This module owns trigger, debounce,
//! stale-response, keyboard, and UTF-8 replacement behavior.

use crate::query::query_view::{EditorRevision, QueryConsoleHost};
use crate::query::{
    complete_request, QueryApi, QueryCompletionRequest, QueryContext, MAX_COMPLETIONS,
    MAX_COMPLETION_SQL_BYTES,
};
use my_dbms_ffi::{ExplorerError, SqlCompletionKind, SqlCompletionRecord};
use rune::{Key, KeyEvent, TextEdit, Tx};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub const DEBOUNCE_SECONDS: f64 = 0.120;
/// Key of the bounded, scrolling popup mounted by `query_view`. `Tx` reveal
/// requests name this scope so rows with identical keys elsewhere cannot be
/// scrolled by completion navigation.
pub const COMPLETION_LIST_KEY: &str = "query-completion-popup";

pub fn completion_row_key(index: usize) -> String {
    format!("query-completion-{index}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionSnapshot {
    pub context: QueryContext,
    pub tab_id: String,
    /// Shared, so the debounce and the observed snapshot never copy the SQL.
    pub sql: Rc<str>,
    pub caret_utf8: usize,
    pub anchor_utf8: usize,
    pub active_table: Option<String>,
    /// O(1) revision of the editor and selection this snapshot was built from.
    pub revision: EditorRevision,
}

impl CompletionSnapshot {
    fn same_context(&self, other: &Self) -> bool {
        self.context.profile_id == other.context.profile_id
            && self.context.database == other.context.database
            && self.tab_id == other.tab_id
            && self.active_table == other.active_table
    }

    fn matches(&self, request: &QueryCompletionRequest) -> bool {
        self.context.profile_id == request.profile_id
            && self.context.database == request.database
            && self.tab_id == request.tab_id
            && self.sql.as_ref() == request.sql
            && self.caret_utf8 == request.caret_utf8
            && self.anchor_utf8 == request.anchor_utf8
            && self.active_table == request.active_table
    }
}

#[derive(Default)]
pub struct CompletionState {
    generation: u64,
    /// Cheap fingerprint of the inputs `completion_snapshot` copies. Lets an
    /// idle poll skip cloning the editor text (up to 64 KiB) and the ids.
    source_revision: Option<u64>,
    observed: Option<CompletionSnapshot>,
    due_at: Option<f64>,
    manual_pending: bool,
    manual_due: bool,
    pub items: Vec<SqlCompletionRecord>,
    pub selected_index: usize,
    pub explicit_selection: bool,
    pub visible: bool,
}

impl CompletionState {
    fn dismiss(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.due_at = None;
        self.manual_pending = false;
        self.manual_due = false;
        self.items.clear();
        self.selected_index = 0;
        self.explicit_selection = false;
        let was_visible = self.visible;
        self.visible = false;
        was_visible
    }

    fn schedule(&mut self, now: f64, manual: bool, snapshot: &CompletionSnapshot) {
        if snapshot.sql.len() > MAX_COMPLETION_SQL_BYTES {
            self.dismiss();
            return;
        }
        if !manual && !should_auto_trigger(&snapshot.sql, snapshot.caret_utf8) {
            self.dismiss();
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.due_at = Some(now + DEBOUNCE_SECONDS);
        self.manual_due = manual;
        self.manual_pending = false;
        self.observed = Some(snapshot.clone());
    }

    pub fn current_generation(&self) -> u64 {
        self.generation
    }

    pub fn select_row(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected_index = index;
            self.explicit_selection = true;
        }
    }
}

pub trait CompletionHost: QueryConsoleHost + 'static {
    fn completion_state(&self) -> &CompletionState;
    fn completion_state_mut(&mut self) -> &mut CompletionState;
    fn completion_snapshot(&self) -> Option<CompletionSnapshot>;
    fn dispatch_completion(&mut self, request: QueryCompletionRequest);
}

pub fn should_auto_trigger(sql: &str, caret: usize) -> bool {
    let caret = clamp_char_boundary(sql, caret.min(sql.len()));
    let Some(previous) = sql[..caret].chars().next_back() else {
        return false;
    };
    previous.is_ascii_alphanumeric() || previous == '_' || previous == '.'
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    (0..=offset)
        .rev()
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(0)
}

/// Allocation-free fingerprint of the editor and connection context that feed
/// a completion snapshot. Tab and active-table changes are deliberately not
/// part of it: those are only observable through `completion_snapshot`, so a
/// matching revision is used solely to skip work when nothing is on screen.
fn source_revision<H: CompletionHost>(host: &H) -> Option<u64> {
    let context = host.query_context()?;
    let model = host.query_model();
    let mut hasher = DefaultHasher::new();
    model.editor_revision().hash(&mut hasher);
    model.editor.preedit().hash(&mut hasher);
    context.profile_id.hash(&mut hasher);
    context.database.hash(&mut hasher);
    (context.access_mode == my_dbms_ffi::ProfileAccessMode::ReadOnly).hash(&mut hasher);
    Some(hasher.finish())
}

/// Called from the Rune poll hook. A changed SQL/caret/context starts the
/// Swift-compatible debounce; due work is handed to the host for worker I/O.
pub fn poll<H: CompletionHost>(host: &mut H, now: f64, tx: &mut Tx) -> bool {
    let revision = source_revision(host);
    {
        let state = host.completion_state();
        if revision.is_some()
            && state.source_revision == revision
            && state.observed.is_some()
            && !state.visible
            && !state.manual_pending
            && state.due_at.is_none()
        {
            return false;
        }
    }
    let snapshot = host.completion_snapshot();
    if host.completion_state().manual_pending && snapshot.is_none() {
        host.query_model_mut().message = "Connect to a database to use SQL completion".into();
    }
    host.completion_state_mut().source_revision = revision;
    let mut dispatch = None;
    {
        let state = host.completion_state_mut();
        if state.manual_pending {
            if let Some(snapshot) = snapshot.as_ref() {
                state.schedule(now, true, snapshot);
            } else {
                state.dismiss();
            }
        } else {
            let changed = match (state.observed.as_ref(), snapshot.as_ref()) {
                (None, Some(_)) | (Some(_), None) => true,
                (Some(previous), Some(snapshot)) => {
                    previous.revision != snapshot.revision || !previous.same_context(snapshot)
                }
                (None, None) => false,
            };
            if changed {
                match (state.observed.as_ref(), snapshot.as_ref()) {
                    (None, Some(snapshot)) => state.observed = Some(snapshot.clone()),
                    (Some(previous), Some(snapshot)) if previous.same_context(snapshot) => {
                        if previous.revision != snapshot.revision {
                            state.schedule(now, false, snapshot);
                        } else {
                            state.dismiss();
                            state.observed = Some(snapshot.clone());
                        }
                    }
                    (Some(_), Some(snapshot)) => {
                        state.dismiss();
                        state.observed = Some(snapshot.clone());
                    }
                    (_, None) => {
                        state.dismiss();
                        state.observed = None;
                    }
                }
            }
        }
        if let Some(due_at) = state.due_at {
            if now >= due_at {
                state.due_at = None;
                if let Some(snapshot) = snapshot.as_ref() {
                    if state.observed.as_ref() == Some(snapshot)
                        && snapshot.sql.len() <= MAX_COMPLETION_SQL_BYTES
                        && (state.manual_due
                            || should_auto_trigger(&snapshot.sql, snapshot.caret_utf8))
                    {
                        dispatch = Some(QueryCompletionRequest {
                            generation: state.generation,
                            profile_id: snapshot.context.profile_id.clone(),
                            database: snapshot.context.database.clone(),
                            tab_id: snapshot.tab_id.clone(),
                            sql: snapshot.sql.to_string(),
                            caret_utf8: snapshot.caret_utf8,
                            anchor_utf8: snapshot.anchor_utf8,
                            active_table: snapshot.active_table.clone(),
                            manual: state.manual_due,
                        });
                    }
                }
            } else {
                tx.wake_after(std::time::Duration::from_secs_f64(
                    (due_at - now).max(0.001),
                ));
            }
        }
    }
    let did_dispatch = dispatch.is_some();
    if let Some(request) = dispatch {
        host.dispatch_completion(request);
    }
    did_dispatch
}

/// The partial identifier immediately before the caret, used as the ranking
/// prefix. Mirrors the engine's `current_prefix` so the client tier agrees with
/// the filter the engine already applied.
fn completion_prefix(sql: &str, caret_utf8: usize) -> String {
    let caret = clamp_char_boundary(sql, caret_utf8.min(sql.len()));
    sql[..caret]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// Defense-in-depth relevance ordering over the engine's candidates:
/// prefix matches before substring matches, then Table before Column for
/// equal relevance, preserving the engine's order for ties. `sort_by` is
/// stable, so equal-rank items stay in the order the engine supplied them.
fn rank_completions(items: &mut [SqlCompletionRecord], prefix: &str) {
    let lowered = prefix.to_ascii_lowercase();
    let is_prefix = |item: &SqlCompletionRecord| {
        lowered.is_empty() || item.label.to_ascii_lowercase().starts_with(&lowered)
    };
    let kind_tier = |item: &SqlCompletionRecord| match item.kind {
        SqlCompletionKind::Table => 0u8,
        SqlCompletionKind::Column => 1,
        SqlCompletionKind::Keyword => 2,
    };
    items.sort_by(|a, b| {
        is_prefix(b)
            .cmp(&is_prefix(a))
            .then_with(|| kind_tier(a).cmp(&kind_tier(b)))
    });
}

pub fn completion_completed<H: CompletionHost>(
    host: &mut H,
    request: QueryCompletionRequest,
    result: Result<Vec<SqlCompletionRecord>, ExplorerError>,
) {
    let current = host.completion_snapshot();
    let state = host.completion_state_mut();
    if state.generation != request.generation
        || current
            .as_ref()
            .is_none_or(|snapshot| !snapshot.matches(&request))
    {
        return;
    }
    let Ok(mut items) = result else {
        state.dismiss();
        return;
    };
    let prefix = completion_prefix(&request.sql, request.caret_utf8);
    rank_completions(&mut items, &prefix);
    items.truncate(MAX_COMPLETIONS);
    if items.is_empty()
        || (!request.manual && !should_auto_trigger(&request.sql, request.caret_utf8))
    {
        state.dismiss();
        return;
    }
    state.items = items;
    state.selected_index = 0;
    state.explicit_selection = false;
    state.visible = true;
}

/// Escape routing can call this when the completion layer owns Escape.
pub fn completion_visible<H: CompletionHost>(host: &H) -> bool {
    host.completion_state().visible
}

/// Escape routing can call this when the completion layer owns Escape.
pub fn dismiss_completion<H: CompletionHost>(host: &mut H) {
    host.completion_state_mut().dismiss();
}

/// Accept the selected completion exactly as Tab/Enter does: replace the word
/// at the caret and dismiss the popup. Row activation (double-click) uses this
/// same path so keyboard and pointer acceptance cannot drift apart.
pub fn accept_selected<H: CompletionHost>(host: &mut H) {
    let state = host.completion_state();
    let Some(label) = state
        .items
        .get(state.selected_index)
        .map(|item| item.label.clone())
    else {
        return;
    };
    let model = host.query_model_mut();
    insert_completion(model.editor_edit_mut(), &label);
    dismiss_completion(host);
}

/// Handles completion keys before Rune's native text editing. Returns true
/// only when the popup consumes the event, preserving ordinary arrows/Return.
/// While an IME composition is active, all keys belong to the input method's
/// candidate picker, so the popup yields them to the editor instead.
pub fn handle_key<H: CompletionHost>(host: &mut H, event: &KeyEvent, tx: &mut Tx) -> bool {
    if host.query_model().editor.is_composing() {
        return false;
    }
    let manual = event.mods.ctrl && matches!(&event.key, Key::Text(s) if s == " ");
    if manual {
        let state = host.completion_state_mut();
        state.manual_pending = true;
        return true;
    }
    let mut accept = false;
    let consumed = {
        let state = host.completion_state_mut();
        if !state.visible {
            return false;
        }
        match &event.key {
            Key::Up | Key::Down => {
                let next = if matches!(&event.key, Key::Up) {
                    state.selected_index.checked_sub(1)
                } else {
                    (state.selected_index + 1 < visible_rows(state))
                        .then_some(state.selected_index + 1)
                };
                if let Some(index) = next {
                    state.selected_index = index;
                    state.explicit_selection = true;
                    // Swift's `scrollRowToVisible` runs on every selection
                    // move. Rune's reveal is a no-op for an already visible
                    // row, so requesting it here keeps the same behavior.
                    tx.scroll_into_view_in(COMPLETION_LIST_KEY, completion_row_key(index));
                    true
                } else {
                    false
                }
            }
            Key::Left | Key::Right => {
                state.dismiss();
                false
            }
            Key::Escape => state.dismiss(),
            // Shift+Tab belongs to focus traversal, not completion acceptance.
            Key::Tab
                if !event.mods.shift && !event.mods.cmd && !event.mods.ctrl && !event.mods.alt =>
            {
                accept = state.items.get(state.selected_index).is_some();
                accept
            }
            // An open popup owns Enter: the highlighted row (the first one by
            // default) is accepted, matching Swift's Tab/Enter behavior.
            Key::Enter if !event.mods.cmd && !event.mods.ctrl && !event.mods.alt => {
                accept = state.items.get(state.selected_index).is_some();
                accept
            }
            _ => false,
        }
    };
    if accept {
        accept_selected(host);
    }
    consumed
}

pub fn insert_completion(editor: &mut TextEdit, label: &str) {
    let text = editor.text.clone();
    let focus = clamp_char_boundary(&text, editor.focus.min(text.len()));
    let (selection_start, selection_end) = editor.range();
    let mut start = selection_start.min(focus);
    while start > 0 {
        let previous = text[..start].chars().next_back().unwrap();
        if previous.is_ascii_alphanumeric() || previous == '_' {
            start -= previous.len_utf8();
        } else {
            break;
        }
    }
    editor.set_selection(start, selection_end.max(focus));
    editor.insert(label);
}

/// Every mounted suggestion is keyboard-reachable. The model bounds the list
/// to `MAX_COMPLETIONS`; the popup scrolls to reveal the selected row.
pub fn visible_rows(state: &CompletionState) -> usize {
    state.items.len()
}

pub fn run_worker(
    api: &dyn QueryApi,
    request: &QueryCompletionRequest,
) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
    complete_request(api, request)
}

/// Panic-safe completion worker. A caught panic is delivered as a redacted
/// engine error, which `completion_completed` treats as a dismissed popup; no
/// panic payload or SQL reaches the UI or logs.
pub fn run_worker_guarded(
    api: &dyn QueryApi,
    request: &QueryCompletionRequest,
) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
    match crate::query::catch_worker_panic(|| complete_request(api, request)) {
        Ok(result) => result,
        Err(_) => Err(ExplorerError::Explorer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::query_view::{QueryConsoleHost, QueryConsoleModel};
    use crate::query::QueryExecutionRequest;
    use my_dbms_ffi::{ProfileAccessMode, QueryInput, SqlCompletionKind, TablePageRecord};
    use std::sync::Mutex;

    struct FakeApi {
        seen: Mutex<Option<(String, String, u64, Option<String>)>>,
    }
    impl QueryApi for FakeApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            _: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            Err(ExplorerError::Explorer)
        }
        fn complete_sql(
            &self,
            profile: String,
            database: String,
            sql: String,
            caret: u64,
            table: Option<String>,
        ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
            *self.seen.lock().unwrap() = Some((profile, database, caret, table));
            Ok((0..40)
                .map(|i| SqlCompletionRecord {
                    kind: SqlCompletionKind::Keyword,
                    label: format!("item{i}"),
                    detail: sql.clone(),
                })
                .collect())
        }
    }

    struct FakeHost {
        model: QueryConsoleModel,
        snapshot: Option<CompletionSnapshot>,
        dispatched: Vec<QueryCompletionRequest>,
        snapshot_calls: std::cell::Cell<usize>,
    }
    impl Default for FakeHost {
        fn default() -> Self {
            Self {
                model: QueryConsoleModel::default(),
                snapshot: Some(CompletionSnapshot {
                    context: QueryContext {
                        profile_id: "profile".into(),
                        database: "tenant".into(),
                        access_mode: ProfileAccessMode::ReadOnly,
                    },
                    tab_id: "tab-1".into(),
                    sql: "SELECT us".into(),
                    caret_utf8: 9,
                    anchor_utf8: 9,
                    active_table: Some("users".into()),
                    revision: EditorRevision::default(),
                }),
                dispatched: vec![],
                snapshot_calls: std::cell::Cell::new(0),
            }
        }
    }
    impl QueryConsoleHost for FakeHost {
        fn query_model(&self) -> &QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<QueryContext> {
            self.snapshot.as_ref().map(|s| s.context.clone())
        }
        fn dispatch_query(&mut self, _: QueryExecutionRequest) {}
        fn stop_query_worker(&mut self, _: u64) {}
        fn install_query_page(&mut self, _: TablePageRecord) {}
    }
    impl CompletionHost for FakeHost {
        fn completion_state(&self) -> &CompletionState {
            &self.model.completion
        }
        fn completion_state_mut(&mut self) -> &mut CompletionState {
            &mut self.model.completion
        }
        fn completion_snapshot(&self) -> Option<CompletionSnapshot> {
            self.snapshot_calls.set(self.snapshot_calls.get() + 1);
            self.snapshot.clone()
        }
        fn dispatch_completion(&mut self, request: QueryCompletionRequest) {
            self.dispatched.push(request);
        }
    }

    fn suggestion(label: &str) -> SqlCompletionRecord {
        SqlCompletionRecord {
            kind: SqlCompletionKind::Table,
            label: label.into(),
            detail: String::new(),
        }
    }

    fn ranked(kind: SqlCompletionKind, label: &str) -> SqlCompletionRecord {
        SqlCompletionRecord {
            kind,
            label: label.into(),
            detail: String::new(),
        }
    }

    #[test]
    fn rank_completions_prefers_prefix_then_tables_with_stable_ties() {
        let mut items = vec![
            ranked(SqlCompletionKind::Column, "contact_us"), // substring column
            ranked(SqlCompletionKind::Table, "users"),       // prefix table
            ranked(SqlCompletionKind::Column, "usage"),      // prefix column
            ranked(SqlCompletionKind::Column, "user_id"),    // prefix column (ties with usage)
            ranked(SqlCompletionKind::Table, "bus_us"),      // substring table
        ];
        rank_completions(&mut items, "us");
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            ["users", "usage", "user_id", "bus_us", "contact_us"]
        );
    }

    #[test]
    fn rank_completions_applies_kind_tier_when_every_candidate_is_a_prefix_match() {
        let mut items = vec![
            ranked(SqlCompletionKind::Column, "usage"),
            ranked(SqlCompletionKind::Table, "users"),
            ranked(SqlCompletionKind::Column, "user_id"),
            ranked(SqlCompletionKind::Table, "users_archive"),
        ];
        rank_completions(&mut items, "us");
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["users", "users_archive", "usage", "user_id"]);
    }

    #[test]
    fn idle_poll_skips_snapshot_clone_until_the_editor_revision_changes() {
        let mut host = FakeHost::default();
        poll(&mut host, 0.0, &mut Tx::default());
        assert_eq!(host.snapshot_calls.get(), 1);
        poll(&mut host, 0.05, &mut Tx::default());
        assert_eq!(
            host.snapshot_calls.get(),
            1,
            "an unchanged idle poll must not clone the editor text or ids"
        );
        host.model.editor = TextEdit::new("SELECT u");
        poll(&mut host, 0.1, &mut Tx::default());
        assert_eq!(host.snapshot_calls.get(), 2);
    }

    #[test]
    fn manual_completion_without_a_database_reports_why_it_was_dismissed() {
        let mut host = FakeHost::default();
        assert!(handle_key(
            &mut host,
            &KeyEvent {
                key: Key::Text(" ".into()),
                mods: rune::Mods {
                    ctrl: true,
                    ..Default::default()
                },
            },
            &mut Tx::default(),
        ));
        assert!(host.model.completion.manual_pending);
        host.snapshot = None;
        host.model.message = "previous message".into();

        poll(&mut host, 0.0, &mut Tx::default());

        assert_eq!(
            host.model.message,
            "Connect to a database to use SQL completion"
        );
        assert!(!host.model.completion.manual_pending);
        assert!(!host.model.completion.visible);
    }

    #[test]
    fn visible_popup_still_refreshes_the_snapshot_every_poll() {
        let mut host = FakeHost::default();
        poll(&mut host, 0.0, &mut Tx::default());
        host.model.completion.visible = true;
        poll(&mut host, 0.05, &mut Tx::default());
        assert_eq!(
            host.snapshot_calls.get(),
            2,
            "dismissal on context change must still see a fresh snapshot"
        );
    }

    #[test]
    fn word_and_dot_trigger_only_at_ascii_identifier_boundary() {
        assert!(should_auto_trigger("SELECT use", 10));
        assert!(should_auto_trigger("t.", 2));
        assert!(!should_auto_trigger("SELECT ", 7));
        assert!(!should_auto_trigger("😀", 4));
    }

    #[test]
    fn replacement_preserves_utf8_and_selected_range() {
        let mut edit = TextEdit::new("SELECT '😀'; usX");
        edit.set_selection("SELECT '😀'; ".len(), "SELECT '😀'; usX".len());
        insert_completion(&mut edit, "users");
        assert_eq!(edit.text, "SELECT '😀'; users");
        assert_eq!(edit.focus, edit.text.len());

        let mut caret = TextEdit::new("SELECT '😀'; us");
        caret.set_caret(caret.text.len());
        insert_completion(&mut caret, "users");
        assert_eq!(caret.text, "SELECT '😀'; users");
    }

    #[test]
    fn fake_api_receives_swift_compatible_utf8_caret_and_worker_bounds_the_result() {
        let api = FakeApi {
            seen: Mutex::new(None),
        };
        let request = QueryCompletionRequest {
            generation: 1,
            profile_id: "profile".into(),
            database: "tenant".into(),
            tab_id: "tab-1".into(),
            sql: "😀 SELECT".into(),
            caret_utf8: "😀 SELECT".len(),
            anchor_utf8: "😀 SELECT".len(),
            active_table: Some("users".into()),
            manual: true,
        };
        let items = run_worker(&api, &request).unwrap();
        assert_eq!(items.len(), MAX_COMPLETIONS);
        assert_eq!(
            *api.seen.lock().unwrap(),
            Some(("profile".into(), "tenant".into(), 11, Some("users".into())))
        );
    }

    #[test]
    fn completion_offset_is_clamped_to_a_utf8_boundary_before_real_api_call() {
        let api = FakeApi {
            seen: Mutex::new(None),
        };
        let sql = "😀 SELECT".to_string();
        let request = QueryCompletionRequest {
            generation: 1,
            profile_id: "profile".into(),
            database: "tenant".into(),
            tab_id: "tab-1".into(),
            caret_utf8: 2,
            anchor_utf8: 2,
            sql,
            active_table: None,
            manual: true,
        };
        let _ = run_worker(&api, &request).unwrap();
        assert_eq!(api.seen.lock().unwrap().as_ref().unwrap().2, 0);
    }

    #[test]
    fn keyboard_matrix_accepts_first_item_on_enter_and_leaves_shift_tab_to_focus() {
        let mut host = FakeHost::default();
        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.items = vec![suggestion("users"), suggestion("usage")];
        host.model.completion.visible = true;
        assert!(!handle_key(
            &mut host,
            &KeyEvent {
                key: Key::Tab,
                mods: rune::Mods {
                    shift: true,
                    ..Default::default()
                },
            },
            &mut Tx::default(),
        ));
        assert_eq!(host.model.editor.text, "SELECT us");
        assert!(host.model.completion.visible);
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Enter),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.editor.text, "SELECT users");
        assert!(!host.model.completion.visible);

        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.items = vec![suggestion("users"), suggestion("usage")];
        host.model.completion.visible = true;
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Down),
            &mut Tx::default(),
        ));
        assert!(host.model.completion.explicit_selection);
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Enter),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.editor.text, "SELECT usage");
        assert!(!host.model.completion.visible);

        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.items = vec![suggestion("users")];
        host.model.completion.visible = true;
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Tab),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.editor.text, "SELECT users");

        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.items = vec![suggestion("users")];
        host.model.completion.visible = true;
        assert!(!handle_key(
            &mut host,
            &KeyEvent::from(Key::Up),
            &mut Tx::default(),
        ));
        assert!(!handle_key(
            &mut host,
            &KeyEvent::from(Key::Right),
            &mut Tx::default(),
        ));
        assert!(!host.model.completion.visible);

        host.model.completion.items = vec![suggestion("users")];
        host.model.completion.visible = true;
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Escape),
            &mut Tx::default(),
        ));
        assert!(!host.model.completion.visible);
    }

    #[test]
    fn composing_ime_keeps_popup_keys_from_being_consumed() {
        let mut host = FakeHost::default();
        host.model.editor = TextEdit::new("SELECT us");
        host.model
            .editor
            .ime(&rune::Ime::Preedit("あ".into(), Some((3, 3)), Vec::new()));
        host.model.completion.items = vec![suggestion("users"), suggestion("usage")];
        host.model.completion.visible = true;
        host.model.completion.explicit_selection = true;

        for key in [Key::Up, Key::Down, Key::Enter, Key::Tab] {
            assert!(!handle_key(
                &mut host,
                &KeyEvent::from(key),
                &mut Tx::default(),
            ));
        }
        assert_eq!(host.model.editor.text, "SELECT us");
        assert!(host.model.completion.visible);
        assert_eq!(host.model.completion.selected_index, 0);
        assert!(host.model.completion.explicit_selection);

        host.model
            .editor
            .ime(&rune::Ime::Preedit(String::new(), None, Vec::new()));
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Down),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.completion.selected_index, 1);
    }

    #[test]
    fn double_click_accept_inserts_clicked_label_and_dismisses() {
        let mut host = FakeHost::default();
        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.items = vec![suggestion("users"), suggestion("usage")];
        host.model.completion.visible = true;

        // A double-click lands on a row that the first press already selected.
        host.model.completion.select_row(1);
        accept_selected(&mut host);

        assert_eq!(host.model.editor.text, "SELECT usage");
        assert!(!host.model.completion.visible);

        host.model.editor = TextEdit::new("SELECT us");
        host.model.completion.visible = false;
        accept_selected(&mut host);
        assert_eq!(host.model.editor.text, "SELECT us");
    }

    #[test]
    fn arrow_navigation_traverses_every_mounted_item_and_stops_at_the_edges() {
        let mut host = FakeHost::default();
        host.model.completion.items = (0..10).map(|i| suggestion(&format!("item{i}"))).collect();
        host.model.completion.visible = true;
        assert_eq!(visible_rows(&host.model.completion), 10);

        for expected in 1..10 {
            assert!(handle_key(
                &mut host,
                &KeyEvent::from(Key::Down),
                &mut Tx::default(),
            ));
            assert_eq!(host.model.completion.selected_index, expected);
        }
        assert!(!handle_key(
            &mut host,
            &KeyEvent::from(Key::Down),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.completion.selected_index, 9);

        for expected in (0..9).rev() {
            assert!(handle_key(
                &mut host,
                &KeyEvent::from(Key::Up),
                &mut Tx::default(),
            ));
            assert_eq!(host.model.completion.selected_index, expected);
        }
        assert!(!handle_key(
            &mut host,
            &KeyEvent::from(Key::Up),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.completion.selected_index, 0);
    }

    #[test]
    fn accepting_and_dismissing_still_work_after_navigating_past_row_six() {
        let mut host = FakeHost::default();
        host.model.editor = TextEdit::new("SELECT it");
        host.model.completion.items = (0..MAX_COMPLETIONS)
            .map(|index| suggestion(&format!("item{index}")))
            .collect();
        host.model.completion.visible = true;

        for _ in 0..12 {
            assert!(handle_key(
                &mut host,
                &KeyEvent::from(Key::Down),
                &mut Tx::default(),
            ));
        }
        assert_eq!(host.model.completion.selected_index, 12);
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Tab),
            &mut Tx::default(),
        ));
        assert_eq!(host.model.editor.text, "SELECT item12");
        assert!(!host.model.completion.visible);

        host.model.completion.visible = true;
        assert!(handle_key(
            &mut host,
            &KeyEvent::from(Key::Escape),
            &mut Tx::default(),
        ));
        assert!(!host.model.completion.visible);
    }

    #[test]
    fn manual_ctrl_space_bypasses_autotrigger_and_stale_text_or_tab_results_drop() {
        let mut host = FakeHost::default();
        host.snapshot.as_mut().unwrap().sql = "SELECT ".into();
        host.snapshot.as_mut().unwrap().caret_utf8 = 7;
        assert!(handle_key(
            &mut host,
            &KeyEvent {
                key: Key::Text(" ".into()),
                mods: rune::Mods {
                    ctrl: true,
                    ..Default::default()
                },
            },
            &mut Tx::default()
        ));
        let now = 10.0;
        poll(&mut host, now, &mut Tx::default());
        poll(&mut host, now + DEBOUNCE_SECONDS, &mut Tx::default());
        assert_eq!(host.dispatched.len(), 1);
        assert!(host.dispatched[0].manual);
        host.model.completion.generation = host.dispatched[0].generation;
        let request = host.dispatched[0].clone();
        host.snapshot.as_mut().unwrap().tab_id = "tab-2".into();
        completion_completed(&mut host, request, Ok(vec![suggestion("users")]));
        assert!(!host.model.completion.visible);

        host.snapshot.as_mut().unwrap().tab_id = "tab-1".into();
        let mut stale = host.dispatched[0].clone();
        stale.generation = host.model.completion.generation;
        host.snapshot.as_mut().unwrap().sql = "SELECT x".into();
        completion_completed(&mut host, stale, Ok(vec![suggestion("xray")]));
        assert!(!host.model.completion.visible);
    }

    #[test]
    fn a_caught_completion_worker_panic_returns_a_redacted_failure() {
        struct PanicApi;
        impl QueryApi for PanicApi {
            fn execute_query(
                &self,
                _: String,
                _: String,
                _: QueryInput,
            ) -> Result<TablePageRecord, ExplorerError> {
                unreachable!()
            }
            fn complete_sql(
                &self,
                _: String,
                _: String,
                _: String,
                _: u64,
                _: Option<String>,
            ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
                panic!("simulated completion panic")
            }
        }
        let request = QueryCompletionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            tab_id: "t".into(),
            sql: "SELECT ".into(),
            caret_utf8: 7,
            anchor_utf8: 7,
            active_table: None,
            manual: true,
        };
        let error = run_worker_guarded(&PanicApi, &request).unwrap_err();
        assert!(matches!(error, ExplorerError::Explorer));
    }
}
