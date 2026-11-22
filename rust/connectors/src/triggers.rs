//! Bounded, read-only trigger metadata for one table in the current database.
//!
//! F4 phase 1: a single bounded `information_schema.TRIGGERS` read returns the
//! source of the triggers attached to one table. Nothing is cached to disk, no
//! DDL is issued, and the source text is copy-only. A second phase (views,
//! routines, events by name) is deliberately out of scope here.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    complete_diagnostic, diagnostics::DiagnosticDetails, map_sqlx_error, query_is_read_only,
    validate_identifier, ConnectorError, MySqlExplorer,
};

/// Hard cap on trigger rows returned for one table.
pub const MAX_TRIGGERS_PER_TABLE: usize = 100;
/// Hard cap on one trigger's source text.
pub const MAX_TRIGGER_SOURCE_CHARS: usize = 64 * 1024;
const MAX_TRIGGER_NAME_CHARS: usize = 128;
const MAX_EVENT_CHARS: usize = 32;
const MAX_TIMING_CHARS: usize = 16;
const MAX_ORIENTATION_CHARS: usize = 16;
const TRUNCATION_MARKER: &str = "… [truncated]";

/// The only statement this entry point executes. Validated against the same
/// read-only policy used for read-only profiles before every run; both
/// identifiers are bound parameters, never interpolated into the SQL text.
pub const TRIGGERS_SQL: &str = "SELECT CAST(trigger_name AS CHAR), \
         CAST(event_manipulation AS CHAR), CAST(action_timing AS CHAR), \
         CAST(action_orientation AS CHAR), CAST(action_statement AS CHAR) \
         FROM information_schema.triggers \
         WHERE trigger_schema = ? AND event_object_table = ? \
         ORDER BY trigger_name \
         LIMIT 100";

/// One bounded trigger definition. `source` is the server's action statement,
/// truncated to [`MAX_TRIGGER_SOURCE_CHARS`] with `source_truncated` set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TriggerRecord {
    pub name: String,
    /// `INSERT`, `UPDATE`, or `DELETE` (preserved from server metadata).
    pub event: String,
    /// `BEFORE` or `AFTER`.
    pub timing: String,
    /// `ROW` or `STATEMENT`.
    pub orientation: String,
    pub source: String,
    pub source_truncated: bool,
}

/// Bounded result of one explicit trigger read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TriggerList {
    pub triggers: Vec<TriggerRecord>,
    pub rows_examined: usize,
    /// True when a hard cap dropped rows or truncated source text.
    pub truncated: bool,
    /// True when a cancellation flag stopped the read before it finished.
    pub cancelled: bool,
}

/// One decoded metadata row. All fields stay optional and unparsed so partial
/// server metadata can be skipped without guessing at its meaning.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TriggerMetadataRow {
    pub name: Option<String>,
    pub event: Option<String>,
    pub timing: Option<String>,
    pub orientation: Option<String>,
    pub source: Option<String>,
}

/// Validates the two identifiers before any pool or metadata work happens.
pub(crate) fn validate_trigger_request(database: &str, table: &str) -> Result<(), ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    Ok(())
}

impl MySqlExplorer {
    /// Reads the triggers attached to one table of the current database.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid identifier, a failed
    /// read-only gate, or a failed or timed-out metadata query.
    pub async fn triggers_for_table(
        &self,
        database: &str,
        table: &str,
    ) -> Result<TriggerList, ConnectorError> {
        static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
        self.triggers_for_table_with_cancel(database, table, &NEVER_CANCELLED)
            .await
    }

    /// Cancellable variant of [`Self::triggers_for_table`]. The flag is checked
    /// before the query and while decoding rows, so a context switch stops the
    /// bounded read. Cancellation returns a partial record, not an error.
    ///
    /// # Errors
    ///
    /// Same stable errors as [`Self::triggers_for_table`].
    pub async fn triggers_for_table_with_cancel(
        &self,
        database: &str,
        table: &str,
        cancelled: &AtomicBool,
    ) -> Result<TriggerList, ConnectorError> {
        validate_trigger_request(database, table)?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(TriggerList {
                cancelled: true,
                truncated: true,
                ..TriggerList::default()
            });
        }
        if !query_is_read_only(TRIGGERS_SQL) {
            return Err(ConnectorError::InvalidQuery);
        }

