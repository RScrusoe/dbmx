//! Bounded keyboard navigation for the mounted table sidebar.
use crate::{choose_table, State};
use rune::{Key, KeyEvent, Tx};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Recent table ownership follows the Swift `recentTablesByContext` model:
/// up to `theme::sidebar::RECENT_LIMIT` table names per profile/database, with
/// a hard cap on retained contexts.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(super) struct RecentContextHistory {
    contexts: Vec<RecentContext>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecentContext {
    #[serde(rename = "profileID")]
    profile_id: String,
    database_name: String,
    table_names: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    entries: Vec<RecentContext>,
}

const MAX_JSON_BYTES: usize = 64 * 1024;
const MAX_PERSISTED_CONTEXTS: usize = 64;

impl RecentContextHistory {
    const MAX_CONTEXTS: usize = 128;
    const MAX_TABLES_PER_CONTEXT: usize = crate::theme::sidebar::RECENT_LIMIT;

    pub(super) fn decode(json: Option<&str>) -> Option<Self> {
        let json = json?;
        if json.len() > MAX_JSON_BYTES {
            return None;
        }
        let snapshot: Snapshot = serde_json::from_str(json).ok()?;
        let mut contexts = Vec::new();
        let mut seen = HashSet::new();
        for mut context in snapshot.entries.into_iter().take(MAX_PERSISTED_CONTEXTS) {
            if !seen.insert((context.profile_id.clone(), context.database_name.clone())) {
                continue;
            }
            let mut names = HashSet::new();
            context
                .table_names
                .retain(|name| names.insert(name.clone()));
            context.table_names.truncate(Self::MAX_TABLES_PER_CONTEXT);
            contexts.push(context);
        }
        Some(Self { contexts })
    }

    fn encode(&self) -> Option<String> {
        let mut snapshot = Snapshot {
            entries: self
                .contexts
                .iter()
                .take(MAX_PERSISTED_CONTEXTS)
                .cloned()
                .collect(),
        };
        loop {
            let json = serde_json::to_string(&snapshot).ok()?;
            if json.len() <= MAX_JSON_BYTES {
                return Some(json);
            }
            snapshot.entries.pop()?;
        }
    }

    fn names(&self, profile_id: &str, database_name: &str) -> &[String] {
        self.contexts
            .iter()
            .find(|context| {
                context.profile_id == profile_id && context.database_name == database_name
            })
            .map_or(&[], |context| context.table_names.as_slice())
    }

    fn record(
        &mut self,
        profile_id: &str,
        database_name: &str,
        table_name: &str,
        catalog: Option<&[String]>,
    ) {
        let index = self.contexts.iter().position(|context| {
            context.profile_id == profile_id && context.database_name == database_name
        });
        let mut context = index
            .map(|index| self.contexts.remove(index))
            .unwrap_or_else(|| RecentContext {
                profile_id: profile_id.to_owned(),
                database_name: database_name.to_owned(),
                table_names: Vec::new(),
            });
        context.table_names.retain(|name| {
            name != table_name && catalog.is_none_or(|tables| tables.contains(name))
        });
        context.table_names.insert(0, table_name.to_owned());
        context.table_names.truncate(Self::MAX_TABLES_PER_CONTEXT);
        self.contexts.insert(0, context);
        self.contexts.truncate(Self::MAX_CONTEXTS);
    }

    pub(super) fn retain_profiles(&mut self, profile_ids: &HashSet<String>) {
        self.contexts
            .retain(|context| profile_ids.contains(&context.profile_id));
    }
}

/// Orders a table catalog for the sidebar with pinned tables first, keeping
/// both the pinned group and the remaining tables in their original order.
/// Pins are user-authored preferences, never a catalog cache.
#[allow(dead_code)] // wiring API: the host in main.rs orders the sidebar catalog with this
pub fn order_tables_with_pins(tables: Vec<String>, pinned: &HashSet<String>) -> Vec<String> {
    if pinned.is_empty() {
        return tables;
    }
    let mut pinned_tables = Vec::new();
    let mut rest = Vec::with_capacity(tables.len());
    for table in tables {
        if pinned.contains(&table) {
            pinned_tables.push(table);
        } else {
            rest.push(table);
        }
    }
    pinned_tables.extend(rest);
    pinned_tables
}

