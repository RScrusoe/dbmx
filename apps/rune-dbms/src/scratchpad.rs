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
        }
    }

    /// Raw copy representation; SQL NULL copies exactly `NULL`.
    pub fn copy_value(&self) -> &str {
        if self.is_null_value {
            "NULL"
        } else {
            &self.value
        }
    }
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
