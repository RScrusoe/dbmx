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
use std::sync::Arc;
use std::time::Duration;

/// Maximum retained completed runs per profile/database key.
pub const HISTORY_CAPACITY: usize = 200;
/// Hard cap on one stored SQL statement, including the truncation marker.
pub const MAX_SQL_BYTES_PER_ENTRY: usize = 64 * 1024;
/// Hard cap on SQL bytes retained across every context.
pub const MAX_TOTAL_SQL_BYTES: usize = 4 * 1024 * 1024;
/// Hard cap on retained (profile, database) contexts.
pub const MAX_HISTORY_KEYS: usize = 64;
const TRUNCATION_MARKER: &str = "… [truncated]";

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
    /// Shared so the history panel's per-row closures clone a pointer, not the
    /// SQL bytes, while every row keeps the exact stored text.
    pub sql: Arc<str>,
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
        self.sql.as_ref()
    }

    /// True when the stored SQL was shortened by [`bounded_sql`]. The marker is
    /// written only there, and a capped row always sits at the byte cap, so this
    /// stays a bounded-storage flag rather than a guess from the preview text.
    pub fn is_truncated(&self) -> bool {
        // A char-boundary cap can drop up to three bytes of the final scalar.
        const SHORTFALL: usize = 3;
        self.sql.ends_with(TRUNCATION_MARKER)
            && self.sql.len()
                >= MAX_SQL_BYTES_PER_ENTRY.saturating_sub(TRUNCATION_MARKER.len() + SHORTFALL)
    }

    /// Single-line, bounded preview for the history list. Newlines become
    /// spaces and long statements get a trailing ellipsis.
    pub fn preview(&self, max_chars: usize) -> String {
        preview_sql(self.sql.as_ref(), max_chars)
    }
}

/// Single-line, bounded preview shared by history rows and saved snippets.
pub fn preview_sql(sql: &str, max_chars: usize) -> String {
    let flat: String = sql
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let prefix: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Caps one statement on a character boundary so copy still returns exactly the
/// stored bytes and no partial scalar is produced. [`HistoryEntry::is_truncated`]
/// recognises rows this function shortened.
fn bounded_sql(sql: &str) -> Arc<str> {
    if sql.len() <= MAX_SQL_BYTES_PER_ENTRY {
        return Arc::from(sql);
    }
    let keep = MAX_SQL_BYTES_PER_ENTRY.saturating_sub(TRUNCATION_MARKER.len());
    let mut text = String::with_capacity(MAX_SQL_BYTES_PER_ENTRY);
    let mut used = 0usize;
    for character in sql.chars() {
        if used + character.len_utf8() > keep {
            break;
        }
        text.push(character);
        used += character.len_utf8();
    }
    text.push_str(TRUNCATION_MARKER);
    Arc::from(text)
}

/// A user-authored saved SQL snippet, mirrored from the persistence record.
/// Only a name and SQL text are ever held here; no keyword/abbreviation binding.
#[allow(dead_code)] // wiring API: the history/palette host in main.rs builds these from engine records
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedSnippet {
    pub id: String,
    pub name: String,
    pub sql: String,
}

#[allow(dead_code)] // wiring API: consume from the history/palette host
impl SavedSnippet {
    pub fn from_record(record: my_dbms_ffi::SavedSnippetRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            sql: record.sql,
        }
    }

    pub fn preview(&self, max_chars: usize) -> String {
        preview_sql(&self.sql, max_chars)
    }
}

/// Draft for the "Save from history" flow: the user names a statement that is
/// already visible in history. Pure data — the host owns threading and the
/// engine call.
#[allow(dead_code)] // wiring API: the "save from history" flow in main.rs uses this draft
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SnippetDraft {
    pub name: String,
    pub sql: String,
}

#[allow(dead_code)] // wiring API: consume from the "save from history" host
impl SnippetDraft {
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            name: String::new(),
            sql: sql.into(),
        }
    }

    /// First blocking problem, or `None` when the draft can be saved.
    pub fn validation_error(&self) -> Option<&'static str> {
        if self.sql.trim().is_empty() {
            return Some("There is no statement to save.");
        }
        if self.name.trim().is_empty() {
            return Some("Enter a name for this snippet.");
        }
        if self.name.trim().chars().count() > 120 {
            return Some("Snippet names must be 120 characters or fewer.");
        }
        None
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct HistoryKey {
    profile_id: String,
    database: String,
}

