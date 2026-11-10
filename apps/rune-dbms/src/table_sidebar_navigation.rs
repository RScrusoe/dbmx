//! Bounded keyboard navigation for the mounted table sidebar.
use crate::{choose_table, State};
use rune::{Key, KeyEvent, Tx};
use std::collections::HashSet;

/// Recent table ownership follows the Swift `recentTablesByContext` model:
/// three table names per profile/database, with a hard cap on retained contexts.
#[derive(Default, Debug)]
pub(super) struct RecentContextHistory {
    contexts: Vec<RecentContext>,
}

#[derive(Debug)]
struct RecentContext {
    profile_id: String,
    database_name: String,
    table_names: Vec<String>,
}

impl RecentContextHistory {
    const MAX_CONTEXTS: usize = 128;
    const MAX_TABLES_PER_CONTEXT: usize = 3;

    fn names(&self, profile_id: &str, database_name: &str) -> &[String] {
        self.contexts
            .iter()
            .find(|context| {
                context.profile_id == profile_id && context.database_name == database_name
            })
            .map_or(&[], |context| context.table_names.as_slice())
    }

    fn record(&mut self, profile_id: &str, database_name: &str, table_name: &str) {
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
        context.table_names.retain(|name| name != table_name);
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

pub(super) fn record_visit(state: &mut State, profile: &str, database: &str, table: &str) {
    state.recent_table_history.record(profile, database, table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_recents_survive_other_database_churn_and_stay_bounded() {
        let mut history = RecentContextHistory::default();
        for table in ["a_new", "a_middle", "a_old"] {
            history.record("profile-a", "database-a", table);
        }
        for context in 0..100 {
            let database = format!("database-{context}");
            for index in 0..8 {
                history.record("profile-b", &database, &format!("table-{index}"));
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
            .all(|context| context.table_names.len() <= 3));
        assert!(history
            .contexts
            .iter()
            .any(|context| context.profile_id == "profile-a"));
    }

    #[test]
    fn profile_cleanup_removes_all_owned_contexts() {
        let mut history = RecentContextHistory::default();
        history.record("deleted", "one", "first");
        history.record("kept", "two", "second");
        history.retain_profiles(&HashSet::from(["kept".to_owned()]));
        assert!(history.names("deleted", "one").is_empty());
        assert_eq!(history.names("kept", "two"), ["second"]);
    }
}

pub(super) fn recent_names(state: &State) -> Vec<String> {
    let (Some(profile), Some(database)) = (&state.profile, &state.database) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    state
        .recent_table_history
        .names(profile, database)
        .iter()
        .filter(|table| state.tables.iter().any(|candidate| candidate == *table))
        .filter(|table| seen.insert(table.as_str()))
        .cloned()
        .take(3)
        .collect()
}

/// Recent rows precede catalog rows and each canonical table name appears once.
pub(super) fn visible_names(state: &State) -> Vec<String> {
    let mut names = recent_names(state);
    let mut seen: HashSet<String> = names.iter().cloned().collect();
    names.extend(
        crate::browse::filter_catalog(&state.tables, &state.table_search.text)
            .into_iter()
            .filter(|name| seen.insert((*name).to_owned()))
            .map(str::to_owned),
    );
    names
}

pub(super) fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if !matches!(tx.focused(), Some("table-sidebar-list")) {
        return false;
    }
    handle_key(state, event, tx)
}

pub(super) fn on_search_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(event.key, Key::Escape) {
        return crate::route_escape(state, tx.focused());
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
                true
            } else {
                state.table_sidebar_highlight = None;
                false
            }
        }
        _ => false,
    }
}
