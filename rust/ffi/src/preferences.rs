//! Rust-only durable preference entry points for the Rune app.
//!
//! Pinned tables, saved SQL snippets, per-profile color tags and environment
//! labels are user-authored preferences persisted in `state.sqlite`. These
//! methods are intentionally outside the `#[uniffi::export] impl ExplorerEngine`
//! block: the Swift ABI is untouched and only the native Rune console calls
//! them.

use crate::{ExplorerEngine, ExplorerError};
use my_dbms_persistence::{
    is_valid_color_tag, is_valid_environment_label, ColorTagAssignment, ConnectionProfileId,
    EnvironmentLabelAssignment, PersistenceError,
};

/// A user-authored pinned table exposed to the Rune app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedTableRecord {
    pub profile_id: String,
    pub database_name: String,
    pub table_name: String,
}

/// A user-authored saved SQL snippet exposed to the Rune app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedSnippetRecord {
    pub id: String,
    pub name: String,
    pub sql: String,
}

/// A per-profile color tag exposed to the Rune app for tab/title decoration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColorTagRecord {
    pub profile_id: String,
    pub color: String,
}

/// A display-only per-profile environment label exposed to the Rune app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentLabelRecord {
    pub profile_id: String,
    pub environment: String,
}

fn map_error(error: &PersistenceError, invalid: ExplorerError) -> ExplorerError {
    match error {
        PersistenceError::InvalidPinnedTable
        | PersistenceError::InvalidSavedSnippet
        | PersistenceError::InvalidColorTag
        | PersistenceError::InvalidEnvironmentLabel => invalid,
        _ => ExplorerError::Persistence,
    }
}

impl ExplorerEngine {
    // ----- F-091: pinned tables -------------------------------------------

    /// Lists a scope's pins in explicit order (pins rank first in consumers).
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for invalid identifiers and
    /// `ExplorerError::Persistence` when the store read fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn pinned_tables(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<Vec<PinnedTableRecord>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        let pins = store
            .pinned_tables()
            .list(&id, &database)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))?;
        Ok(pins
            .into_iter()
            .map(|pin| PinnedTableRecord {
                profile_id: pin.profile_id.as_str().to_owned(),
                database_name: pin.database_name,
                table_name: pin.table_name,
            })
            .collect())
    }

    /// Pins a table. Re-pinning the same triple is a no-op.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for invalid identifiers and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn add_pinned_table(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .pinned_tables()
            .add(&id, &database, &table)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Removes a pin and reports whether it existed.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for invalid identifiers and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn remove_pinned_table(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<bool, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .pinned_tables()
            .remove(&id, &database, &table)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    // ----- F-092: saved SQL snippets --------------------------------------

    /// Lists all saved snippets in stable name order.
    ///
    /// # Errors
    /// Returns `ExplorerError::Persistence` when the store read fails.
    pub fn saved_snippets(&self) -> Result<Vec<SavedSnippetRecord>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let snippets = store
            .saved_snippets()
            .list()
            .map_err(|error| map_error(&error, ExplorerError::InvalidQuery))?;
        Ok(snippets
            .into_iter()
            .map(|snippet| SavedSnippetRecord {
                id: snippet.id,
                name: snippet.name,
                sql: snippet.sql,
            })
            .collect())
    }

    /// Inserts or updates a snippet by stable ID. Only name and SQL are stored.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidQuery` for invalid input and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn save_snippet(&self, id: String, name: String, sql: String) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .saved_snippets()
            .save(&id, &name, &sql)
            .map_err(|error| map_error(&error, ExplorerError::InvalidQuery))
    }

    /// Removes a snippet and reports whether it existed.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidQuery` for an invalid ID and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn delete_snippet(&self, id: String) -> Result<bool, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .saved_snippets()
            .delete(&id)
            .map_err(|error| map_error(&error, ExplorerError::InvalidQuery))
    }

    // ----- F-093: per-connection color tags --------------------------------

    /// Reads one profile's color tag, if set.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID and
    /// `ExplorerError::Persistence` when the store read fails.
    pub fn color_tag(&self, profile_id: String) -> Result<Option<String>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_color_tags()
            .get(&id)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Sets or replaces a profile's color tag from the Rune-only palette.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID or color and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn set_color_tag(&self, profile_id: String, color: String) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_color_tags()
            .set(&id, &color)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Removes a profile's color tag and reports whether it existed.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID and
    /// `ExplorerError::Persistence` when the store write fails.
    pub fn remove_color_tag(&self, profile_id: String) -> Result<bool, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_color_tags()
            .remove(&id)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Loads every color tag in one bounded read, for decorating the tab strip
    /// and title bar.
    ///
    /// # Errors
    /// Returns `ExplorerError::Persistence` when the store read fails.
    pub fn all_color_tags(&self) -> Result<Vec<ColorTagRecord>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let tags = store
            .connection_color_tags()
            .list_all()
            .map_err(|_| ExplorerError::Persistence)?;
        Ok(tags
            .into_iter()
            .map(|tag: ColorTagAssignment| ColorTagRecord {
                profile_id: tag.profile_id.as_str().to_owned(),
                color: tag.color,
            })
            .collect())
    }

    // ----- F-101: display-only environment labels ---------------------------

    /// Reads one profile's environment label, if set.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID and
    /// `ExplorerError::Persistence` when the store read fails.
    pub fn environment_label(&self, profile_id: String) -> Result<Option<String>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_environments()
            .get(&id)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Sets or replaces a profile's environment label. Display only: this never
    /// reads or changes the profile's explicit access mode.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID or label and
    /// `ExplorerError::Persistence` when the store write fails.
    #[allow(clippy::needless_pass_by_value)] // callers in the app shell pass owned Strings
    pub fn set_environment_label(
        &self,
        profile_id: String,
        environment: String,
    ) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_environments()
            .set(&id, &environment)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Clears a profile's label (`unset`) and reports whether it existed.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID and
    /// `ExplorerError::Persistence` when the store write fails.
    pub fn remove_environment_label(&self, profile_id: String) -> Result<bool, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let id = ConnectionProfileId::new(profile_id);
        store
            .connection_environments()
            .remove(&id)
            .map_err(|error| map_error(&error, ExplorerError::InvalidProfile))
    }

    /// Loads every environment label in one bounded read, for decorating the
    /// connection sidebar.
    ///
    /// # Errors
    /// Returns `ExplorerError::Persistence` when the store read fails.
    pub fn all_environment_labels(&self) -> Result<Vec<EnvironmentLabelRecord>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let labels = store
            .connection_environments()
            .list_all()
            .map_err(|_| ExplorerError::Persistence)?;
        Ok(labels
            .into_iter()
            .map(|label: EnvironmentLabelAssignment| EnvironmentLabelRecord {
                profile_id: label.profile_id.as_str().to_owned(),
                environment: label.environment,
            })
            .collect())
    }
}

