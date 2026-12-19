//! Pure decoder for the saved tab strip used by Swift's first startup screen.
//!
//! The persisted `session.tabs` value is navigation identity only. It contains
//! no result rows or connection credentials, and this module never writes it.
//! The Swift format has no version field; malformed or empty snapshots are
//! treated as unavailable, matching `SavedSession.decode`.

use crate::settings::StartupMode;
use serde::{Deserialize, Serialize};

/// This mirrors `ExplorerViewModel.maximumContextCount` in Swift.
pub const MAX_SAVED_TABS: usize = 8;

/// The FFI rejects app-setting values larger than 64 KiB. Keep decoding
/// independently bounded in case a different store is used by the caller.
pub const MAX_SESSION_JSON_BYTES: usize = 64 * 1024;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSessionTab {
    #[serde(rename = "profileID")]
    pub profile_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_name: Option<String>,
}

impl SavedSessionTab {
    pub fn is_blank(&self) -> bool {
        self.profile_id.is_empty()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecodedSavedSession {
    tabs: Vec<SavedSessionTab>,
    active_tab_index: i64,
}

/// The bounded, normalized session that startup can use to build its tab
/// strip. No `Debug` implementation is provided so persisted identifiers do
/// not appear in incidental debug logs.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSession {
    pub tabs: Vec<SavedSessionTab>,
    pub active_tab_index: usize,
}

/// Decode the actual Swift `SavedSession` JSON contract. Missing/null optional
/// database and table names are accepted; required fields remain required.
/// Unknown JSON keys are ignored, as they are by Swift Codable.
pub fn decode_saved_session(json: Option<&str>) -> Option<SavedSession> {
    let json = json?;
    if json.len() > MAX_SESSION_JSON_BYTES {
        return None;
    }

    let decoded: DecodedSavedSession = serde_json::from_str(json).ok()?;
    if decoded.tabs.is_empty() {
        return None;
    }

    let tabs: Vec<_> = decoded.tabs.into_iter().take(MAX_SAVED_TABS).collect();
    let active_tab_index = decoded
        .active_tab_index
        .clamp(0, tabs.len().saturating_sub(1) as i64) as usize;
    Some(SavedSession {
        tabs,
        active_tab_index,
    })
}

/// Return the previous session only when startup resolves to `resume`.
/// Absent or invalid modes default to Swift's standard mode (`resume`);
/// `fresh` ignores a saved session without modifying its stored value.
pub fn startup_session(
    startup_mode: Option<&str>,
    saved_session_json: Option<&str>,
) -> Option<SavedSession> {
    let mode = startup_mode
        .and_then(StartupMode::parse)
        .unwrap_or(StartupMode::STANDARD);
    if mode == StartupMode::Fresh {
        return None;
    }
    decode_saved_session(saved_session_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic schema fixture: no application profile or database content.
    const SYNTHETIC_SESSION: &str = r#"{
        "tabs": [
            {"profileID":"profile-a","databaseName":"tenant-a","tableName":"orders"},
            {"profileID":"profile-b","databaseName":null,"tableName":"events"},
            {"profileID":"","databaseName":null,"tableName":null}
        ],
        "activeTabIndex": 1
    }"#;

    #[test]
    fn decodes_saved_tab_identity_and_active_selection() {
        let session = decode_saved_session(Some(SYNTHETIC_SESSION)).unwrap();
        assert_eq!(session.tabs.len(), 3);
        assert_eq!(session.active_tab_index, 1);
        assert_eq!(session.tabs[0].profile_id, "profile-a");
        assert_eq!(session.tabs[0].database_name.as_deref(), Some("tenant-a"));
        assert_eq!(session.tabs[0].table_name.as_deref(), Some("orders"));
        assert_eq!(session.tabs[1].database_name, None);
        assert!(session.tabs[2].is_blank());
    }

    #[test]
    fn invalid_empty_and_oversized_values_are_unavailable() {
        assert!(decode_saved_session(None).is_none());
        assert!(decode_saved_session(Some("not-json")).is_none());
        assert!(decode_saved_session(Some(r#"{"tabs":[],"activeTabIndex":0}"#)).is_none());
        assert!(decode_saved_session(Some(&" ".repeat(MAX_SESSION_JSON_BYTES + 1))).is_none());
        assert!(decode_saved_session(Some(r#"{"tabs":[{}],"activeTabIndex":0}"#)).is_none());
    }

    #[test]
    fn clamps_active_index_and_caps_tabs_to_swift_context_limit() {
        let tabs = (0..10)
            .map(|index| format!(r#"{{"profileID":"p{index}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!(r#"{{"tabs":[{tabs}],"activeTabIndex":99}}"#);
        let session = decode_saved_session(Some(&json)).unwrap();
        assert_eq!(session.tabs.len(), MAX_SAVED_TABS);
        assert_eq!(session.active_tab_index, MAX_SAVED_TABS - 1);

        let below = format!(r#"{{"tabs":[{tabs}],"activeTabIndex":-5}}"#);
        assert_eq!(
            decode_saved_session(Some(&below)).unwrap().active_tab_index,
            0
        );
    }

    #[test]
    fn missing_optional_names_and_future_unknown_keys_match_codable_behavior() {
        let json = r#"{"tabs":[{"profileID":"p","futureMetadata":true}],"activeTabIndex":0,"anotherFutureKey":7}"#;
        let session = decode_saved_session(Some(json)).unwrap();
        assert_eq!(session.tabs[0].database_name, None);
        assert_eq!(session.tabs[0].table_name, None);
    }

    #[test]
    fn startup_defaults_to_resume_and_fresh_leaves_saved_value_unused() {
        assert!(startup_session(None, Some(SYNTHETIC_SESSION)).is_some());
        assert!(startup_session(Some("unsupported"), Some(SYNTHETIC_SESSION)).is_some());
        assert!(startup_session(Some("fresh"), Some(SYNTHETIC_SESSION)).is_none());
        assert!(startup_session(Some("resume"), None).is_none());
    }

    #[test]
    fn serialized_session_round_trips_swift_codable_shape() {
        let session = SavedSession {
            tabs: vec![SavedSessionTab {
                profile_id: "synthetic-profile".into(),
                database_name: Some("tenant".into()),
                table_name: None,
            }],
            active_tab_index: 0,
        };
        let encoded = serde_json::to_string(&session).unwrap();
        assert_eq!(
            encoded,
            r#"{"tabs":[{"profileID":"synthetic-profile","databaseName":"tenant"}],"activeTabIndex":0}"#
        );
        assert!(decode_saved_session(Some(&encoded)).is_some_and(|decoded| decoded == session));
    }

    #[test]
    fn resume_clears_missing_profiles_without_shifting_saved_active_slot() {
        let mut session = startup_session(
            Some("resume"),
            Some(r#"{"tabs":[{"profileID":"deleted","databaseName":"old","tableName":"x"},{"profileID":"active","databaseName":"tenant","tableName":"orders"},{"profileID":"later"}],"activeTabIndex":1}"#),
        )
        .unwrap();
        session.clear_missing_profiles(|id| id == "active");
        assert_eq!(session.tabs.len(), 3);
        assert!(session.tabs[0].is_blank());
        assert_eq!(session.active_tab_index, 1);
        assert_eq!(session.tabs[1].profile_id, "active");
        assert_eq!(session.tabs[1].database_name.as_deref(), Some("tenant"));
        assert!(session.tabs[2].is_blank());
    }
}

impl SavedSession {
    /// Swift preserves deleted-profile tab slots as blank contexts, so the
    /// active tab never silently shifts to a different saved destination.
    pub fn clear_missing_profiles(&mut self, exists: impl Fn(&str) -> bool) {
        for tab in &mut self.tabs {
            if !tab.is_blank() && !exists(&tab.profile_id) {
                tab.profile_id.clear();
                tab.database_name = None;
                tab.table_name = None;
            }
        }
    }
}

#[cfg(test)]
mod missing_profiles_tests {
    use super::*;
    #[test]
    fn deleting_an_earlier_profile_preserves_tab_slots_and_active_identity() {
        let mut session = decode_saved_session(Some(r#"{"tabs":[{"profileID":"deleted"},{"profileID":"active"},{"profileID":"later"}],"activeTabIndex":1}"#)).unwrap();
        session.clear_missing_profiles(|id| id != "deleted");
        assert_eq!(session.tabs.len(), 3);
        assert!(session.tabs[0].is_blank());
        assert_eq!(session.active_tab_index, 1);
        assert_eq!(session.tabs[session.active_tab_index].profile_id, "active");
    }
}