/// One level of prefix grouping (F-104). `members` keeps canonical table names;
/// `prefix` is removed only for display, never for selection, copy or export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableGroup {
    pub prefix: String,
    pub members: Vec<String>,
}

/// A sidebar catalog entry in flat (default) or grouped presentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableEntry {
    Flat(String),
    Group(TableGroup),
}

/// The first separator prefix, ending in `_`. One level only: `book_author`
/// and `book_author_history` both belong to `book_`. Names without a separator,
/// with an empty prefix, or with an empty suffix cannot be grouped.
fn group_prefix(name: &str) -> Option<&str> {
    let at = name.find('_')?;
    (at > 0 && at + 1 < name.len()).then(|| &name[..=at])
}

/// Fold names sharing a separator prefix into one-level groups. A prefix needs
/// at least `min_members` tables (never fewer than three, per F-104); otherwise
/// every member stays flat. Groups are single-level: nested prefixes remain
/// plain children of the outer group.
pub fn group_table_names(tables: &[String], min_members: usize) -> Vec<TableEntry> {
    let mut counts = std::collections::HashMap::new();
    let mut members: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    for name in tables {
        if let Some(prefix) = group_prefix(name) {
            *counts.entry(prefix).or_insert(0usize) += 1;
            members.entry(prefix).or_default().push(name.clone());
        }
    }
    let mut entries = Vec::new();
    for name in tables {
        let Some(prefix) = group_prefix(name) else {
            entries.push(TableEntry::Flat(name.clone()));
            continue;
        };
        if counts.get(prefix).copied().unwrap_or(0) < min_members.max(3) {
            entries.push(TableEntry::Flat(name.clone()));
            continue;
        }
        if let Some(group_members) = members.remove(prefix) {
            entries.push(TableEntry::Group(TableGroup {
                prefix: prefix.to_owned(),
                members: group_members,
            }));
        }
    }
    entries
}

/// Display label inside a group: the shared prefix is dropped.
#[allow(dead_code)] // wiring API: start_view.rs renders grouped child rows
pub fn group_child_label<'a>(prefix: &str, name: &'a str) -> &'a str {
    name.strip_prefix(prefix).unwrap_or(name)
}

/// Order by pins first (F-091), then optionally group. Owns nothing durable.
#[allow(dead_code)] // wiring API: for hosts that order the catalog before install
pub fn order_and_group_tables(
    tables: Vec<String>,
    pinned: &HashSet<String>,
    grouped: bool,
) -> Vec<TableEntry> {
    let ordered = order_tables_with_pins(tables, pinned);
    if grouped {
        group_table_names(&ordered, 3)
    } else {
        ordered.into_iter().map(TableEntry::Flat).collect()
    }
}

/// Catalog rows for the sidebar, recents removed. Returns all-flat entries in
/// the default mode, so the existing list and its geometry are untouched.
#[cfg(test)]
pub fn grouped_catalog_entries(state: &State) -> Vec<TableEntry> {
    catalog_entries_for(state, &recent_names(state))
}

/// [`grouped_catalog_entries`] with the recents already resolved, so a
/// caller that also needs them (the table sidebar flattens the list) scans the
/// catalog once instead of once per recent entry.
pub fn catalog_entries_for(state: &State, recent: &[String]) -> Vec<TableEntry> {
    let recent: HashSet<&str> = recent.iter().map(String::as_str).collect();
    let other: Vec<String> = crate::browse::filter_catalog(&state.tables, &state.table_search.text)
        .into_iter()
        .filter(|name| !recent.contains(name))
        .map(str::to_owned)
        .collect();
    if crate::table_sidebar_host::grouping_enabled(state) {
        group_table_names(&other, 3)
    } else {
        other.into_iter().map(TableEntry::Flat).collect()
    }
}

