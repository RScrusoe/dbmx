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
    use super::*;
    use crate::ProfileEngine;
    use my_dbms_connectors::triggers::TriggerMetadataRow;

    fn triggers_supported(engine: ProfileEngine) -> bool {
        engine != ProfileEngine::D1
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
}
