//! Bounded, read-only object-name catalog for the CURRENT database (F5).
//!
//! One bounded `information_schema` query returns names for tables, views,
//! routines, triggers and events. No DDL, no source text, no cross-database
//! sweep, no cache on disk. D1 is rejected at the engine boundary.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    complete_diagnostic, diagnostics::DiagnosticDetails, map_sqlx_error, query_is_read_only,
    validate_identifier, ConnectorError, MySqlExplorer,
};

/// Hard cap on catalog rows for one database.
pub const MAX_OBJECT_ROWS: usize = 500;
/// Hard cap on one object name and one qualified name.
pub const MAX_OBJECT_NAME_CHARS: usize = 128;
const MAX_QUALIFIED_CHARS: usize = 256;
const MAX_KIND_CHARS: usize = 16;
const TRUNCATION_MARKER: &str = "… [truncated]";

/// The only statement this entry point executes. The current database is bound
/// five times; no identifier is interpolated into SQL.
pub const OBJECT_SEARCH_SQL: &str = "SELECT 'TABLE', CAST(table_schema AS CHAR), CAST(table_name AS CHAR), CAST(NULL AS CHAR) \
     FROM information_schema.tables WHERE table_schema = ? \
     UNION ALL SELECT 'VIEW', CAST(table_schema AS CHAR), CAST(table_name AS CHAR), CAST(NULL AS CHAR) \
     FROM information_schema.views WHERE table_schema = ? \
     UNION ALL SELECT 'ROUTINE', CAST(routine_schema AS CHAR), CAST(routine_name AS CHAR), CAST(NULL AS CHAR) \
     FROM information_schema.routines WHERE routine_schema = ? \
     UNION ALL SELECT 'TRIGGER', CAST(trigger_schema AS CHAR), CAST(trigger_name AS CHAR), CAST(event_object_table AS CHAR) \
     FROM information_schema.triggers WHERE trigger_schema = ? \
     UNION ALL SELECT 'EVENT', CAST(event_schema AS CHAR), CAST(event_name AS CHAR), CAST(NULL AS CHAR) \
     FROM information_schema.events WHERE event_schema = ? \
     ORDER BY 1, 3 LIMIT 500";

/// One bounded object name. `owner_table` is set only for triggers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjectRecord {
    pub kind: String,
    pub schema: String,
    pub name: String,
    pub owner_table: Option<String>,
    pub qualified_name: String,
}

/// Bounded result of one explicit catalog read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObjectCatalog {
    pub objects: Vec<ObjectRecord>,
    pub rows_examined: usize,
    pub truncated: bool,
    pub cancelled: bool,
}

/// One decoded metadata row, left unparsed so malformed rows can be skipped.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObjectMetadataRow {
    pub kind: Option<String>,
    pub schema: Option<String>,
    pub name: Option<String>,
    pub owner_table: Option<String>,
}

pub(crate) fn validate_object_request(database: &str) -> Result<(), ConnectorError> {
    validate_identifier(database, "database")?;
    Ok(())
}

impl MySqlExplorer {
    /// Reads the bounded object-name catalog for one database.
    ///
    /// # Errors
    ///
    /// Stable connector errors for an invalid identifier, a failed read-only
    /// gate, or a failed or timed-out metadata query.
    pub async fn object_catalog(&self, database: &str) -> Result<ObjectCatalog, ConnectorError> {
        static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
        self.object_catalog_with_cancel(database, &NEVER_CANCELLED)
            .await
    }

    /// Cancellable variant; cancellation returns a bounded partial catalog.
    ///
    /// # Errors
    ///
    /// Same stable errors as [`Self::object_catalog`].
    pub async fn object_catalog_with_cancel(
        &self,
        database: &str,
        cancelled: &AtomicBool,
    ) -> Result<ObjectCatalog, ConnectorError> {
        validate_object_request(database)?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(ObjectCatalog {
                cancelled: true,
                truncated: true,
                ..ObjectCatalog::default()
            });
        }
        if !query_is_read_only(OBJECT_SEARCH_SQL) {
            return Err(ConnectorError::InvalidQuery);
        }

        let mut span = self.diagnostics.begin_statement(
            "read object name catalog",
            Some(database),
            None,
            OBJECT_SEARCH_SQL,
            5,
        );
        if let Some(active) = span.as_mut() {
            self.diagnostics.set_parameters(active, [database; 5]);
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
                    ),
                >(OBJECT_SEARCH_SQL)
                .bind(database)
                .bind(database)
                .bind(database)
                .bind(database)
                .bind(database)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "read object name catalog",
            })
            .and_then(|rows| {
                rows.map_err(|error| map_sqlx_error(&error, "read object name catalog"))
            })
        };
        let rows = complete_diagnostic(&self.diagnostics, span, query.await, |rows| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(4),
                ..DiagnosticDetails::default()
            }
        })?;
        let rows = rows
            .into_iter()
            .map(|(kind, schema, name, owner_table)| ObjectMetadataRow {
                kind,
                schema,
                name,
                owner_table,
            })
            .collect::<Vec<_>>();
        Ok(analyze_object_rows(&rows, cancelled))
    }
}