type SaveJob = Box<dyn FnOnce() + Send>;
#[derive(Default)]
struct SaveState {
    pending: Option<SaveJob>,
    running: bool,
}
#[derive(Default)]
struct Writer {
    state: Mutex<SaveState>,
    idle: Condvar,
}
impl Writer {
    fn schedule(self: &Arc<Self>, job: SaveJob) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = Some(job);
        if !state.running {
            state.running = true;
            let writer = Arc::clone(self);
            std::thread::spawn(move || writer.run());
        }
    }
    fn run(&self) {
        loop {
            let job = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.pending.take() {
                    Some(job) => job,
                    None => {
                        state.running = false;
                        self.idle.notify_all();
                        return;
                    }
                }
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    }
    fn flush(&self) {
        // Shutdown can spare only ~2s for a save before terminating (see Swift's
        // applicationShouldTerminate), so stop waiting instead of hanging forever.
        const DEADLINE: Duration = Duration::from_secs(2);
        let deadline = Instant::now() + DEADLINE;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.running {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _timed_out) = self
                .idle
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    }
}
fn writer() -> &'static Arc<Writer> {
    static WRITER: OnceLock<Arc<Writer>> = OnceLock::new();
    WRITER.get_or_init(|| Arc::new(Writer::default()))
}
pub(super) fn flush() {
    writer().flush();
}