/// Rune-only helper: true when `color` is an approved palette token. The tab
/// strip can call this before applying a color to a view.
#[must_use]
pub fn valid_color_tag(color: &str) -> bool {
    is_valid_color_tag(color)
}

/// Rune-only helper: true when `environment` is an approved display-only label.
#[allow(dead_code)] // wiring API: hosts validate before persisting a label
#[must_use]
pub fn valid_environment_label(environment: &str) -> bool {
    is_valid_environment_label(environment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectionProfileInput;

    fn engine() -> (tempfile::TempDir, std::sync::Arc<ExplorerEngine>) {
        let directory = tempfile::tempdir().expect("temp dir");
        let state = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine opens");
        (directory, state)
    }

    fn profile(engine: &ExplorerEngine, id: &str) -> String {
        engine
            .save_profile(ConnectionProfileInput {
                id: format!("profile-{id}"),
                name: format!("Profile {id}"),
                host: "127.0.0.1".into(),
                port: 3306,
                username: String::new(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: crate::ProfileAccessMode::ReadOnly,
                tls_mode: crate::ProfileTlsMode::Disabled,
                default_database: None,
                folder: None,
                engine: crate::ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("profile saves")
            .id
    }

    #[test]
    fn pinned_table_round_trip_through_engine() {
        let (_dir, state) = engine();
        let id = profile(&state, "a");
        state
            .add_pinned_table(id.clone(), "tenant".into(), "candidates".into())
            .unwrap();
        state
            .add_pinned_table(id.clone(), "tenant".into(), "placements".into())
            .unwrap();
        let pins = state.pinned_tables(id.clone(), "tenant".into()).unwrap();
        assert_eq!(
            pins.iter()
                .map(|pin| pin.table_name.as_str())
                .collect::<Vec<_>>(),
            ["candidates", "placements"]
        );
        assert!(state
            .remove_pinned_table(id.clone(), "tenant".into(), "candidates".into())
            .unwrap());
        assert_eq!(state.pinned_tables(id, "tenant".into()).unwrap().len(), 1);
    }

    #[test]
    fn snippet_round_trip_through_engine() {
        let (_dir, state) = engine();
        state
            .save_snippet("s1".into(), "Q".into(), "SELECT 1;".into())
            .unwrap();
        let snippets = state.saved_snippets().unwrap();
        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].sql, "SELECT 1;");
        assert!(state.delete_snippet("s1".into()).unwrap());
        assert!(state.saved_snippets().unwrap().is_empty());
    }

    #[test]
    fn color_tag_round_trip_through_engine() {
        let (_dir, state) = engine();
        let id = profile(&state, "prod");
        assert_eq!(state.color_tag(id.clone()).unwrap(), None);
        state.set_color_tag(id.clone(), "red".into()).unwrap();
        assert_eq!(state.color_tag(id.clone()).unwrap().as_deref(), Some("red"));
        let all = state.all_color_tags().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0],
            ColorTagRecord {
                profile_id: id.clone(),
                color: "red".into()
            }
        );
        assert!(state.remove_color_tag(id.clone()).unwrap());
        assert_eq!(state.color_tag(id).unwrap(), None);
        assert!(valid_color_tag("blue"));
        assert!(!valid_color_tag("chartreuse"));
    }

    #[test]
    fn environment_label_round_trip_through_engine() {
        let (_dir, state) = engine();
        let id = profile(&state, "prod");
        assert_eq!(state.environment_label(id.clone()).unwrap(), None);
        state
            .set_environment_label(id.clone(), "production".into())
            .unwrap();
        assert_eq!(
            state.environment_label(id.clone()).unwrap().as_deref(),
            Some("production")
        );
        state
            .set_environment_label(id.clone(), "staging".into())
            .unwrap();
        let all = state.all_environment_labels().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0],
            EnvironmentLabelRecord {
                profile_id: id.clone(),
                environment: "staging".into()
            }
        );
        assert!(state.remove_environment_label(id.clone()).unwrap());
        assert_eq!(state.environment_label(id).unwrap(), None);
        assert!(valid_environment_label("dev"));
        assert!(!valid_environment_label("unset"));
    }

    #[test]
    fn environment_label_does_not_change_access_mode() {
        let (_dir, state) = engine();
        let id = profile(&state, "rw");
        let before = state
            .list_profiles()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        state
            .set_environment_label(id.clone(), "production".into())
            .unwrap();
        let after = state
            .list_profiles()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        assert_eq!(before.access_mode, after.access_mode);
        assert_eq!(
            before, after,
            "a display label must not alter the profile record"
        );
    }

    #[test]
    fn invalid_preference_inputs_map_to_domain_errors() {
        let (_dir, state) = engine();
        let id = profile(&state, "valid");

        assert!(matches!(
            state.pinned_tables(String::new(), "tenant".into()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.add_pinned_table(String::new(), "tenant".into(), "candidates".into()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.remove_pinned_table(id.clone(), " tenant".into(), "candidates".into()),
            Err(ExplorerError::InvalidProfile)
        ));

        assert!(matches!(
            state.save_snippet("s1".into(), " ".into(), "SELECT 1;".into()),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            state.delete_snippet(String::new()),
            Err(ExplorerError::InvalidQuery)
        ));

        assert!(matches!(
            state.color_tag(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.set_color_tag(id.clone(), "chartreuse".into()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.remove_color_tag(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));

        assert!(matches!(
            state.environment_label(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.set_environment_label(id, "unset".into()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            state.remove_environment_label(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn poisoned_store_lock_maps_every_preference_method_to_persistence() {
        let (_dir, state) = engine();
        let id = profile(&state, "poisoned");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.store.lock().expect("store lock before poisoning");
            panic!("poison the preference store mutex");
        }));
        assert!(state.store.is_poisoned());

        assert!(matches!(
            state.pinned_tables(id.clone(), "tenant".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.add_pinned_table(id.clone(), "tenant".into(), "candidates".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.remove_pinned_table(id.clone(), "tenant".into(), "candidates".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.saved_snippets(),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.save_snippet("s1".into(), "Q".into(), "SELECT 1;".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.delete_snippet("s1".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.color_tag(id.clone()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.set_color_tag(id.clone(), "red".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.remove_color_tag(id.clone()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.all_color_tags(),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.environment_label(id.clone()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.set_environment_label(id.clone(), "dev".into()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.remove_environment_label(id.clone()),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            state.all_environment_labels(),
            Err(ExplorerError::Persistence)
        ));
    }
}
