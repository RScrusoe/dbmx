//! Rust-only engine entry point for the F5 bounded object-name catalog.
//!
//! Plain Rust records, no `UniFFI` export: the Swift ABI is untouched. The app
//! calls this only on an explicit palette refresh; nothing is persisted and
//! D1 profiles are reported as unsupported rather than queried.

use my_dbms_connectors::object_search::ObjectCatalog as ConnectorObjectCatalog;

use crate::{
    map_connector_error, profile_explorer::ProfileExplorer, ExplorerEngine, ExplorerError,
};

/// One bounded object name transferred to the Rune app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjectRecord {
    pub kind: String,
    pub schema: String,
    pub name: String,
    pub owner_table: Option<String>,
    pub qualified_name: String,
}

/// Bounded catalog plus capability information for the UI.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObjectCatalog {
    pub objects: Vec<ObjectRecord>,
    pub rows_examined: usize,
    pub truncated: bool,
    pub cancelled: bool,
    /// True for profiles whose engine does not expose `information_schema`.
    pub unsupported: bool,
}

impl ExplorerEngine {
    /// Reads the bounded object-name catalog for the current database.
    ///
    /// # Errors
    ///
    /// Stable explorer errors for an invalid profile or a failed or timed-out
    /// metadata query. D1 returns an empty catalog with `unsupported` set.
    pub fn object_catalog(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
    ) -> Result<ObjectCatalog, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let catalog = self.runtime.block_on(async {
            match &explorer {
                ProfileExplorer::MySql(mysql) => mysql.object_catalog(database).await,
                ProfileExplorer::D1(_) => Ok(ConnectorObjectCatalog::default()),
            }
            .map_err(|error| map_connector_error(&error))
        })?;
        let mut result = object_records(catalog);
        result.unsupported = matches!(explorer, ProfileExplorer::D1(_));
        Ok(result)
    }
}

/// Converts one connector catalog into bounded app records.
#[must_use]
pub(crate) fn object_records(catalog: ConnectorObjectCatalog) -> ObjectCatalog {
    ObjectCatalog {
        objects: catalog
            .objects
            .into_iter()
            .map(|object| ObjectRecord {
                kind: object.kind,
                schema: object.schema,
                name: object.name,
                owner_table: object.owner_table,
                qualified_name: object.qualified_name,
            })
            .collect(),
        rows_examined: catalog.rows_examined,
        truncated: catalog.truncated,
        cancelled: catalog.cancelled,
        unsupported: false,
    }
}

/// Test seam: decodes synthetic rows without a connection.
#[cfg(test)]
pub(crate) fn object_catalog_from_rows(
    rows: &[my_dbms_connectors::object_search::ObjectMetadataRow],
) -> ObjectCatalog {
    object_records(my_dbms_connectors::object_search::analyze_object_rows(
        rows,
        &std::sync::atomic::AtomicBool::new(false),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileEngine;
    use my_dbms_connectors::object_search::ObjectMetadataRow;

    #[test]
    fn d1_object_search_is_unsupported() {
        assert_ne!(ProfileEngine::D1, ProfileEngine::MySql);
        assert!(object_catalog_from_rows(&[]).objects.is_empty());
    }

    #[test]
    fn bounded_metadata_crosses_the_boundary_in_order() {
        let rows = (0..600)
            .map(|index| ObjectMetadataRow {
                kind: Some("TABLE".into()),
                schema: Some("tenant".into()),
                name: Some(format!("t_{index:04}")),
                owner_table: None,
            })
            .collect::<Vec<_>>();
        let catalog = object_catalog_from_rows(&rows);
        assert_eq!(
            catalog.objects.len(),
            my_dbms_connectors::object_search::MAX_OBJECT_ROWS
        );
        assert_eq!(catalog.objects[0].name, "t_0000");
        assert!(catalog.truncated);
        assert!(!catalog.unsupported);
    }

    fn d1_engine() -> (
        tempfile::TempDir,
        std::sync::Arc<crate::ExplorerEngine>,
        String,
    ) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = crate::ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(crate::ConnectionProfileInput {
                id: "object-d1".to_owned(),
                name: "objects".to_owned(),
                host: String::new(),
                port: 0,
                username: String::new(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: crate::ProfileAccessMode::ReadOnly,
                tls_mode: crate::ProfileTlsMode::Disabled,
                default_database: Some("shop1".to_owned()),
                folder: None,
                engine: crate::ProfileEngine::D1,
                d1_account_id: None,
            })
            .expect("D1 profile saves");
        (directory, engine, profile.id)
    }

    #[test]
    fn d1_object_catalog_is_empty_and_flagged_unsupported() {
        let (_directory, engine, profile_id) = d1_engine();

        let catalog = engine
            .object_catalog(&profile_id, "shop1")
            .expect("D1 is reported as unsupported, not failed");

        assert!(catalog.objects.is_empty());
        assert!(catalog.unsupported);
        assert_eq!(catalog.rows_examined, 0);
        assert!(!catalog.truncated);
        assert!(!catalog.cancelled);
        assert!(matches!(
            engine.object_catalog("missing", "shop1"),
            Err(ExplorerError::ProfileNotFound)
        ));
    }

    #[test]
    fn in_memory_object_catalog_preserves_order_and_bounded_metadata() {
        use my_dbms_connectors::object_search::MAX_OBJECT_NAME_CHARS;

        let long_name = "x".repeat(MAX_OBJECT_NAME_CHARS + 20);
        let rows = vec![
            ObjectMetadataRow {
                kind: Some("VIEW".into()),
                schema: Some("tenant".into()),
                name: Some("v_active".into()),
                owner_table: None,
            },
            ObjectMetadataRow {
                kind: Some("TRIGGER".into()),
                schema: Some("tenant".into()),
                name: Some(long_name),
                owner_table: Some("events".into()),
            },
            ObjectMetadataRow::default(),
        ];

        let catalog = object_catalog_from_rows(&rows);

        assert_eq!(catalog.objects.len(), 2);
        assert_eq!(catalog.rows_examined, 3);
        assert!(!catalog.truncated);
        assert!(!catalog.cancelled);
        assert!(!catalog.unsupported);
        assert_eq!(
            catalog.objects[0],
            ObjectRecord {
                kind: "VIEW".to_owned(),
                schema: "tenant".to_owned(),
                name: "v_active".to_owned(),
                owner_table: None,
                qualified_name: "`tenant`.`v_active`".to_owned(),
            }
        );
        let trigger = &catalog.objects[1];
        assert_eq!(trigger.kind, "TRIGGER");
        assert_eq!(trigger.owner_table.as_deref(), Some("events"));
        assert_eq!(trigger.name.chars().count(), MAX_OBJECT_NAME_CHARS);
        assert!(trigger.name.ends_with("… [truncated]"));
        assert!(trigger.qualified_name.contains("… [truncated]"));
    }
}
