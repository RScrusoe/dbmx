//! Rust-only engine entry point for F4 phase 1 trigger viewing.
//!
//! The records are plain Rust types, not `UniFFI` exports: the Swift ABI is
//! untouched. Fetching happens only when the app calls [`ExplorerEngine::triggers_for_table`]
//! from an explicit user action; there is no background hook, no durable cache,
//! and no path that executes trigger source text.

use std::sync::atomic::AtomicBool;

use my_dbms_connectors::triggers::TriggerList as ConnectorTriggerList;

use crate::{
    map_connector_error, profile_explorer::ProfileExplorer, ExplorerEngine, ExplorerError,
};

/// One bounded trigger definition transferred to the Rune app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TriggerRecord {
    pub name: String,
    pub event: String,
    pub timing: String,
    pub orientation: String,
    pub source: String,
    pub source_truncated: bool,
}

impl ExplorerEngine {
    /// Reads the triggers of one table, on demand, on a worker thread.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile or a failed or
    /// timed-out metadata query. D1 profiles return an empty list.
    pub fn triggers_for_table(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
        table: impl AsRef<str>,
    ) -> Result<Vec<TriggerRecord>, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let table = table.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let list = self.runtime.block_on(async {
            match &explorer {
                ProfileExplorer::MySql(mysql) => mysql.triggers_for_table(database, table).await,
                ProfileExplorer::D1(_) => Ok(ConnectorTriggerList::default()),
            }
            .map_err(|error| map_connector_error(&error))
        })?;
        Ok(trigger_records(list))
    }

    /// Cancellable variant used by the app on a context change. Cancellation
    /// yields a bounded partial list, not an error.
    ///
    /// # Errors
    ///
    /// Same stable errors as [`Self::triggers_for_table`].
    pub fn triggers_for_table_with_cancel(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
        table: impl AsRef<str>,
        cancelled: &AtomicBool,
    ) -> Result<Vec<TriggerRecord>, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let table = table.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let list = self.runtime.block_on(async {
            match &explorer {
                ProfileExplorer::MySql(mysql) => {
                    mysql
                        .triggers_for_table_with_cancel(database, table, cancelled)
                        .await
                }
                ProfileExplorer::D1(_) => Ok(ConnectorTriggerList {
                    cancelled: cancelled.load(std::sync::atomic::Ordering::Relaxed),
                    ..ConnectorTriggerList::default()
                }),
            }
            .map_err(|error| map_connector_error(&error))
        })?;
        Ok(trigger_records(list))
    }
}

/// Converts one connector list into bounded app records.
#[must_use]
pub(crate) fn trigger_records(list: ConnectorTriggerList) -> Vec<TriggerRecord> {
    list.triggers
        .into_iter()
        .map(|trigger| TriggerRecord {
            name: trigger.name,
            event: trigger.event,
            timing: trigger.timing,
            orientation: trigger.orientation,
            source: trigger.source,
            source_truncated: trigger.source_truncated,
        })
        .collect()
}