        let mut span = self.diagnostics.begin_statement(
            "read table triggers",
            Some(database),
            Some(table),
            TRIGGERS_SQL,
            2,
        );
        if let Some(active) = span.as_mut() {
            self.diagnostics.set_parameters(active, [database, table]);
        }
        let query = async {
            tokio::time::timeout(
                self.query_timeout,
                sqlx::query_as::<
                    _,
                    (
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                    ),
                >(TRIGGERS_SQL)
                .bind(database)
                .bind(table)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "read table triggers",
            })
            .and_then(|rows| rows.map_err(|error| map_sqlx_error(&error, "read table triggers")))
        };
        let rows = complete_diagnostic(&self.diagnostics, span, query.await, |rows| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(5),
                ..DiagnosticDetails::default()
            }
        })?;

        let rows = rows
            .into_iter()
            .map(
                |(name, event, timing, orientation, source)| TriggerMetadataRow {
                    name,
                    event,
                    timing,
                    orientation,
                    source,
                },
            )
            .collect::<Vec<_>>();
        Ok(analyze_trigger_rows(&rows, cancelled))
    }
}

/// Converts already-decoded metadata rows into one bounded list. Kept public
/// for contract tests that feed empty, malformed, or oversized catalogs.
#[must_use]
pub fn analyze_trigger_rows(rows: &[TriggerMetadataRow], cancelled: &AtomicBool) -> TriggerList {
    let mut list = TriggerList {
        rows_examined: rows.len(),
        cancelled: cancelled.load(Ordering::Relaxed),
        ..TriggerList::default()
    };
    if rows.len() > MAX_TRIGGERS_PER_TABLE {
        list.truncated = true;
    }
    for row in rows.iter().take(MAX_TRIGGERS_PER_TABLE) {
        if list.cancelled {
            list.truncated = true;
            break;
        }
        let Some(name) = bounded(row.name.as_deref(), MAX_TRIGGER_NAME_CHARS)
            .filter(|name| !name.trim().is_empty())
        else {
            continue;
        };
        let event = bounded(row.event.as_deref(), MAX_EVENT_CHARS).unwrap_or_default();
        let timing = bounded(row.timing.as_deref(), MAX_TIMING_CHARS).unwrap_or_default();
        let orientation =
            bounded(row.orientation.as_deref(), MAX_ORIENTATION_CHARS).unwrap_or_default();
        let Some(source) = bounded(row.source.as_deref(), MAX_TRIGGER_SOURCE_CHARS)
            .filter(|source| !source.trim().is_empty())
        else {
            continue;
        };
        let source_truncated = row
            .source
            .as_deref()
            .is_some_and(|source| source.chars().count() > MAX_TRIGGER_SOURCE_CHARS);
        if source_truncated {
            list.truncated = true;
        }
        list.triggers.push(TriggerRecord {
            name,
            event,
            timing,
            orientation,
            source,
            source_truncated,
        });
    }
    list
}

fn bounded(value: Option<&str>, max_chars: usize) -> Option<String> {
    value.map(|value| bounded_text(value, max_chars))
}

