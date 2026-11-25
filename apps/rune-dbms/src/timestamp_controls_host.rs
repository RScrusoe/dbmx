//! Process-only per-table timestamp display overrides and mounted popup data.

use crate::{settings::TimestampDisplayMode, timestamp_host};
use my_dbms_ffi::TableColumnRecord;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColumnKey {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub column: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableIdentity {
    pub profile_id: String,
    pub database: String,
    pub table: String,
}

pub type Overrides = HashMap<ColumnKey, TimestampDisplayMode>;

pub fn browse_projection_is_current(
    captured_tab: Option<&str>,
    current_tab: Option<&str>,
    captured_page_generation: u64,
    current_page_generation: u64,
    captured_columns: &[TableColumnRecord],
    current_columns: &[TableColumnRecord],
) -> bool {
    captured_tab == current_tab
        && captured_page_generation == current_page_generation
        && captured_columns == current_columns
}

pub fn key(identity: &TableIdentity, column: &str) -> ColumnKey {
    ColumnKey {
        profile_id: identity.profile_id.clone(),
        database: identity.database.clone(),
        table: identity.table.clone(),
        column: column.to_owned(),
    }
}

pub fn set(
    overrides: &mut Overrides,
    identity: &TableIdentity,
    column: &str,
    mode: Option<TimestampDisplayMode>,
) {
    let key = key(identity, column);
    if let Some(mode) = mode {
        overrides.insert(key, mode);
    } else {
        overrides.remove(&key);
    }
}

pub fn column_modes(
    columns: &[TableColumnRecord],
    identity: Option<&TableIdentity>,
    overrides: &Overrides,
    default: TimestampDisplayMode,
) -> Vec<TimestampDisplayMode> {
    columns
        .iter()
        .map(|column| {
            if !timestamp_host::is_timestamp_type(&column.data_type) {
                return TimestampDisplayMode::Raw;
            }
            identity
                .and_then(|identity| overrides.get(&key(identity, &column.name)).copied())
                .unwrap_or(default)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(table: &str) -> TableIdentity {
        TableIdentity {
            profile_id: "profile-a".into(),
            database: "tenant-a".into(),
            table: table.into(),
        }
    }

    fn columns() -> Vec<TableColumnRecord> {
        vec![
            TableColumnRecord {
                name: "created_at".into(),
                data_type: "datetime".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "label".into(),
                data_type: "varchar".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    #[test]
    fn override_and_global_reset_are_scoped_to_profile_database_table_column() {
        let mut overrides = Overrides::new();
        let table = identity("events");
        set(
            &mut overrides,
            &table,
            "created_at",
            Some(TimestampDisplayMode::Raw),
        );
        assert_eq!(
            column_modes(
                &columns(),
                Some(&table),
                &overrides,
                TimestampDisplayMode::Relative
            ),
            vec![TimestampDisplayMode::Raw, TimestampDisplayMode::Raw]
        );
        assert_eq!(
            column_modes(
                &columns(),
                Some(&identity("users")),
                &overrides,
                TimestampDisplayMode::Utc
            )[0],
            TimestampDisplayMode::Utc
        );
        let other_profile = TableIdentity {
            profile_id: "profile-b".into(),
            database: "tenant-a".into(),
            table: "events".into(),
        };
        assert_eq!(
            column_modes(
                &columns(),
                Some(&other_profile),
                &overrides,
                TimestampDisplayMode::Utc
            )[0],
            TimestampDisplayMode::Utc
        );
        set(&mut overrides, &table, "created_at", None);
        assert_eq!(
            column_modes(
                &columns(),
                Some(&table),
                &overrides,
                TimestampDisplayMode::Local
            )[0],
            TimestampDisplayMode::Local
        );
        assert!(overrides.is_empty());
    }

    #[test]
    fn browse_projection_rejects_stale_tab_page_and_schema_results() {
        let columns = columns();
        assert!(browse_projection_is_current(
            Some("tab-a"),
            Some("tab-a"),
            7,
            7,
            &columns,
            &columns,
        ));
        assert!(!browse_projection_is_current(
            Some("tab-a"),
            Some("tab-b"),
            7,
            7,
            &columns,
            &columns,
        ));
        assert!(!browse_projection_is_current(
            Some("tab-a"),
            Some("tab-a"),
            7,
            8,
            &columns,
            &columns,
        ));
        let mut changed_schema = columns.clone();
        changed_schema[0].data_type = "date".into();
        assert!(!browse_projection_is_current(
            Some("tab-a"),
            Some("tab-a"),
            7,
            7,
            &columns,
            &changed_schema,
        ));
    }

    #[test]
    fn column_modes_merge_overrides_with_globals_across_stale_identities_and_resets() {
        let mixed = vec![
            TableColumnRecord {
                name: "created_at".into(),
                data_type: "datetime".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "updated_at".into(),
                data_type: "TIMESTAMP(6)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "event_date".into(),
                data_type: "date".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "elapsed".into(),
                data_type: "time".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "label".into(),
                data_type: "varchar".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let current = identity("events");
        let mut overrides = Overrides::new();

        assert_eq!(
            column_modes(
                &mixed,
                Some(&current),
                &overrides,
                TimestampDisplayMode::Utc
            ),
            vec![
                TimestampDisplayMode::Utc,
                TimestampDisplayMode::Utc,
                TimestampDisplayMode::Utc,
                TimestampDisplayMode::Raw,
                TimestampDisplayMode::Raw,
            ]
        );

        set(
            &mut overrides,
            &current,
            "updated_at",
            Some(TimestampDisplayMode::Local),
        );
        let merged = vec![
            TimestampDisplayMode::Utc,
            TimestampDisplayMode::Local,
            TimestampDisplayMode::Utc,
            TimestampDisplayMode::Raw,
            TimestampDisplayMode::Raw,
        ];
        assert_eq!(
            column_modes(
                &mixed,
                Some(&current),
                &overrides,
                TimestampDisplayMode::Utc
            ),
            merged
        );

        let stale_table = identity("users");
        let stale_profile = TableIdentity {
            profile_id: "profile-b".into(),
            ..identity("events")
        };
        let stale_database = TableIdentity {
            database: "tenant-b".into(),
            ..identity("events")
        };
        for stale in [&stale_table, &stale_profile, &stale_database] {
            assert_eq!(
                column_modes(&mixed, Some(stale), &overrides, TimestampDisplayMode::Utc)[1],
                TimestampDisplayMode::Utc
            );
        }
        assert_eq!(
            column_modes(&mixed, None, &overrides, TimestampDisplayMode::Utc)[1],
            TimestampDisplayMode::Utc
        );

        let captured = mixed.clone();
        let mut changed_schema = mixed.clone();
        changed_schema[0].data_type = "varchar".into();
        let stale_projections = [
            !browse_projection_is_current(Some("tab-a"), Some("tab-b"), 7, 7, &mixed, &captured),
            !browse_projection_is_current(Some("tab-a"), Some("tab-a"), 7, 8, &mixed, &captured),
            !browse_projection_is_current(
                Some("tab-a"),
                Some("tab-a"),
                7,
                7,
                &mixed,
                &changed_schema,
            ),
        ];
        assert_eq!(stale_projections, [true, true, true]);
        assert_eq!(
            column_modes(
                &mixed,
                Some(&current),
                &overrides,
                TimestampDisplayMode::Utc
            ),
            merged
        );

        set(&mut overrides, &current, "updated_at", None);
        assert_eq!(
            column_modes(
                &mixed,
                Some(&current),
                &overrides,
                TimestampDisplayMode::Relative
            ),
            vec![
                TimestampDisplayMode::Relative,
                TimestampDisplayMode::Relative,
                TimestampDisplayMode::Relative,
                TimestampDisplayMode::Raw,
                TimestampDisplayMode::Raw,
            ]
        );

        set(
            &mut overrides,
            &current,
            "updated_at",
            Some(TimestampDisplayMode::Raw),
        );
        set(
            &mut overrides,
            &current,
            "label",
            Some(TimestampDisplayMode::Utc),
        );
        assert_eq!(
            column_modes(
                &mixed,
                Some(&current),
                &overrides,
                TimestampDisplayMode::Relative
            ),
            vec![
                TimestampDisplayMode::Relative,
                TimestampDisplayMode::Raw,
                TimestampDisplayMode::Relative,
                TimestampDisplayMode::Raw,
                TimestampDisplayMode::Raw,
            ]
        );
    }
}
