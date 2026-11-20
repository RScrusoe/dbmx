//! Pure data and validation model for a connection profile editor draft.
//!
//! This module mirrors the accepted local validation rules from
//! `ExplorerProfileDraft.validationMessage` without performing any engine
//! calls, persistence, or credential handling. Hosts translate a validated
//! draft into the existing FFI/profile input.

use std::fmt;

/// Database engine selected for a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileEngine {
    MySql,
    D1,
}

/// Profile access mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileAccessMode {
    ReadOnly,
    ReadWrite,
}

/// TLS mode for MySQL profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileTlsMode {
    Preferred,
    Required,
    Disabled,
}

/// Display-only environment label for a profile. `Unset` maps to no persisted
/// row; it never changes the profile's explicit access mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileEnvironment {
    Unset,
    Dev,
    Staging,
    Production,
}

impl ProfileEnvironment {
    pub const LABELS: [&'static str; 4] = ["Unset", "Dev", "Staging", "Production"];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unset => Self::LABELS[0],
            Self::Dev => Self::LABELS[1],
            Self::Staging => Self::LABELS[2],
            Self::Production => Self::LABELS[3],
        }
    }

    /// Stable token persisted in the Rune-only keyed store, or `None` for unset.
    #[allow(dead_code)] // wiring API: consumed by profile_editor::environment_token
    pub fn token(self) -> Option<&'static str> {
        match self {
            Self::Unset => None,
            Self::Dev => Some("dev"),
            Self::Staging => Some("staging"),
            Self::Production => Some("production"),
        }
    }

    /// Build from a persisted token; unknown tokens fall back to `Unset`.
    pub fn from_token(token: Option<&str>) -> Self {
        match token {
            Some("dev") => Self::Dev,
            Some("staging") => Self::Staging,
            Some("production") => Self::Production,
            _ => Self::Unset,
        }
    }

    /// Short badge copy for the connection sidebar.
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::Unset => None,
            Self::Dev => Some("DEV"),
            Self::Staging => Some("STAGE"),
            Self::Production => Some("PROD"),
        }
    }
}

/// Editable profile draft. Credential fields are intentionally never exposed
/// through `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ProfileForm {
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    pub port: String,
    pub username: String,
    /// Plain in-memory credential draft. Never logged or persisted by this module.
    pub password: String,
    pub replace_saved_password: bool,
    pub access_mode: ProfileAccessMode,
    pub tls_mode: ProfileTlsMode,
    pub default_database: String,
    pub folder: String,
    pub engine: ProfileEngine,
    pub d1_account_id: String,
}

impl Default for ProfileForm {
    fn default() -> Self {
        Self {
            id: None,
            name: String::new(),
            host: String::new(),
            port: "3306".to_string(),
            username: String::new(),
            password: String::new(),
            replace_saved_password: true,
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Preferred,
            default_database: String::new(),
            folder: String::new(),
            engine: ProfileEngine::MySql,
            d1_account_id: String::new(),
        }
    }
}

impl ProfileForm {
    /// First blocking problem with the draft, or `None` when it can be saved/tested.
    pub fn validation_message(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Enter a profile name.".to_string());
        }
        if self.engine == ProfileEngine::D1 {
            if self.default_database.trim().is_empty() {
                return Some("Enter the D1 database name.".to_string());
            }
            return None;
        }
        if self.host.trim().is_empty() {
            return Some("Enter a MySQL host.".to_string());
        }
        match self.port.parse::<i64>() {
            Ok(port) if (1..=65_535).contains(&port) => None,
            _ => Some("Enter a valid port.".to_string()),
        }
    }

    /// Convenience for hosts that prefer a `Result`.
    pub fn validate(&self) -> Result<(), String> {
        match self.validation_message() {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }
}