/// Truncates on a character boundary so metadata cannot produce a partial
/// scalar. The marker keeps the truncation visible to the UI.
fn bounded_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let keep = max_chars.saturating_sub(TRUNCATION_MARKER.chars().count());
    let mut result: String = value.chars().take(keep).collect();
    result.push_str(TRUNCATION_MARKER);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn row(name: &str, source: &str) -> TriggerMetadataRow {
        TriggerMetadataRow {
            name: Some(name.into()),
            event: Some("INSERT".into()),
            timing: Some("BEFORE".into()),
            orientation: Some("ROW".into()),
            source: Some(source.into()),
        }
    }

    #[test]
    fn trigger_sql_is_read_only_bounded_and_parameterized() {
        assert!(query_is_read_only(TRIGGERS_SQL));
        assert!(!TRIGGERS_SQL.contains(';'));
        assert!(TRIGGERS_SQL.contains(&format!("LIMIT {MAX_TRIGGERS_PER_TABLE}")));
        assert!(TRIGGERS_SQL.contains("trigger_schema = ?"));
        assert!(TRIGGERS_SQL.contains("event_object_table = ?"));
        assert!(!TRIGGERS_SQL.contains("${"));
    }

    #[test]
    fn identifiers_are_validated_before_any_read() {
        assert!(validate_trigger_request("tenant", "events").is_ok());
        assert!(validate_trigger_request("", "events").is_err());
        assert!(validate_trigger_request("tenant", "").is_err());
        assert!(validate_trigger_request("tenant", "bad\0name").is_err());
        assert!(validate_trigger_request("tenant", &"x".repeat(65)).is_err());
    }

    #[test]
    fn empty_and_malformed_metadata_produce_no_triggers() {
        let rows = vec![
            TriggerMetadataRow::default(),
            row("", "SELECT 1"),
            TriggerMetadataRow {
                name: Some("nameless".into()),
                source: None,
                ..Default::default()
            },
        ];
        let list = analyze_trigger_rows(&rows, &never());
        assert!(list.triggers.is_empty());
        assert_eq!(list.rows_examined, 3);
        assert!(!list.truncated);
        assert!(!list.cancelled);
    }

    #[test]
    fn bounded_metadata_read_caps_rows_and_source_text() {
        let mut rows = Vec::new();
        for index in 0..(MAX_TRIGGERS_PER_TABLE + 5) {
            rows.push(row(&format!("trg_{index:04}"), "SET NEW.x = 1"));
        }
        rows.push(row("huge", &"x".repeat(MAX_TRIGGER_SOURCE_CHARS + 50)));
        let list = analyze_trigger_rows(&rows, &never());
        assert_eq!(list.triggers.len(), MAX_TRIGGERS_PER_TABLE);
        assert!(list.truncated);
        assert_eq!(list.rows_examined, MAX_TRIGGERS_PER_TABLE + 6);
        let huge = list.triggers.iter().find(|trigger| trigger.name == "huge");
        assert!(huge.is_none(), "the oversized row is beyond the row cap");
        let first = &list.triggers[0];
        assert_eq!(first.name, "trg_0000");
        assert_eq!(first.event, "INSERT");
        assert_eq!(first.timing, "BEFORE");
        assert_eq!(first.orientation, "ROW");
        assert!(!first.source_truncated);
    }

    #[test]
    fn oversized_source_is_truncated_and_flagged() {
        let list = analyze_trigger_rows(
            &[row("huge", &"x".repeat(MAX_TRIGGER_SOURCE_CHARS + 50))],
            &never(),
        );
        let trigger = &list.triggers[0];
        assert!(trigger.source_truncated);
        assert_eq!(trigger.source.chars().count(), MAX_TRIGGER_SOURCE_CHARS);
        assert!(trigger.source.contains("[truncated]"));
        assert!(list.truncated);
    }

    #[test]
    fn cancellation_yields_a_bounded_partial_result() {
        let flag = AtomicBool::new(true);
        let list = analyze_trigger_rows(&[row("ignored", "SELECT 1")], &flag);
        assert!(list.cancelled);
        assert!(list.truncated);
        assert!(list.triggers.is_empty());
    }

    #[test]
    fn source_text_is_never_sql_executed_by_this_module() {
        let list = analyze_trigger_rows(&[row("t", "UPDATE other SET x = 1")], &never());
        assert_eq!(list.triggers[0].source, "UPDATE other SET x = 1");
        assert!(
            !TRIGGERS_SQL.contains("UPDATE"),
            "the metadata query itself stays a single read"
        );
    }
}