/// Bounded process-memory ring, one deque per (profile, database) pair. Byte
/// totals and an LRU key order keep both long statements and many tenant
/// contexts from growing without bound.
#[derive(Default)]
pub struct QueryHistory {
    by_key: HashMap<HistoryKey, VecDeque<HistoryEntry>>,
    key_lru: VecDeque<HistoryKey>,
    total_bytes: usize,
}

impl QueryHistory {
    /// Append a run as the newest entry. Count, per-entry SQL bytes, total SQL
    /// bytes and context count are all bounded; eviction drops the oldest run
    /// of the least recently written context first.
    pub fn record(&mut self, mut entry: HistoryEntry) {
        let key = HistoryKey {
            profile_id: entry.profile_id.clone(),
            database: entry.database.clone(),
        };
        entry.sql = bounded_sql(&entry.sql);
        let bytes = entry.sql.len();

        self.key_lru.retain(|candidate| candidate != &key);
        self.key_lru.push_front(key.clone());
        while self.by_key.len() >= MAX_HISTORY_KEYS && !self.by_key.contains_key(&key) {
            self.evict_oldest_context();
        }

        let runs = self.by_key.entry(key.clone()).or_default();
        runs.push_front(entry);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_until_bounded(&key);
    }

    fn evict_until_bounded(&mut self, newest: &HistoryKey) {
        loop {
            let too_many_runs = self
                .by_key
                .values()
                .any(|runs| runs.len() > HISTORY_CAPACITY);
            let too_many_bytes = self.total_bytes > MAX_TOTAL_SQL_BYTES;
            if !too_many_runs && !too_many_bytes {
                return;
            }
            let victim = self
                .key_lru
                .iter()
                .rev()
                .find(|key| {
                    *key != newest && self.by_key.get(*key).is_some_and(|runs| !runs.is_empty())
                })
                .cloned()
                .or_else(|| {
                    self.key_lru
                        .iter()
                        .rev()
                        .find(|key| self.by_key.get(*key).is_some_and(|runs| !runs.is_empty()))
                        .cloned()
                });
            let Some(victim) = victim else {
                return;
            };
            if let Some(runs) = self.by_key.get_mut(&victim) {
                if let Some(removed) = runs.pop_back() {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.sql.len());
                }
            }
        }
    }

    fn evict_oldest_context(&mut self) {
        let Some(victim) = self
            .key_lru
            .iter()
            .rev()
            .find(|key| self.by_key.contains_key(*key))
            .cloned()
        else {
            return;
        };
        if let Some(runs) = self.by_key.remove(&victim) {
            for entry in runs {
                self.total_bytes = self.total_bytes.saturating_sub(entry.sql.len());
            }
        }
        self.key_lru.retain(|key| key != &victim);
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
            sql: Arc::from(sql),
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
            .map(|entry| entry.sql.as_ref())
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
            newest.sql.as_ref(),
            format!("SELECT {}", HISTORY_CAPACITY as u64 + 4)
        );
        let oldest = history.recent("p1", "db_a").last().expect("oldest entry");
        assert_eq!(
            oldest.sql.as_ref(),
            "SELECT 5",
            "the five oldest runs were evicted"
        );
    }

    #[test]
    fn per_entry_sql_is_byte_capped_and_copy_returns_exact_stored_bytes() {
        let plain = "SELECT  'a' \nFROM t;  ";
        let mut history = QueryHistory::default();
        history.record(entry(plain, "p", "db", 1));
        let stored = history.recent("p", "db").next().expect("entry");
        assert_eq!(
            stored.copy_text(),
            plain,
            "copy stays byte-exact under the cap"
        );

        let oversized = format!("SELECT '{}'", "é".repeat(MAX_SQL_BYTES_PER_ENTRY));
        history.record(entry(&oversized, "p", "db", 2));
        let capped = history.recent("p", "db").next().expect("entry");
        assert!(capped.sql.len() <= MAX_SQL_BYTES_PER_ENTRY);
        assert!(capped.sql.ends_with(TRUNCATION_MARKER));
        assert_eq!(
            capped.copy_text(),
            capped.sql.as_ref(),
            "copy returns exactly what was stored, never a re-derived string"
        );
        assert!(capped.sql.is_char_boundary(capped.sql.len()));
    }

    #[test]
    fn is_truncated_reports_only_rows_shortened_by_the_byte_cap() {
        let mut history = QueryHistory::default();
        history.record(entry("SELECT 1", "p", "db", 1));
        let plain = history.recent("p", "db").next().expect("entry");
        assert!(!plain.is_truncated());

        let literal_marker = format!("SELECT '{}'", TRUNCATION_MARKER);
        history.record(entry(&literal_marker, "p", "db", 2));
        let marker_only = history.recent("p", "db").next().expect("entry");
        assert!(
            !marker_only.is_truncated(),
            "a marker the user typed is not a storage truncation"
        );

        let oversized = format!("SELECT '{}'", "é".repeat(MAX_SQL_BYTES_PER_ENTRY));
        history.record(entry(&oversized, "p", "db", 3));
        let capped = history.recent("p", "db").next().expect("entry");
        assert!(capped.is_truncated());
    }

    #[test]
    fn total_byte_budget_evicts_oldest_entries_before_the_count_cap() {
        let mut history = QueryHistory::default();
        let statement = "x".repeat(MAX_SQL_BYTES_PER_ENTRY - TRUNCATION_MARKER.len());
        let needed = MAX_TOTAL_SQL_BYTES / statement.len() + 2;
        for seq in 0..needed {
            history.record(entry(
                &format!("{statement}{seq:04}"),
                "p",
                "db",
                seq as u64,
            ));
        }
        assert!(history.total_bytes <= MAX_TOTAL_SQL_BYTES);
        assert!(history.len_for("p", "db") < HISTORY_CAPACITY);
        let newest = history.recent("p", "db").next().expect("newest");
        assert!(newest.sql.contains(&format!("{:04}", needed - 1)));
        let oldest = history.recent("p", "db").last().expect("oldest");
        assert!(
            !oldest.sql.contains("0000"),
            "the oldest runs were byte-evicted"
        );
    }

    #[test]
    fn context_count_is_bounded_and_drops_the_least_recently_written_key() {
        let mut history = QueryHistory::default();
        for index in 0..(MAX_HISTORY_KEYS + 5) {
            history.record(entry(
                &format!("SELECT {index}"),
                &format!("p{index}"),
                "db",
                index as u64,
            ));
        }
        assert_eq!(history.by_key.len(), MAX_HISTORY_KEYS);
        assert_eq!(history.len_for("p0", "db"), 0);
        assert_eq!(
            history.len_for(&format!("p{}", MAX_HISTORY_KEYS + 4), "db"),
            1
        );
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

    #[test]
    fn saved_snippet_mirrors_the_engine_record() {
        let snippet = SavedSnippet::from_record(my_dbms_ffi::SavedSnippetRecord {
            id: "s7".into(),
            name: "Slow orders".into(),
            sql: "SELECT * FROM orders WHERE total > 1000;".into(),
        });
        assert_eq!(snippet.id, "s7");
        assert_eq!(snippet.name, "Slow orders");
        assert_eq!(snippet.sql, "SELECT * FROM orders WHERE total > 1000;");
    }

    #[test]
    fn saved_snippet_uses_the_same_bounded_preview() {
        let snippet = SavedSnippet {
            id: "s1".into(),
            name: "Active".into(),
            sql: "SELECT 'a' \nFROM t;  ".into(),
        };
        let preview = snippet.preview(8);
        assert!(preview.chars().count() <= 8);
        assert!(!preview.contains('\n'));
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn snippet_draft_requires_name_and_sql() {
        let mut draft = SnippetDraft::new("SELECT 1;");
        assert_eq!(
            draft.validation_error(),
            Some("Enter a name for this snippet.")
        );
        draft.name = " One ".into();
        assert_eq!(
            draft.validation_error(),
            None,
            "surrounding space is trimmed only for validation"
        );
        draft.sql = "   ".into();
        assert_eq!(
            draft.validation_error(),
            Some("There is no statement to save.")
        );
        draft.sql = "SELECT 1;".into();
        draft.name = "x".repeat(121);
        assert_eq!(
            draft.validation_error(),
            Some("Snippet names must be 120 characters or fewer.")
        );
    }
}