/// Test seam: parses synthetic metadata without a connection.
#[cfg(test)]
pub(crate) fn trigger_records_from_rows(
    rows: &[my_dbms_connectors::triggers::TriggerMetadataRow],
) -> Vec<TriggerRecord> {
    trigger_records(my_dbms_connectors::triggers::analyze_trigger_rows(
        rows,
        &AtomicBool::new(false),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{ConnectionProfileInput, ProfileAccessMode, ProfileEngine, ProfileTlsMode};
    use my_dbms_connectors::triggers::{
        analyze_trigger_rows, TriggerMetadataRow, MAX_TRIGGER_SOURCE_CHARS,
    };

    fn triggers_supported(engine: ProfileEngine) -> bool {
        engine != ProfileEngine::D1
    }

    fn trigger_row(
        name: &str,
        event: &str,
        timing: &str,
        orientation: &str,
        source: &str,
    ) -> TriggerMetadataRow {
        TriggerMetadataRow {
            name: Some(name.to_owned()),
            event: Some(event.to_owned()),
            timing: Some(timing.to_owned()),
            orientation: Some(orientation.to_owned()),
            source: Some(source.to_owned()),
        }
    }

    fn engine_with_d1_profile() -> (tempfile::TempDir, Arc<ExplorerEngine>, String) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(ConnectionProfileInput {
                id: "d1-triggers".to_owned(),
                name: "D1 triggers".to_owned(),
                host: String::new(),
                port: 0,
                username: String::new(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadWrite,
                tls_mode: ProfileTlsMode::Disabled,
                default_database: Some("shop1-prod".to_owned()),
                folder: None,
                engine: ProfileEngine::D1,
                d1_account_id: Some("acct-123".to_owned()),
            })
            .expect("D1 profile should save");
        (directory, engine, profile.id)
    }

    #[test]
    fn d1_is_unsupported_for_trigger_reads() {
        assert!(!triggers_supported(ProfileEngine::D1));
        assert!(triggers_supported(ProfileEngine::MySql));
    }

    #[test]
    fn empty_metadata_never_produces_a_record() {
        assert!(trigger_records_from_rows(&[]).is_empty());
    }

    #[test]
    fn bounded_metadata_crosses_the_boundary_in_order() {
        let rows = (0..200)
            .map(|index| TriggerMetadataRow {
                name: Some(format!("trg_{index:04}")),
                event: Some("UPDATE".into()),
                timing: Some("AFTER".into()),
                orientation: Some("ROW".into()),
                source: Some("SET NEW.x = 1".into()),
            })
            .collect::<Vec<_>>();
        let records = trigger_records_from_rows(&rows);
        assert_eq!(
            records.len(),
            my_dbms_connectors::triggers::MAX_TRIGGERS_PER_TABLE
        );
        assert_eq!(records[0].name, "trg_0000");
        assert!(records[0].source.contains("SET NEW.x = 1"));
    }

    #[test]
    fn zero_one_and_many_rows_cross_the_boundary_in_catalog_order() {
        assert!(trigger_records_from_rows(&[]).is_empty());

        let one = trigger_records_from_rows(&[trigger_row(
            "before_insert",
            "INSERT",
            "BEFORE",
            "ROW",
            "SET NEW.created_at = NOW()",
        )]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].name, "before_insert");
        assert_eq!(one[0].event, "INSERT");
        assert_eq!(one[0].timing, "BEFORE");
        assert_eq!(one[0].orientation, "ROW");
        assert_eq!(one[0].source, "SET NEW.created_at = NOW()");
        assert!(!one[0].source_truncated);

        let many = trigger_records_from_rows(&[
            trigger_row(
                "z_last",
                "DELETE",
                "AFTER",
                "STATEMENT",
                "DELETE FROM audit",
            ),
            trigger_row("a_first", "UPDATE", "BEFORE", "ROW", "SET NEW.x = 1"),
        ]);
        assert_eq!(many.len(), 2);
        assert_eq!(many[0].name, "z_last");
        assert_eq!(many[1].name, "a_first");
    }

    #[test]
    fn malformed_rows_are_counted_but_skipped_and_missing_fields_default() {
        let rows = vec![
            trigger_row("  ", "INSERT", "BEFORE", "ROW", "SELECT 1"),
            TriggerMetadataRow {
                name: None,
                source: Some("SELECT 2".to_owned()),
                ..TriggerMetadataRow::default()
            },
            TriggerMetadataRow {
                name: Some("no_source".to_owned()),
                source: None,
                ..TriggerMetadataRow::default()
            },
            trigger_row("blank_source", "INSERT", "BEFORE", "ROW", "   "),
            TriggerMetadataRow {
                name: Some("partial".to_owned()),
                source: Some("SELECT 3".to_owned()),
                event: None,
                timing: None,
                orientation: None,
            },
        ];
        let list = analyze_trigger_rows(&rows, &AtomicBool::new(false));
        assert_eq!(list.rows_examined, 5);
        assert!(!list.truncated);
        assert!(!list.cancelled);
        assert_eq!(list.triggers.len(), 1);
        assert_eq!(list.triggers[0].name, "partial");
        assert_eq!(list.triggers[0].event, "");
        assert_eq!(list.triggers[0].timing, "");
        assert_eq!(list.triggers[0].orientation, "");
        assert_eq!(list.triggers[0].source, "SELECT 3");
        assert!(trigger_records_from_rows(&rows)
            .iter()
            .all(|record| record.name == "partial"));
    }

    #[test]
    fn oversized_source_truncation_flag_crosses_the_boundary() {
        let source = "x".repeat(MAX_TRIGGER_SOURCE_CHARS + 50);
        let records =
            trigger_records_from_rows(&[trigger_row("huge", "INSERT", "BEFORE", "ROW", &source)]);
        assert_eq!(records.len(), 1);
        assert!(records[0].source_truncated);
        assert_eq!(records[0].source.chars().count(), MAX_TRIGGER_SOURCE_CHARS);
        assert!(records[0].source.contains("[truncated]"));
    }

    #[test]
    fn trigger_records_preserve_every_connector_field() {
        let records = trigger_records(ConnectorTriggerList {
            triggers: vec![my_dbms_connectors::triggers::TriggerRecord {
                name: "trg".to_owned(),
                event: "DELETE".to_owned(),
                timing: "AFTER".to_owned(),
                orientation: "STATEMENT".to_owned(),
                source: "DELETE FROM audit".to_owned(),
                source_truncated: true,
            }],
            rows_examined: 9,
            truncated: true,
            cancelled: true,
        });
        assert_eq!(
            records,
            vec![TriggerRecord {
                name: "trg".to_owned(),
                event: "DELETE".to_owned(),
                timing: "AFTER".to_owned(),
                orientation: "STATEMENT".to_owned(),
                source: "DELETE FROM audit".to_owned(),
                source_truncated: true,
            }]
        );
    }

    #[test]
    fn d1_profile_returns_an_empty_list_without_a_mysql_read() {
        let (_directory, engine, id) = engine_with_d1_profile();
        assert!(engine
            .triggers_for_table(&id, "tenant_a", "events")
            .expect("D1 is supported as an empty trigger list")
            .is_empty());

        let cancelled = AtomicBool::new(true);
        assert!(engine
            .triggers_for_table_with_cancel(&id, "tenant_a", "events", &cancelled)
            .expect("D1 cancellation still returns an empty list")
            .is_empty());
    }

    #[test]
    fn unknown_profile_is_rejected_before_any_trigger_read() {
        let (_directory, engine, _) = engine_with_d1_profile();
        assert!(matches!(
            engine.triggers_for_table("missing-profile", "tenant_a", "events"),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.triggers_for_table_with_cancel(
                "missing-profile",
                "tenant_a",
                "events",
                &AtomicBool::new(false),
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
    }
}