/// Converts decoded metadata rows into one bounded catalog. Public for the
/// contract tests that feed empty, malformed and oversized rows.
#[must_use]
pub fn analyze_object_rows(rows: &[ObjectMetadataRow], cancelled: &AtomicBool) -> ObjectCatalog {
    let mut catalog = ObjectCatalog {
        rows_examined: rows.len(),
        cancelled: cancelled.load(Ordering::Relaxed),
        ..ObjectCatalog::default()
    };
    if rows.len() > MAX_OBJECT_ROWS {
        catalog.truncated = true;
    }
    for row in rows.iter().take(MAX_OBJECT_ROWS) {
        if catalog.cancelled {
            catalog.truncated = true;
            break;
        }
        let Some(kind) =
            bounded(row.kind.as_deref(), MAX_KIND_CHARS).filter(|kind| !kind.trim().is_empty())
        else {
            continue;
        };
        let Some(schema) = bounded(row.schema.as_deref(), MAX_OBJECT_NAME_CHARS)
            .filter(|schema| !schema.trim().is_empty())
        else {
            continue;
        };
        let Some(name) = bounded(row.name.as_deref(), MAX_OBJECT_NAME_CHARS)
            .filter(|name| !name.trim().is_empty())
        else {
            continue;
        };
        let owner_table = row
            .owner_table
            .as_deref()
            .and_then(|owner| bounded(Some(owner), MAX_OBJECT_NAME_CHARS))
            .filter(|owner| !owner.trim().is_empty());
        let qualified_name = bounded(Some(&format!("`{schema}`.`{name}`")), MAX_QUALIFIED_CHARS)
            .unwrap_or_else(|| name.clone());
        catalog.objects.push(ObjectRecord {
            kind,
            schema,
            name,
            owner_table,
            qualified_name,
        });
    }
    catalog
}

fn bounded(value: Option<&str>, max_chars: usize) -> Option<String> {
    value.map(|value| {
        if value.chars().count() <= max_chars {
            return value.to_owned();
        }
        let keep = max_chars.saturating_sub(TRUNCATION_MARKER.chars().count());
        let mut result: String = value.chars().take(keep).collect();
        result.push_str(TRUNCATION_MARKER);
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn row(kind: &str, name: &str) -> ObjectMetadataRow {
        ObjectMetadataRow {
            kind: Some(kind.into()),
            schema: Some("tenant".into()),
            name: Some(name.into()),
            owner_table: (kind == "TRIGGER").then(|| "events".into()),
        }
    }

    #[test]
    fn object_sql_is_read_only_bounded_and_binds_the_database() {
        assert!(query_is_read_only(OBJECT_SEARCH_SQL));
        assert!(!OBJECT_SEARCH_SQL.contains(';'));
        assert!(OBJECT_SEARCH_SQL.contains(&format!("LIMIT {MAX_OBJECT_ROWS}")));
        assert_eq!(OBJECT_SEARCH_SQL.matches("= ?").count(), 5);
        for kind in ["TABLE", "VIEW", "ROUTINE", "TRIGGER", "EVENT"] {
            assert!(OBJECT_SEARCH_SQL.contains(kind));
        }
    }

    #[test]
    fn identifiers_are_validated_before_any_read() {
        assert!(validate_object_request("tenant").is_ok());
        assert!(validate_object_request("").is_err());
        assert!(validate_object_request("bad\0name").is_err());
        assert!(validate_object_request(&"x".repeat(65)).is_err());
    }

    #[test]
    fn bounded_decode_skips_malformed_rows_and_keeps_owner_table() {
        let rows = vec![
            ObjectMetadataRow::default(),
            row("TABLE", ""),
            row("VIEW", "v_active"),
            row("TRIGGER", "trg_audit"),
        ];
        let catalog = analyze_object_rows(&rows, &never());
        assert_eq!(catalog.objects.len(), 2);
        assert_eq!(catalog.rows_examined, 4);
        assert!(!catalog.truncated);
        assert_eq!(catalog.objects[0].kind, "VIEW");
        assert_eq!(catalog.objects[0].qualified_name, "`tenant`.`v_active`");
        assert_eq!(catalog.objects[1].owner_table.as_deref(), Some("events"));
    }

    #[test]
    fn row_cap_and_name_cap_are_enforced() {
        let mut rows = (0..(MAX_OBJECT_ROWS + 5))
            .map(|i| row("TABLE", &format!("t_{i:04}")))
            .collect::<Vec<_>>();
        rows.push(row("TABLE", &"x".repeat(MAX_OBJECT_NAME_CHARS + 20)));
        let catalog = analyze_object_rows(&rows, &never());
        assert_eq!(catalog.objects.len(), MAX_OBJECT_ROWS);
        assert_eq!(catalog.rows_examined, MAX_OBJECT_ROWS + 6);
        assert!(catalog.truncated);
    }

    #[test]
    fn cancellation_returns_a_bounded_partial_catalog() {
        let flag = AtomicBool::new(true);
        let catalog = analyze_object_rows(&[row("TABLE", "ignored")], &flag);
        assert!(catalog.cancelled);
        assert!(catalog.truncated);
        assert!(catalog.objects.is_empty());
    }
}