impl fmt::Debug for ProfileForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileForm")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("replace_saved_password", &self.replace_saved_password)
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .field("default_database", &self.default_database)
            .field("folder", &self.folder)
            .field("engine", &self.engine)
            .field("d1_account_id", &self.d1_account_id)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d1_requires_database_name_but_no_mysql_host() {
        let mut draft = ProfileForm {
            name: "shop1".to_string(),
            engine: ProfileEngine::D1,
            ..Default::default()
        };
        assert_eq!(
            draft.validation_message(),
            Some("Enter the D1 database name.".to_string())
        );
        draft.default_database = "shop1-prod".to_string();
        assert_eq!(draft.validation_message(), None);
    }

    #[test]
    fn mysql_requires_host_and_valid_port() {
        let mut draft = ProfileForm {
            name: "local".to_string(),
            host: String::new(),
            port: "3306".to_string(),
            engine: ProfileEngine::MySql,
            ..Default::default()
        };
        assert_eq!(
            draft.validation_message(),
            Some("Enter a MySQL host.".to_string())
        );
        draft.host = "db.example.test".to_string();
        draft.port = "70000".to_string();
        assert_eq!(
            draft.validation_message(),
            Some("Enter a valid port.".to_string())
        );
        draft.port = "3306".to_string();
        assert_eq!(draft.validation_message(), None);
    }

    #[test]
    fn blank_name_rejected_for_d1() {
        let draft = ProfileForm {
            name: "   ".to_string(),
            default_database: "shop1-prod".to_string(),
            engine: ProfileEngine::D1,
            ..Default::default()
        };
        assert_eq!(
            draft.validation_message(),
            Some("Enter a profile name.".to_string())
        );
    }

    #[test]
    fn d1_profile_keeps_engine_account_database() {
        let draft = ProfileForm {
            id: Some("d1-shop1-prod".to_string()),
            name: "shop1 prod".to_string(),
            host: "api.cloudflare.com".to_string(),
            port: "443".to_string(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: "shop1-prod".to_string(),
            engine: ProfileEngine::D1,
            d1_account_id: "account-1".to_string(),
            ..Default::default()
        };
        assert_eq!(draft.validation_message(), None);
        assert_eq!(draft.engine, ProfileEngine::D1);
        assert_eq!(draft.default_database, "shop1-prod");
        assert_eq!(draft.d1_account_id, "account-1");
    }

    #[test]
    fn whitespace_port_not_accepted() {
        let draft = ProfileForm {
            name: "local".to_string(),
            host: "h".to_string(),
            port: " 3306".to_string(),
            engine: ProfileEngine::MySql,
            ..Default::default()
        };
        assert_eq!(
            draft.validation_message(),
            Some("Enter a valid port.".to_string())
        );
    }

    #[test]
    fn access_mode_and_tls_are_typed() {
        let draft = ProfileForm {
            name: "x".to_string(),
            host: "h".to_string(),
            port: "3306".to_string(),
            access_mode: ProfileAccessMode::ReadWrite,
            tls_mode: ProfileTlsMode::Disabled,
            engine: ProfileEngine::MySql,
            ..Default::default()
        };
        assert_eq!(draft.access_mode, ProfileAccessMode::ReadWrite);
        assert_eq!(draft.tls_mode, ProfileTlsMode::Disabled);
    }

    #[test]
    fn engine_toggle_switches_validation() {
        let mut draft = ProfileForm {
            name: "x".to_string(),
            host: String::new(),
            default_database: "db".to_string(),
            engine: ProfileEngine::D1,
            ..Default::default()
        };
        assert_eq!(draft.validation_message(), None);
        draft.engine = ProfileEngine::MySql;
        assert_eq!(
            draft.validation_message(),
            Some("Enter a MySQL host.".to_string())
        );
    }

    #[test]
    fn debug_redacts_password() {
        let draft = ProfileForm {
            password: "secret-token".to_string(),
            ..Default::default()
        };
        let dbg = format!("{:?}", draft);
        assert!(!dbg.contains("secret-token"));
    }

    #[test]
    fn environment_label_tokens_round_trip_and_unknown_falls_back_to_unset() {
        for env in [
            ProfileEnvironment::Unset,
            ProfileEnvironment::Dev,
            ProfileEnvironment::Staging,
            ProfileEnvironment::Production,
        ] {
            assert_eq!(ProfileEnvironment::from_token(env.token()), env);
            assert_eq!(env.label(), ProfileEnvironment::LABELS[env as usize]);
        }
        assert_eq!(
            ProfileEnvironment::from_token(None),
            ProfileEnvironment::Unset
        );
        assert_eq!(
            ProfileEnvironment::from_token(Some("qa")),
            ProfileEnvironment::Unset
        );
        assert_eq!(ProfileEnvironment::Unset.badge(), None);
        assert_eq!(ProfileEnvironment::Production.badge(), Some("PROD"));
    }
}
