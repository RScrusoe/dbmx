//! Process-only evidence captured from bounded table pages.
//!
//! This is the Rune-side model for Swift's `InvestigationScratchpad`. It owns
//! no persistence, clipboard, or database behavior. The host may project a
//! capture from the current page, then use `locate_row` after navigating back
//! to the entry's table.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCRATCHPAD_CAPACITY: usize = 50;

static NEXT_ENTRY_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque identity used to promote an existing capture without duplicating it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ScratchpadEntryId(u64);

impl ScratchpadEntryId {
    fn next() -> Self {
        Self(NEXT_ENTRY_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScratchpadPrimaryKeyValue {
    pub column: String,
    /// Canonical display value, matching Swift's typed-cell `displayText`.
    pub value: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScratchpadProvenance {
    pub profile_id: String,
    pub database_name: String,
    /// Ordered, complete primary-key identity. Empty means no usable PK.
    pub primary_key_values: Vec<ScratchpadPrimaryKeyValue>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScratchpadEntry {
    pub id: ScratchpadEntryId,
    pub table_name: String,
    pub column_name: String,
    /// Raw cell text. NULL is represented by empty text plus `is_null_value`.
    pub value: String,
    pub is_null_value: bool,
    /// Unix epoch milliseconds, captured at creation.
    pub captured_at_millis: u128,
    pub provenance: ScratchpadProvenance,
    /// Ad-hoc SQL result capture: there is no table to navigate back to, so
    /// the panel must never switch tables for this entry.
    pub sql_result_source: bool,
}

impl ScratchpadEntry {
    /// Captures a raw cell and its row's ordered primary-key components.
    /// Missing key-cell indices are omitted, as in the Swift `compactMap`.
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        table_name: impl Into<String>,
        column_name: impl Into<String>,
        raw_value: Option<&str>,
        profile_id: impl Into<String>,
        database_name: impl Into<String>,
        primary_key_columns: &[(usize, String)],
        row_values: &[Option<String>],
    ) -> Self {
        let primary_key_values = primary_key_columns
            .iter()
            .filter_map(|(index, column)| {
                row_values
                    .get(*index)
                    .map(|value| ScratchpadPrimaryKeyValue {
                        column: column.clone(),
                        value: value.as_deref().unwrap_or("NULL").to_owned(),
                    })
            })
            .collect();
        let captured_at_millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            id: ScratchpadEntryId::next(),
            table_name: table_name.into(),
            column_name: column_name.into(),
            value: raw_value.unwrap_or_default().to_owned(),
            is_null_value: raw_value.is_none(),
            captured_at_millis,
            provenance: ScratchpadProvenance {
                profile_id: profile_id.into(),
                database_name: database_name.into(),
                primary_key_values,
            },
            sql_result_source: false,
        }
    }

    /// Captures a SQL result cell. The synthetic table label is display-only:
    /// `sql_result_source` keeps navigation in the retained SQL result grid,
    /// never in a browse table. The ordered key values and the captured cell
    /// are the stable identity used to find that same row again.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_sql_result(
        table_name: impl Into<String>,
        column_name: impl Into<String>,
        raw_value: Option<&str>,
        profile_id: impl Into<String>,
        database_name: impl Into<String>,
        primary_key_columns: &[(usize, String)],
        row_values: &[Option<String>],
    ) -> Self {
        let mut entry = Self::capture(
            table_name,
            column_name,
            raw_value,
            profile_id,
            database_name,
            primary_key_columns,
            row_values,
        );
        entry.sql_result_source = true;
        entry
    }

    /// Logical identity of a captured SQL result row. It holds no page index,
    /// generation or result ordering, so it stays valid across result installs
    /// as long as the same row is still retained.
    pub fn sql_result_identity(&self) -> Option<SqlResultRowIdentity> {
        if !self.sql_result_source || self.provenance.primary_key_values.is_empty() {
            return None;
        }
        Some(SqlResultRowIdentity {
            profile_id: self.provenance.profile_id.clone(),
            database_name: self.provenance.database_name.clone(),
            primary_key_values: self.provenance.primary_key_values.clone(),
        })
    }

    /// Copyable primary-key equality clause for a SQL result capture. Kept as
    /// the locator form hosts can offer alongside genuine row navigation.
    #[allow(dead_code)]
    pub fn primary_key_clause(&self) -> Option<String> {
        if self.provenance.primary_key_values.is_empty() {
            return None;
        }
        Some(
            self.provenance
                .primary_key_values
                .iter()
                .map(|key| {
                    format!(
                        "`{}` = '{}'",
                        key.column.replace('`', "``"),
                        key.value.replace('\\', "\\\\").replace('\'', "''")
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND "),
        )
    }

    /// Raw copy representation; SQL NULL copies exactly `NULL`. A SQL result
    /// capture copies the captured field, like every other entry. Its primary
    /// key is navigation identity, not a substitute for the copied value.
    pub fn copy_value(&self) -> &str {
        if self.is_null_value {
            "NULL"
        } else {
            &self.value
        }
    }
}

/// Stable logical identity of a captured SQL result row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SqlResultRowIdentity {
    pub profile_id: String,
    pub database_name: String,
    /// Ordered, complete primary-key identity captured with the cell.
    pub primary_key_values: Vec<ScratchpadPrimaryKeyValue>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvestigationScratchpad {
    /// Newest first; never serialized or persisted by this model.
    entries: Vec<ScratchpadEntry>,
}

impl InvestigationScratchpad {
    /// Read-only projection: mutations must preserve the Swift capacity invariant.
    pub fn entries(&self) -> &[ScratchpadEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Promotes `entry` and removes any prior entry with the same stable ID.
    /// Returns the oldest entry evicted when a new ID arrives at capacity.
    pub fn add(&mut self, entry: ScratchpadEntry) -> Option<ScratchpadEntry> {
        let already_present = self.entries.iter().any(|existing| existing.id == entry.id);
        let evicted = if self.entries.len() >= SCRATCHPAD_CAPACITY && !already_present {
            self.entries.last().cloned()
        } else {
            None
        };
        self.entries.retain(|existing| existing.id != entry.id);
        self.entries.insert(0, entry);
        self.entries.truncate(SCRATCHPAD_CAPACITY);
        evicted
    }

    pub fn remove(&mut self, id: ScratchpadEntryId) {
        self.entries.retain(|entry| entry.id != id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScratchpadRowLocation {
    /// Matching PK row exists in the currently retained page.
    SelectedRow(usize),
    /// Row is not present; caller can apply these PK equalities to locate it.
    PrimaryKeyFilters(Vec<ScratchpadPrimaryKeyValue>),
    /// Entries without a primary key degrade to plain text navigation.
    Unlocatable,
}

/// Locate an entry within one retained page using column names and canonical
/// display values. `None` cells compare as the Swift spelling `"NULL"`.
pub fn locate_row(
    entry: &ScratchpadEntry,
    current_table: &str,
    columns: &[String],
    rows: &[Vec<Option<String>>],
) -> ScratchpadRowLocation {
    let keys = &entry.provenance.primary_key_values;
    if keys.is_empty() {
        return ScratchpadRowLocation::Unlocatable;
    }
    if current_table == entry.table_name {
        let indexes: Option<Vec<usize>> = keys
            .iter()
            .map(|key| columns.iter().position(|column| column == &key.column))
            .collect();
        if let Some(indexes) = indexes {
            if let Some(row_index) = rows.iter().position(|row| {
                indexes.iter().zip(keys).all(|(index, key)| {
                    row.get(*index)
                        .map(|value| value.as_deref().unwrap_or("NULL"))
                        == Some(key.value.as_str())
                })
            }) {
                return ScratchpadRowLocation::SelectedRow(row_index);
            }
        }
    }
    ScratchpadRowLocation::PrimaryKeyFilters(keys.clone())
}

/// Find a captured SQL result row in the currently retained result page. No SQL
/// is re-run and no row ordinal is trusted: the ordered key values plus the
/// captured cell value must still identify the same row in the same context.
pub fn locate_sql_result_row(
    entry: &ScratchpadEntry,
    current_profile: Option<&str>,
    current_database: Option<&str>,
    columns: &[String],
    rows: &[Vec<Option<String>>],
) -> Option<usize> {
    let identity = entry.sql_result_identity()?;
    if current_profile != Some(identity.profile_id.as_str())
        || current_database != Some(identity.database_name.as_str())
    {
        return None;
    }
    let key_indexes: Option<Vec<usize>> = identity
        .primary_key_values
        .iter()
        .map(|key| columns.iter().position(|column| column == &key.column))
        .collect();
    let key_indexes = key_indexes?;
    let captured_column = columns
        .iter()
        .position(|column| column == &entry.column_name)?;
    let captured_value = if entry.is_null_value {
        "NULL"
    } else {
        entry.value.as_str()
    };
    rows.iter().position(|row| {
        key_indexes
            .iter()
            .zip(&identity.primary_key_values)
            .all(|(index, key)| {
                row.get(*index)
                    .map(|value| value.as_deref().unwrap_or("NULL"))
                    == Some(key.value.as_str())
            })
            && row
                .get(captured_column)
                .map(|value| value.as_deref().unwrap_or("NULL"))
                == Some(captured_value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(value: &str) -> ScratchpadEntry {
        ScratchpadEntry::capture(
            "events",
            "status",
            Some(value),
            "profile-1",
            "tenant-a",
            &[(0, "tenant_id".into()), (1, "event_id".into())],
            &[Some("t-1".into()), Some("42".into()), Some(value.into())],
        )
    }

    #[test]
    fn sql_result_capture_copies_the_captured_field_and_keeps_a_row_identity() {
        let sql = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "status",
            Some("paid"),
            "profile-1",
            "tenant-a",
            &[(0, "tenant_id".into()), (1, "event_id".into())],
            &[Some("t-1".into()), Some("42".into()), Some("paid".into())],
        );
        assert!(sql.sql_result_source);
        assert!(!entry("paid").sql_result_source);
        assert_eq!(sql.copy_value(), "paid", "Copy yields the captured field");
        assert_eq!(entry("paid").copy_value(), "paid");
        assert_eq!(
            sql.primary_key_clause().as_deref(),
            Some("`tenant_id` = 't-1' AND `event_id` = '42'")
        );
        assert_eq!(
            sql.sql_result_identity(),
            Some(SqlResultRowIdentity {
                profile_id: "profile-1".into(),
                database_name: "tenant-a".into(),
                primary_key_values: vec![
                    ScratchpadPrimaryKeyValue {
                        column: "tenant_id".into(),
                        value: "t-1".into(),
                    },
                    ScratchpadPrimaryKeyValue {
                        column: "event_id".into(),
                        value: "42".into(),
                    },
                ],
            })
        );
        let no_key = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "status",
            Some("paid"),
            "profile-1",
            "tenant-a",
            &[],
            &[],
        );
        assert_eq!(no_key.copy_value(), "paid");
        assert!(no_key.primary_key_clause().is_none());
        assert!(no_key.sql_result_identity().is_none());
        assert!(entry("paid").sql_result_identity().is_none());
    }

    #[test]
    fn primary_key_clause_escapes_identifiers_and_quotes() {
        let sql = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "name",
            Some("x"),
            "p",
            "d",
            &[(0, "we`ird".into())],
            &[Some("O'Brien\\x".into())],
        );
        assert_eq!(sql.copy_value(), "x");
        assert_eq!(
            sql.primary_key_clause().as_deref(),
            Some("`we``ird` = 'O''Brien\\\\x'")
        );
    }

    #[test]
    fn sql_result_locator_reuses_the_captured_row_identity_without_sql() {
        let sql = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "status",
            Some("paid"),
            "profile-1",
            "tenant-a",
            &[(0, "tenant_id".into()), (1, "event_id".into())],
            &[Some("t-1".into()), Some("42".into()), Some("paid".into())],
        );
        let columns = vec!["tenant_id".into(), "event_id".into(), "status".into()];
        let rows = vec![
            vec![Some("t-1".into()), Some("41".into()), Some("paid".into())],
            vec![Some("t-1".into()), Some("42".into()), Some("paid".into())],
            vec![Some("t-2".into()), Some("42".into()), Some("paid".into())],
        ];
        assert_eq!(
            locate_sql_result_row(&sql, Some("profile-1"), Some("tenant-a"), &columns, &rows),
            Some(1)
        );
        assert_eq!(
            locate_sql_result_row(&sql, Some("profile-1"), Some("other-db"), &columns, &rows),
            None,
            "the same key in another database is not the captured row"
        );
        let changed = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mut row = row.clone();
                if index == 1 {
                    row[2] = Some("refunded".into());
                }
                row
            })
            .collect::<Vec<_>>();
        assert_eq!(
            locate_sql_result_row(
                &sql,
                Some("profile-1"),
                Some("tenant-a"),
                &columns,
                &changed
            ),
            None,
            "the captured cell must still match the located row"
        );
    }

    #[test]
    fn newest_first_and_same_identity_is_promoted_without_duplicate() {
        let mut pad = InvestigationScratchpad::default();
        let mut old = entry("old");
        let newest = entry("new");
        pad.add(old.clone());
        pad.add(newest);
        assert_eq!(
            pad.entries
                .iter()
                .map(|item| item.value.as_str())
                .collect::<Vec<_>>(),
            ["new", "old"]
        );
        old.value = "updated".into();
        pad.add(old);
        assert_eq!(pad.len(), 2);
        assert_eq!(pad.entries[0].value, "updated");
        assert_eq!(pad.entries[1].value, "new");
    }

    #[test]
    fn capacity_is_fifty_and_oldest_is_evicted() {
        let mut pad = InvestigationScratchpad::default();
        for index in 0..(SCRATCHPAD_CAPACITY + 10) {
            pad.add(entry(&index.to_string()));
        }
        assert_eq!(pad.len(), SCRATCHPAD_CAPACITY);
        assert_eq!(pad.entries.first().unwrap().value, "59");
        assert_eq!(pad.entries.last().unwrap().value, "10");
    }

    #[test]
    fn reports_eviction_but_not_when_promoting_an_existing_identity() {
        let mut pad = InvestigationScratchpad::default();
        let first = entry("first");
        for index in 0..SCRATCHPAD_CAPACITY - 1 {
            pad.add(entry(&index.to_string()));
        }
        pad.add(first.clone());
        assert!(pad.add(first).is_none());
        let evicted = pad.add(entry("last")).unwrap();
        assert_eq!(evicted.value, "0");
    }

    #[test]
    fn capture_preserves_context_ordered_composite_pk_and_null_copy() {
        let value = ScratchpadEntry::capture(
            "events",
            "note",
            None,
            "p1",
            "tenant",
            &[(1, "region".into()), (0, "id".into())],
            &[Some("8".into()), None],
        );
        assert!(value.is_null_value);
        assert_eq!(value.value, "");
        assert_eq!(value.copy_value(), "NULL");
        assert_eq!(value.provenance.profile_id, "p1");
        assert_eq!(value.provenance.database_name, "tenant");
        assert_eq!(
            value.provenance.primary_key_values,
            vec![
                ScratchpadPrimaryKeyValue {
                    column: "region".into(),
                    value: "NULL".into()
                },
                ScratchpadPrimaryKeyValue {
                    column: "id".into(),
                    value: "8".into()
                },
            ]
        );
    }

    #[test]
    fn locator_selects_composite_pk_row_in_retained_page() {
        let value = entry("captured");
        let columns = vec!["status".into(), "event_id".into(), "tenant_id".into()];
        let rows = vec![
            vec![Some("ok".into()), Some("41".into()), Some("t-1".into())],
            vec![
                Some("captured".into()),
                Some("42".into()),
                Some("t-1".into()),
            ],
        ];
        assert_eq!(
            locate_row(&value, "events", &columns, &rows),
            ScratchpadRowLocation::SelectedRow(1)
        );
    }

    #[test]
    fn locator_matches_null_pk_and_falls_back_to_filters_or_plain_text() {
        let null_entry = ScratchpadEntry::capture(
            "events",
            "status",
            Some("x"),
            "p",
            "d",
            &[(0, "id".into())],
            &[None],
        );
        assert_eq!(
            locate_row(&null_entry, "events", &["id".into()], &[vec![None]]),
            ScratchpadRowLocation::SelectedRow(0)
        );
        assert_eq!(
            locate_row(&null_entry, "elsewhere", &[], &[]),
            ScratchpadRowLocation::PrimaryKeyFilters(
                null_entry.provenance.primary_key_values.clone()
            )
        );
        let no_pk = ScratchpadEntry::capture("events", "status", Some("x"), "p", "d", &[], &[]);
        assert_eq!(
            locate_row(&no_pk, "events", &[], &[]),
            ScratchpadRowLocation::Unlocatable
        );
    }

    #[test]
    fn remove_and_clear_are_value_only_operations() {
        let mut pad = InvestigationScratchpad::default();
        let item = entry("x");
        let id = item.id;
        pad.add(item);
        pad.add(entry("y"));
        pad.remove(id);
        assert_eq!(pad.len(), 1);
        pad.clear();
        assert!(pad.is_empty());
    }
}
