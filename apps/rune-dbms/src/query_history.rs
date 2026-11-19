//! Process-lifetime query run history.
//!
//! A bounded ring of completed console runs, held only in the Rune host's
//! memory. Nothing here is persisted, logged, or sent over FFI, and no
//! credential value ever enters an entry — the only SQL stored is text the
//! user already typed in the editor.
//!
//! Entries are keyed by `(profile_id, database)` rather than profile alone so
//! the "History" palette can show exactly the runs for the current connection
//! context, which is what the console displays.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

/// Maximum retained completed runs per profile/database key.
pub const HISTORY_CAPACITY: usize = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryStatus {
    Success,
    Failure,
    /// A cancelled run is fenced before its worker result can be accepted, so
    /// today's completion path only produces success or failure.
    #[allow(dead_code)]
    Cancelled,
}

impl HistoryStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Success => "Succeeded",
            Self::Failure => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// One completed console run. Deliberately carries no connection or credential
/// detail beyond the identifiers already visible in the console toolbar.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub sql: String,
    pub started_at: Duration,
    pub elapsed_ms: u64,
    pub row_count: usize,
    pub status: HistoryStatus,
    pub database: String,
    pub profile_id: String,
}

impl HistoryEntry {
    /// The exact SQL used by "Copy SQL" and "Insert into editor". Returning the
    /// stored bytes verbatim is what keeps copy byte-identical to the run.
    pub fn copy_text(&self) -> &str {
        &self.sql
    }

    /// Single-line, bounded preview for the history list. Newlines become
    /// spaces and long statements get a trailing ellipsis.
    pub fn preview(&self, max_chars: usize) -> String {
        let flat: String = self
            .sql
            .chars()
            .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
            .collect();
        if flat.chars().count() <= max_chars {
            return flat;
        }
        let prefix: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct HistoryKey {
    profile_id: String,
    database: String,
}

/// Bounded process-memory ring, one deque per (profile, database) pair.
#[derive(Default)]
pub struct QueryHistory {
    by_key: HashMap<HistoryKey, VecDeque<HistoryEntry>>,
}

impl QueryHistory {
    /// Append a run as the newest entry and evict the oldest beyond the cap.
    pub fn record(&mut self, entry: HistoryEntry) {
        let key = HistoryKey {
            profile_id: entry.profile_id.clone(),
            database: entry.database.clone(),
        };
        let runs = self.by_key.entry(key).or_default();
        runs.push_front(entry);
        while runs.len() > HISTORY_CAPACITY {
            runs.pop_back();
        }
    }

    /// Newest-first view of the runs for one connection context.
    pub fn recent<'a>(
        &'a self,
        profile_id: &str,
        database: &str,
    ) -> impl Iterator<Item = &'a HistoryEntry> + 'a {
        let key = HistoryKey {
            profile_id: profile_id.to_owned(),
            database: database.to_owned(),
        };
        self.by_key
            .get(&key)
            .into_iter()
            .flat_map(|runs| runs.iter())
    }

    #[cfg(test)]
    pub fn len_for(&self, profile_id: &str, database: &str) -> usize {
        let key = HistoryKey {
            profile_id: profile_id.to_owned(),
            database: database.to_owned(),
        };
        self.by_key.get(&key).map_or(0, VecDeque::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(sql: &str, profile_id: &str, database: &str, seq: u64) -> HistoryEntry {
        HistoryEntry {
            sql: sql.to_owned(),
            started_at: Duration::from_millis(seq),
            elapsed_ms: seq,
            row_count: seq as usize,
            status: if seq % 2 == 0 {
                HistoryStatus::Success
            } else {
                HistoryStatus::Failure
            },
            database: database.to_owned(),
            profile_id: profile_id.to_owned(),
        }
    }

    #[test]
    fn recent_entries_are_newest_first_and_isolated_per_profile_and_database() {
        let mut history = QueryHistory::default();
        history.record(entry("SELECT 1", "p1", "db_a", 1));
        history.record(entry("SELECT 2", "p1", "db_a", 2));
        history.record(entry("SELECT 3", "p2", "db_a", 3));
        history.record(entry("SELECT 4", "p1", "db_b", 4));

        let sqls: Vec<&str> = history
            .recent("p1", "db_a")
            .map(|entry| entry.sql.as_str())
            .collect();
        assert_eq!(
            sqls,
            ["SELECT 2", "SELECT 1"],
            "newest first, same context only"
        );
        assert_eq!(history.len_for("p2", "db_a"), 1);
        assert_eq!(history.len_for("p1", "db_b"), 1);
        assert_eq!(history.len_for("missing", "db_a"), 0);
    }

    #[test]
    fn ring_evicts_oldest_entries_beyond_the_cap() {
        let mut history = QueryHistory::default();
        for seq in 0..(HISTORY_CAPACITY as u64 + 5) {
            history.record(entry(&format!("SELECT {seq}"), "p1", "db_a", seq));
        }

        assert_eq!(history.len_for("p1", "db_a"), HISTORY_CAPACITY);
        let newest = history.recent("p1", "db_a").next().expect("newest entry");
        assert_eq!(
            newest.sql,
            format!("SELECT {}", HISTORY_CAPACITY as u64 + 4)
        );
        let oldest = history.recent("p1", "db_a").last().expect("oldest entry");
        assert_eq!(oldest.sql, "SELECT 5", "the five oldest runs were evicted");
    }

    #[test]
    fn copy_text_is_the_exact_stored_sql_and_preview_is_bounded() {
        let sql = "SELECT  'a' \nFROM t;  ";
        let entry = entry(sql, "p1", "db_a", 1);
        assert_eq!(
            entry.copy_text(),
            sql,
            "copy must not normalize the statement"
        );

        let preview = entry.preview(8);
        assert!(preview.chars().count() <= 8);
        assert!(!preview.contains('\n'));
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn cancelled_status_has_stable_copy() {
        let mut entry = entry("SELECT 1", "p1", "db_a", 1);
        entry.status = HistoryStatus::Cancelled;
        assert_eq!(entry.status.label(), "Cancelled");
    }
}