pub(super) fn record_visit(state: &mut State, profile: &str, database: &str, table: &str) {
    let previous = state.recent_table_history.clone();
    let catalog = (state.profile.as_deref() == Some(profile)
        && state.database.as_deref() == Some(database))
    .then_some(state.tables.as_slice());
    state
        .recent_table_history
        .record(profile, database, table, catalog);
    if state.recent_table_history != previous {
        state.recent_table_history_revision = state.recent_table_history_revision.wrapping_add(1);
        if let Some(engine) = state.engine.clone() {
            let snapshot = state.recent_table_history.clone();
            writer().schedule(Box::new(move || {
                if let Some(json) = snapshot.encode() {
                    let _ =
                        engine.write_app_setting(crate::settings::keys::RECENT_TABLES.into(), json);
                }
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn shutdown_flush_gives_up_when_worker_never_signals() {
        let writer = Arc::new(Writer::default());
        // The worker blocks forever on a channel nobody releases, so it never
        // reaches notify_all(). flush() must still return near the 2s deadline.
        let (_keep_alive, never_released) = mpsc::channel::<()>();
        writer.schedule(Box::new(move || {
            let _ = never_released.recv();
        }));
        let started = Instant::now();
        writer.flush();
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(2),
            "flush should wait for the save window, waited {:?}",
            waited
        );
        assert!(
            waited < Duration::from_secs(5),
            "flush must give up instead of hanging forever, waited {:?}",
            waited
        );
    }

    #[test]
    fn context_recents_survive_other_database_churn_and_stay_bounded() {
        let mut history = RecentContextHistory::default();
        for table in ["a_new", "a_middle", "a_old"] {
            history.record("profile-a", "database-a", table, None);
        }
        for context in 0..100 {
            let database = format!("database-{context}");
            for index in 0..8 {
                history.record("profile-b", &database, &format!("table-{index}"), None);
            }
        }
        assert_eq!(
            history.names("profile-a", "database-a"),
            ["a_old", "a_middle", "a_new"]
        );
        assert!(history.contexts.len() <= RecentContextHistory::MAX_CONTEXTS);
        assert!(history
            .contexts
            .iter()
            .all(|context| context.table_names.len() <= crate::theme::sidebar::RECENT_LIMIT));
        assert!(history
            .contexts
            .iter()
            .any(|context| context.profile_id == "profile-a"));
    }

    #[test]
    fn swift_snapshot_decoding_is_bounded_and_rejects_malformed_input() {
        assert!(RecentContextHistory::decode(Some("not json")).is_none());
        assert!(RecentContextHistory::decode(Some(&" ".repeat(MAX_JSON_BYTES + 1))).is_none());
        assert!(RecentContextHistory::decode(Some(r#"{"entries":[{}]}"#)).is_none());
        let entry = r#"{"profileID":"p","databaseName":"d","tableNames":["a","a","b","c","d"]}"#;
        let json = format!("{{\"entries\":[{entry},{entry}]}}");
        let history = RecentContextHistory::decode(Some(&json)).unwrap();
        assert_eq!(history.names("p", "d"), ["a", "b", "c", "d"]);
        assert_eq!(history.contexts.len(), 1);
        let entries = (0..100)
            .map(|i| format!(r#"{{"profileID":"p","databaseName":"d{i}","tableNames":[]}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!("{{\"entries\":[{entries}]}}");
        assert_eq!(
            RecentContextHistory::decode(Some(&json))
                .unwrap()
                .contexts
                .len(),
            64
        );
    }

    #[test]
    fn swift_snapshot_survives_real_sqlite_reopen() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "mydbms-recent-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("state.sqlite").to_string_lossy().into_owned();
        let engine = crate::ExplorerEngine::open(path.clone()).unwrap();
        let mut history = RecentContextHistory::default();
        history.record("profile", "tenant", "old", None);
        history.record("profile", "tenant", "new", None);
        engine
            .write_app_setting(
                crate::settings::keys::RECENT_TABLES.into(),
                history.encode().unwrap(),
            )
            .unwrap();
        drop(engine);
        let engine = crate::ExplorerEngine::open(path).unwrap();
        let json = engine
            .read_app_setting(crate::settings::keys::RECENT_TABLES.into())
            .unwrap();
        let loaded = RecentContextHistory::decode(json.as_deref()).unwrap();
        assert_eq!(loaded.names("profile", "tenant"), ["new", "old"]);
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn record_prunes_missing_catalog_names_and_promotes_existing_names() {
        let mut history = RecentContextHistory::default();
        history.record("p", "d", "gone", None);
        history.record("p", "d", "kept", None);
        history.record("p", "d", "new", Some(&["kept".into(), "new".into()]));
        assert_eq!(history.names("p", "d"), ["new", "kept"]);
    }

    #[test]
    fn profile_cleanup_removes_all_owned_contexts() {
        let mut history = RecentContextHistory::default();
        history.record("deleted", "one", "first", None);
        history.record("kept", "two", "second", None);
        history.retain_profiles(&HashSet::from(["kept".to_owned()]));
        assert!(history.names("deleted", "one").is_empty());
        assert_eq!(history.names("kept", "two"), ["second"]);
    }
}

pub(super) fn recent_names(state: &State) -> Vec<String> {
    let (Some(profile), Some(database)) = (&state.profile, &state.database) else {
        return Vec::new();
    };
    // One catalog pass for every recent entry, not one per entry.
    let catalog: HashSet<&str> = state.tables.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    state
        .recent_table_history
        .names(profile, database)
        .iter()
        .filter(|table| catalog.contains(table.as_str()))
        .filter(|table| seen.insert(table.as_str()))
        .cloned()
        .take(crate::theme::sidebar::RECENT_LIMIT)
        .collect()
}

/// Recent rows precede catalog rows and each canonical table name appears once.
/// Grouping is presentation-only: the same canonical names stay in the same
/// order, so keyboard navigation and all existing callers are unaffected.
pub(super) fn visible_names(state: &State) -> Vec<String> {
    let mut names = recent_names(state);
    let mut seen: HashSet<String> = names.iter().cloned().collect();
    let catalog = catalog_entries_for(state, &names);
    names.extend(
        catalog
            .into_iter()
            .flat_map(|entry| match entry {
                TableEntry::Flat(name) => vec![name],
                TableEntry::Group(group) => group.members,
            })
            .filter(|name| seen.insert(name.clone())),
    );
    names
}

/// Rows a Page Up/Down moves the sidebar highlight, matching one screen of the
/// default catalog viewport.
const PAGE_ROWS: usize = 10;

pub(super) fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match tx.focused() {
        Some("table-sidebar-list") => {
            handle_key(state, event, tx) || handle_list_key(state, event, tx)
        }
        Some("browse-grid") => grid_table_chord(state, event, tx),
        _ => false,
    }
}

/// Option-Up/Down in the browse grid steps to the previous/next table of the
/// sidebar list. The filter value claims Option-Down and the SQL editor claims
/// Option-Up/Down, so the chord only exists while the grid owns the keyboard.
fn grid_table_chord(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let mods = event.mods;
    if !mods.alt || mods.cmd || mods.ctrl || mods.shift || mods.logo {
        return false;
    }
    let forward = match event.key {
        Key::Up => false,
        Key::Down => true,
        _ => return false,
    };
    if step_table(state, forward) {
        // Choosing a table rebuilds the browse surface; land focus back on the
        // grid once its new tree is mounted so the next chord still reaches it.
        tx.focus_when_shown("browse-grid", false);
    }
    true
}

/// Moves the open table one position in the sidebar list. Returns whether it
/// switched; the ends clamp exactly like the sidebar's own Up/Down walk.
pub(crate) fn step_table(state: &mut State, forward: bool) -> bool {
    if state.route != crate::Route::Browse || state.profile_editor.is_some() {
        return false;
    }
    let names = visible_names(state);
    if names.len() < 2 {
        return false;
    }
    let current = state
        .table
        .as_ref()
        .and_then(|table| names.iter().position(|name| name == table));
    let index = match current {
        Some(index) if forward => (index + 1).min(names.len() - 1),
        Some(index) => index.saturating_sub(1),
        None => 0,
    };
    if Some(index) == current {
        return false;
    }
    crate::choose_table(state, names[index].clone(), false);
    true
}

/// Keys only the focused list owns. The search field keeps Home/End for its
/// caret and the Menu key for its own text menu, so these never run there.
fn handle_list_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if state.route != crate::Route::Browse || state.profile_editor.is_some() {
        return false;
    }
    if crate::keybind_catalog::is_context_menu_key(event) {
        let names = visible_names(state);
        let target_name = state
            .table_sidebar_highlight
            .as_ref()
            .filter(|name| names.contains(name))
            .cloned()
            .or_else(|| state.table.clone().filter(|name| names.contains(name)));
        let Some(target_name) = target_name else {
            return false;
        };
        let Some(target) = crate::table_sidebar_host::target(state, &target_name) else {
            return false;
        };
        // Anchored to the row itself, so the menu opens under the table it acts
        // on even though no row element is focused.
        tx.popup_menu(
            crate::table_sidebar_host::menu(),
            target_name,
            move |state: &mut State, picked, tx| {
                crate::table_sidebar_host::dispatch(state, target.clone(), picked, tx);
            },
        );
        return true;
    }
    if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.shift {
        return false;
    }
    let names = visible_names(state);
    if names.is_empty() {
        return false;
    }
    let current = state
        .table_sidebar_highlight
        .as_ref()
        .and_then(|name| names.iter().position(|item| item == name));
    let index = match event.key {
        Key::Home => 0,
        Key::End => names.len() - 1,
        Key::PageUp => current
            .map(|index| index.saturating_sub(PAGE_ROWS))
            .unwrap_or(names.len() - 1),
        Key::PageDown => current
            .map(|index| (index + PAGE_ROWS).min(names.len() - 1))
            .unwrap_or(0),
        _ => return false,
    };
    state.table_sidebar_highlight = Some(names[index].clone());
    tx.scroll_into_view_in("table-sidebar-list", names[index].as_str());
    true
}

pub(super) fn on_search_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(event.key, Key::Escape) {
        // One contract for every text field: Escape first clears what the
        // field holds, then a second press releases focus to the surface.
        if !state.table_search.text.is_empty() {
            state.table_search.replace_text(String::new());
            state.table_sidebar_highlight = None;
            return true;
        }
        if state.table_sidebar_highlight.is_some() {
            state.table_sidebar_highlight = None;
            return true;
        }
        state.table_search.focused = false;
        tx.focus("browse-grid", false);
        return true;
    }
    handle_key(state, event, tx)
}

fn handle_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if state.route != crate::Route::Browse || state.profile_editor.is_some() {
        return false;
    }
    if event.mods.cmd || event.mods.ctrl || event.mods.shift {
        return false;
    }
    let names = visible_names(state);
    if names.is_empty() {
        return false;
    }
    match &event.key {
        Key::Up | Key::Down => {
            let current = state
                .table_sidebar_highlight
                .as_ref()
                .and_then(|name| names.iter().position(|item| item == name));
            let index = if matches!(&event.key, Key::Up) {
                current
                    .map(|index| index.saturating_sub(1))
                    .unwrap_or(names.len() - 1)
            } else {
                current
                    .map(|index| (index + 1).min(names.len() - 1))
                    .unwrap_or(0)
            };
            state.table_sidebar_highlight = Some(names[index].clone());
            tx.scroll_into_view_in("table-sidebar-list", names[index].as_str());
            true
        }
        Key::Enter => {
            let Some(name) = state.table_sidebar_highlight.clone() else {
                return false;
            };
            if names.iter().any(|item| item == &name) {
                choose_table(state, name, false);
                tx.focus("browse-grid", false);
                true
            } else {
                state.table_sidebar_highlight = None;
                false
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod pin_order_tests {
    use super::order_tables_with_pins;
    use std::collections::HashSet;

    #[test]
    fn pins_come_first_and_keep_relative_order() {
        let tables = vec![
            "zebra".into(),
            "alpha".into(),
            "middle".into(),
            "beta".into(),
        ];
        let pinned: HashSet<String> = ["middle".into(), "zebra".into()].into_iter().collect();
        assert_eq!(
            order_tables_with_pins(tables.clone(), &pinned),
            ["zebra", "middle", "alpha", "beta"]
        );
        assert_eq!(
            order_tables_with_pins(tables.clone(), &HashSet::new()),
            tables
        );
    }
}

#[cfg(test)]
mod grouping_tests {
    use super::*;
    use crate::table_sidebar_host::{grouping_enabled, toggle_grouping};

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn shared_prefixes_fold_into_one_level_and_keep_canonical_members() {
        let tables = names(&[
            "book_author",
            "book_publisher",
            "book_review",
            "author_notes",
            "plain",
            "_orphan",
            "trailing_",
        ]);
        let entries = group_table_names(&tables, 3);
        assert_eq!(
            entries,
            vec![
                TableEntry::Group(TableGroup {
                    prefix: "book_".into(),
                    members: names(&["book_author", "book_publisher", "book_review"]),
                }),
                TableEntry::Flat("author_notes".into()),
                TableEntry::Flat("plain".into()),
                TableEntry::Flat("_orphan".into()),
                TableEntry::Flat("trailing_".into()),
            ]
        );
        let TableEntry::Group(group) = &entries[0] else {
            panic!("first entry is a group");
        };
        assert_eq!(group_child_label(&group.prefix, "book_author"), "author");
        assert_eq!(
            group_child_label(&group.prefix, "book_publisher"),
            "publisher"
        );
    }

    #[test]
    fn nested_prefixes_stay_children_and_ambiguous_singletons_stay_flat() {
        let tables = names(&[
            "book_author",
            "book_author_history",
            "book_publisher",
            "x_one",
            "y_two",
        ]);
        let entries = group_table_names(&tables, 3);
        assert_eq!(
            entries,
            vec![
                TableEntry::Group(TableGroup {
                    prefix: "book_".into(),
                    members: names(&["book_author", "book_author_history", "book_publisher"]),
                }),
                TableEntry::Flat("x_one".into()),
                TableEntry::Flat("y_two".into()),
            ]
        );
        let TableEntry::Group(group) = &entries[0] else {
            panic!("group expected");
        };
        assert_eq!(
            group_child_label(&group.prefix, "book_author_history"),
            "author_history"
        );
        assert_eq!(
            group_table_names(&names(&["x_one", "y_two"]), 3),
            vec![
                TableEntry::Flat("x_one".into()),
                TableEntry::Flat("y_two".into())
            ]
        );
        assert_eq!(
            group_table_names(&names(&["book_author"]), 3),
            vec![TableEntry::Flat("book_author".into())]
        );
    }

    #[test]
    fn a_prefix_needs_three_members_before_it_groups() {
        let two = names(&["book_author", "book_publisher"]);
        assert_eq!(
            group_table_names(&two, 3),
            vec![
                TableEntry::Flat("book_author".into()),
                TableEntry::Flat("book_publisher".into())
            ]
        );
        let three = names(&["book_author", "book_publisher", "book_review"]);
        assert_eq!(
            group_table_names(&three, 3),
            vec![TableEntry::Group(TableGroup {
                prefix: "book_".into(),
                members: three.clone(),
            })]
        );
    }

    #[test]
    fn default_is_flat_and_toggle_switches_both_ways() {
        let mut state = State::default();
        assert!(!grouping_enabled(&state));
        state.tables = names(&["book_author", "book_publisher", "book_review", "plain"]);
        assert_eq!(
            grouped_catalog_entries(&state),
            vec![
                TableEntry::Flat("book_author".into()),
                TableEntry::Flat("book_publisher".into()),
                TableEntry::Flat("book_review".into()),
                TableEntry::Flat("plain".into())
            ]
        );
        toggle_grouping(&mut state);
        assert!(grouping_enabled(&state));
        assert_eq!(
            grouped_catalog_entries(&state),
            vec![
                TableEntry::Group(TableGroup {
                    prefix: "book_".into(),
                    members: names(&["book_author", "book_publisher", "book_review"]),
                }),
                TableEntry::Flat("plain".into())
            ]
        );
        toggle_grouping(&mut state);
        assert!(!grouping_enabled(&state));
        assert_eq!(grouped_catalog_entries(&state).len(), 4);
    }

    #[test]
    fn pins_and_recents_still_rank_ahead_of_grouped_catalog_rows() {
        let pinned = HashSet::from(["book_author".to_owned()]);
        assert_eq!(
            order_and_group_tables(
                names(&["book_publisher", "book_author", "book_review", "plain"]),
                &pinned,
                true
            ),
            vec![
                TableEntry::Group(TableGroup {
                    prefix: "book_".into(),
                    members: names(&["book_author", "book_publisher", "book_review"]),
                }),
                TableEntry::Flat("plain".into())
            ]
        );
        assert_eq!(
            order_and_group_tables(names(&["book_author", "plain"]), &pinned, false),
            vec![
                TableEntry::Flat("book_author".into()),
                TableEntry::Flat("plain".into())
            ]
        );
        let mut state = State::default();
        state.tables = names(&["book_author", "book_publisher", "book_review", "plain"]);
        state.profile = Some("p".into());
        state.database = Some("d".into());
        record_visit(&mut state, "p", "d", "book_publisher");
        toggle_grouping(&mut state);
        assert_eq!(
            recent_names(&state),
            vec!["book_publisher".to_owned()],
            "recents remain a separate, first-ranked section"
        );
        assert_eq!(
            grouped_catalog_entries(&state),
            vec![
                TableEntry::Flat("book_author".into()),
                TableEntry::Flat("book_review".into()),
                TableEntry::Flat("plain".into())
            ],
            "two remaining book_ tables stay flat under the 3+ threshold"
        );
    }
}
