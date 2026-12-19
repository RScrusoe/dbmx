//! Bounded pure-Rust settings model for the Rune migration.
//!
//! This module owns typed decoding/encoding and validation for the app settings
//! that are actually exposed through the Settings pane. It performs no I/O and
//! holds no user state. Persistence goes through an injectable adapter that maps
//! onto the existing generic setting and typed timeout FFI calls.

use std::fmt;

/// Keys used in the durable `app_settings` store. These mirror the Swift
/// `AppSettingKey` constants exactly.
pub mod keys {
    pub const STARTUP_MODE: &str = "startup.mode";
    pub const SAVED_SESSION: &str = "session.tabs";
    pub const RECENT_TABLES: &str = "navigation.recentTables";
    pub const DEFAULT_TIMESTAMP_MODE: &str = "display.defaultTimestampMode";
    pub const THEME_MODE: &str = "display.themeMode";
    pub const FOLDER_COLORS: &str = "display.folderColors";
}

/// Startup behavior chosen in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupMode {
    Resume,
    Fresh,
}

impl StartupMode {
    pub const STANDARD: Self = Self::Resume;

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Fresh => "fresh",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "resume" => Some(Self::Resume),
            "fresh" => Some(Self::Fresh),
            _ => None,
        }
    }
}

impl fmt::Display for StartupMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Appearance preference. `System` follows the operating system setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const DEFAULT: Self = Self::System;

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    /// Resolve a concrete dark/light choice. Only `System` reads the OS value.
    pub fn resolve(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

impl fmt::Display for ThemeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a datetime column's raw canonical value is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampDisplayMode {
    Raw,
    Local,
    Utc,
    Relative,
}

impl TimestampDisplayMode {
    pub const DEFAULT: Self = Self::Relative;

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Local => "local",
            Self::Utc => "utc",
            Self::Relative => "relative",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "raw" => Some(Self::Raw),
            "local" => Some(Self::Local),
            "utc" => Some(Self::Utc),
            "relative" => Some(Self::Relative),
            _ => None,
        }
    }
}

impl fmt::Display for TimestampDisplayMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inclusive value range enforced for both connection and query timeouts.
pub const MIN_TIMEOUT_SECONDS: u32 = 1;
pub const MAX_TIMEOUT_SECONDS: u32 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    InvalidStartupMode(String),
    InvalidTimestampMode(String),
    InvalidThemeMode(String),
    TimeoutOutOfRange(u32),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStartupMode(value) => {
                write!(f, "invalid startup mode: {value}")
            }
            Self::InvalidTimestampMode(value) => {
                write!(f, "invalid timestamp display mode: {value}")
            }
            Self::InvalidThemeMode(value) => {
                write!(f, "invalid theme mode: {value}")
            }
            Self::TimeoutOutOfRange(value) => {
                write!(f, "timeout out of range (1..=600): {value}")
            }
        }
    }
}

impl std::error::Error for SettingsError {}

pub fn validate_timeout(seconds: u32) -> Result<(), SettingsError> {
    if (MIN_TIMEOUT_SECONDS..=MAX_TIMEOUT_SECONDS).contains(&seconds) {
        Ok(())
    } else {
        Err(SettingsError::TimeoutOutOfRange(seconds))
    }
}

/// Typed view of the settings actually present in the Settings pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    pub startup_mode: StartupMode,
    pub default_timestamp_mode: TimestampDisplayMode,
    pub theme_mode: ThemeMode,
    pub connect_timeout_seconds: Option<u32>,
    pub query_timeout_seconds: Option<u32>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            startup_mode: StartupMode::STANDARD,
            default_timestamp_mode: TimestampDisplayMode::DEFAULT,
            theme_mode: ThemeMode::DEFAULT,
            connect_timeout_seconds: None,
            query_timeout_seconds: None,
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if let Some(seconds) = self.connect_timeout_seconds {
            validate_timeout(seconds)?;
        }
        if let Some(seconds) = self.query_timeout_seconds {
            validate_timeout(seconds)?;
        }
        Ok(())
    }
}

/// Engine defaults surfaced in the UI when no override has been saved.
pub const DEFAULT_CONNECT_TIMEOUT_SECONDS: u32 = 10;
pub const DEFAULT_QUERY_TIMEOUT_SECONDS: u32 = 60;

impl AppSettings {
    pub fn effective_connect_timeout_seconds(&self) -> u32 {
        self.connect_timeout_seconds
            .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECONDS)
    }

    pub fn effective_query_timeout_seconds(&self) -> u32 {
        self.query_timeout_seconds
            .unwrap_or(DEFAULT_QUERY_TIMEOUT_SECONDS)
    }
}

/// Injectable adapter over the existing FFI read/write calls. Implementations
/// must not perform blocking I/O beyond the underlying FFI call and must not
/// log secrets.
pub trait SettingsStore {
    type Error: std::error::Error;

    fn read_app_setting(&self, key: &str) -> Result<Option<String>, Self::Error>;
    fn write_app_setting(&self, key: &str, value: &str) -> Result<(), Self::Error>;
    // Use the existing typed FFI methods, preserving engine validation/defaults.
    fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error>;
    fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error>;
    fn write_connect_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error>;
    fn write_query_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error>;
}

/// Decode a single setting value into a typed field. Returns `None` when the
/// stored value is absent or unparseable, preserving the caller's default.
pub fn decode_startup_mode(value: Option<&str>) -> Option<StartupMode> {
    value.and_then(StartupMode::parse)
}

pub fn decode_timestamp_mode(value: Option<&str>) -> Option<TimestampDisplayMode> {
    value.and_then(TimestampDisplayMode::parse)
}

pub fn decode_theme_mode(value: Option<&str>) -> Option<ThemeMode> {
    value.and_then(ThemeMode::parse)
}

pub fn decode_timeout(value: Option<&str>) -> Option<u32> {
    value
        .and_then(|raw| raw.parse::<u32>().ok())
        .filter(|seconds| (MIN_TIMEOUT_SECONDS..=MAX_TIMEOUT_SECONDS).contains(seconds))
}

/// Load all settings from a store, applying defaults for missing/invalid values.
pub fn load_settings<S: SettingsStore>(store: &S) -> Result<AppSettings, S::Error> {
    let startup = store
        .read_app_setting(keys::STARTUP_MODE)?
        .as_deref()
        .and_then(StartupMode::parse)
        .unwrap_or(StartupMode::STANDARD);
    let timestamp = store
        .read_app_setting(keys::DEFAULT_TIMESTAMP_MODE)?
        .as_deref()
        .and_then(TimestampDisplayMode::parse)
        .unwrap_or(TimestampDisplayMode::DEFAULT);
    let theme = store
        .read_app_setting(keys::THEME_MODE)?
        .as_deref()
        .and_then(ThemeMode::parse)
        .unwrap_or(ThemeMode::DEFAULT);
    let connect = store.read_connect_timeout_secs()?;
    let query = store.read_query_timeout_secs()?;
    Ok(AppSettings {
        startup_mode: startup,
        default_timestamp_mode: timestamp,
        theme_mode: theme,
        connect_timeout_seconds: connect,
        query_timeout_seconds: query,
    })
}

/// Persist one validated setting through the store.
pub fn save_startup_mode<S: SettingsStore>(store: &S, mode: StartupMode) -> Result<(), S::Error> {
    store.write_app_setting(keys::STARTUP_MODE, mode.as_str())
}

pub fn save_timestamp_mode<S: SettingsStore>(
    store: &S,
    mode: TimestampDisplayMode,
) -> Result<(), S::Error> {
    store.write_app_setting(keys::DEFAULT_TIMESTAMP_MODE, mode.as_str())
}

pub fn save_theme_mode<S: SettingsStore>(store: &S, mode: ThemeMode) -> Result<(), S::Error> {
    store.write_app_setting(keys::THEME_MODE, mode.as_str())
}

#[derive(Debug)]
pub enum SaveTimeoutError<E> {
    Validation(SettingsError),
    Store(E),
}

pub fn save_connect_timeout<S: SettingsStore>(
    store: &S,
    seconds: u32,
) -> Result<(), SaveTimeoutError<S::Error>> {
    validate_timeout(seconds).map_err(SaveTimeoutError::Validation)?;
    store
        .write_connect_timeout_secs(seconds)
        .map_err(SaveTimeoutError::Store)
}

pub fn save_query_timeout<S: SettingsStore>(
    store: &S,
    seconds: u32,
) -> Result<(), SaveTimeoutError<S::Error>> {
    validate_timeout(seconds).map_err(SaveTimeoutError::Validation)?;
    store
        .write_query_timeout_secs(seconds)
        .map_err(SaveTimeoutError::Store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct FakeStore {
        data: RefCell<HashMap<String, String>>,
    }

    impl FakeStore {
        fn new() -> Self {
            Self {
                data: RefCell::new(HashMap::new()),
            }
        }
    }

    impl SettingsStore for FakeStore {
        type Error = std::io::Error;
        fn read_app_setting(&self, key: &str) -> Result<Option<String>, Self::Error> {
            Ok(self.data.borrow().get(key).cloned())
        }
        fn write_app_setting(&self, key: &str, value: &str) -> Result<(), Self::Error> {
            self.data
                .borrow_mut()
                .insert(key.to_owned(), value.to_owned());
            Ok(())
        }
        fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(decode_timeout(
                self.data.borrow().get("typed-connect").map(String::as_str),
            ))
        }
        fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(decode_timeout(
                self.data.borrow().get("typed-query").map(String::as_str),
            ))
        }
        fn write_connect_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
            self.write_app_setting("typed-connect", &seconds.to_string())
        }
        fn write_query_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
            self.write_app_setting("typed-query", &seconds.to_string())
        }
    }

    #[test]
    fn defaults_when_empty() {
        let store = FakeStore::new();
        let settings = load_settings(&store).unwrap();
        assert_eq!(settings, AppSettings::default());
    }

    #[test]
    fn round_trips_typed_settings() {
        let store = FakeStore::new();
        save_startup_mode(&store, StartupMode::Fresh).unwrap();
        save_timestamp_mode(&store, TimestampDisplayMode::Utc).unwrap();
        save_theme_mode(&store, ThemeMode::Dark).unwrap();
        save_connect_timeout(&store, 45).unwrap();
        save_query_timeout(&store, 90).unwrap();
        let settings = load_settings(&store).unwrap();
        assert_eq!(settings.startup_mode, StartupMode::Fresh);
        assert_eq!(settings.default_timestamp_mode, TimestampDisplayMode::Utc);
        assert_eq!(settings.theme_mode, ThemeMode::Dark);
        assert_eq!(settings.connect_timeout_seconds, Some(45));
        assert_eq!(settings.query_timeout_seconds, Some(90));
    }

    #[test]
    fn invalid_values_fall_back_to_defaults() {
        let store = FakeStore::new();
        store.write_app_setting(keys::STARTUP_MODE, "nope").unwrap();
        store
            .write_app_setting(keys::DEFAULT_TIMESTAMP_MODE, "nope")
            .unwrap();
        store.write_app_setting(keys::THEME_MODE, "nope").unwrap();
        store.write_app_setting("typed-connect", "0").unwrap();
        store.write_app_setting("typed-query", "9999").unwrap();
        let settings = load_settings(&store).unwrap();
        assert_eq!(settings.startup_mode, StartupMode::STANDARD);
        assert_eq!(
            settings.default_timestamp_mode,
            TimestampDisplayMode::DEFAULT
        );
        assert_eq!(settings.theme_mode, ThemeMode::DEFAULT);
        assert_eq!(settings.connect_timeout_seconds, None);
        assert_eq!(settings.query_timeout_seconds, None);
    }

    #[test]
    fn theme_mode_round_trips_every_value() {
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            let store = FakeStore::new();
            assert_eq!(load_settings(&store).unwrap().theme_mode, ThemeMode::System);
            save_theme_mode(&store, mode).unwrap();
            assert_eq!(load_settings(&store).unwrap().theme_mode, mode);
            assert_eq!(
                store
                    .data
                    .borrow()
                    .get(keys::THEME_MODE)
                    .map(String::as_str),
                Some(mode.as_str())
            );
        }
    }

    #[test]
    fn theme_mode_resolution_overrides_only_when_not_system() {
        for system_dark in [false, true] {
            assert_eq!(ThemeMode::System.resolve(system_dark), system_dark);
            assert!(!ThemeMode::Light.resolve(system_dark));
            assert!(ThemeMode::Dark.resolve(system_dark));
        }
        assert_eq!(ThemeMode::parse("light"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::parse("dark"), Some(ThemeMode::Dark));
        assert_eq!(ThemeMode::parse("system"), Some(ThemeMode::System));
        assert_eq!(ThemeMode::parse("auto"), None);
    }

    #[test]
    fn timeout_validation_bounds() {
        assert!(validate_timeout(1).is_ok());
        assert!(validate_timeout(600).is_ok());
        assert!(validate_timeout(0).is_err());
        assert!(validate_timeout(601).is_err());
    }

    #[test]
    fn invalid_timeout_never_reaches_store_and_valid_boundaries_persist() {
        let store = FakeStore::new();
        for invalid in [0, 601, u32::MAX] {
            assert!(matches!(
                save_connect_timeout(&store, invalid),
                Err(SaveTimeoutError::Validation(_))
            ));
            assert!(matches!(
                save_query_timeout(&store, invalid),
                Err(SaveTimeoutError::Validation(_))
            ));
        }
        assert!(store.data.borrow().is_empty());
        save_connect_timeout(&store, 1).unwrap();
        save_query_timeout(&store, 600).unwrap();
        assert_eq!(
            load_settings(&store).unwrap().connect_timeout_seconds,
            Some(1)
        );
        assert_eq!(
            load_settings(&store).unwrap().query_timeout_seconds,
            Some(600)
        );
    }

    #[test]
    fn load_settings_propagates_store_read_error() {
        struct FailingReadStore;

        impl SettingsStore for FailingReadStore {
            type Error = std::io::Error;

            fn read_app_setting(&self, _key: &str) -> Result<Option<String>, Self::Error> {
                Err(std::io::Error::other("read failure"))
            }
            fn write_app_setting(&self, _key: &str, _value: &str) -> Result<(), Self::Error> {
                Ok(())
            }
            fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
                Ok(None)
            }
            fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
                Ok(None)
            }
            fn write_connect_timeout_secs(&self, _seconds: u32) -> Result<(), Self::Error> {
                Ok(())
            }
            fn write_query_timeout_secs(&self, _seconds: u32) -> Result<(), Self::Error> {
                Ok(())
            }
        }

        let result = load_settings(&FailingReadStore);
        assert!(
            result.is_err(),
            "store read errors must not fall back to defaults"
        );
        assert_eq!(result.unwrap_err().to_string(), "read failure");
    }

    struct FailingWriteStore {
        data: RefCell<HashMap<String, String>>,
        attempts: RefCell<Vec<(String, String)>>,
        fail: RefCell<bool>,
    }

    impl FailingWriteStore {
        fn new() -> Self {
            Self {
                data: RefCell::new(HashMap::new()),
                attempts: RefCell::new(Vec::new()),
                fail: RefCell::new(true),
            }
        }

        fn write_typed(&self, label: &str, seconds: u32) -> Result<(), std::io::Error> {
            self.write_app_setting(label, &seconds.to_string())
        }
    }

    impl SettingsStore for FailingWriteStore {
        type Error = std::io::Error;

        fn read_app_setting(&self, key: &str) -> Result<Option<String>, Self::Error> {
            Ok(self.data.borrow().get(key).cloned())
        }
        fn write_app_setting(&self, key: &str, value: &str) -> Result<(), Self::Error> {
            self.attempts
                .borrow_mut()
                .push((key.to_owned(), value.to_owned()));
            if *self.fail.borrow() {
                return Err(std::io::Error::other("write failure"));
            }
            self.data
                .borrow_mut()
                .insert(key.to_owned(), value.to_owned());
            Ok(())
        }
        fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(decode_timeout(
                self.data.borrow().get("typed-connect").map(String::as_str),
            ))
        }
        fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(decode_timeout(
                self.data.borrow().get("typed-query").map(String::as_str),
            ))
        }
        fn write_connect_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
            self.write_typed("typed-connect", seconds)
        }
        fn write_query_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
            self.write_typed("typed-query", seconds)
        }
    }

    #[test]
    fn mode_saves_propagate_write_errors_without_partial_writes() {
        let store = FailingWriteStore::new();
        assert_eq!(
            save_startup_mode(&store, StartupMode::Fresh)
                .unwrap_err()
                .to_string(),
            "write failure"
        );
        assert_eq!(
            save_timestamp_mode(&store, TimestampDisplayMode::Utc)
                .unwrap_err()
                .to_string(),
            "write failure"
        );
        assert_eq!(
            save_theme_mode(&store, ThemeMode::Dark)
                .unwrap_err()
                .to_string(),
            "write failure"
        );
        assert_eq!(
            store.attempts.borrow().as_slice(),
            &[
                (keys::STARTUP_MODE.to_owned(), "fresh".to_owned()),
                (keys::DEFAULT_TIMESTAMP_MODE.to_owned(), "utc".to_owned()),
                (keys::THEME_MODE.to_owned(), "dark".to_owned()),
            ]
        );
        assert!(store.data.borrow().is_empty());

        *store.fail.borrow_mut() = false;
        save_startup_mode(&store, StartupMode::Resume).unwrap();
        assert_eq!(
            store
                .data
                .borrow()
                .get(keys::STARTUP_MODE)
                .map(String::as_str),
            Some("resume")
        );
        assert_eq!(
            load_settings(&store).unwrap().startup_mode,
            StartupMode::Resume
        );
    }

    #[test]
    fn setting_values_and_errors_render_the_persisted_spelling() {
        assert_eq!(StartupMode::Resume.to_string(), "resume");
        assert_eq!(StartupMode::Fresh.to_string(), "fresh");
        assert_eq!(StartupMode::parse("resume"), Some(StartupMode::Resume));
        assert_eq!(StartupMode::parse("fresh"), Some(StartupMode::Fresh));
        assert_eq!(StartupMode::parse("FRESH"), None);

        assert_eq!(ThemeMode::System.to_string(), "system");
        assert_eq!(ThemeMode::Light.to_string(), "light");
        assert_eq!(ThemeMode::Dark.to_string(), "dark");

        assert_eq!(TimestampDisplayMode::Raw.to_string(), "raw");
        assert_eq!(TimestampDisplayMode::Local.to_string(), "local");
        assert_eq!(TimestampDisplayMode::Utc.to_string(), "utc");
        assert_eq!(TimestampDisplayMode::Relative.to_string(), "relative");
        for value in ["raw", "local", "utc", "relative"] {
            assert_eq!(
                TimestampDisplayMode::parse(value).map(TimestampDisplayMode::as_str),
                Some(value)
            );
        }
        assert_eq!(TimestampDisplayMode::parse("yesterday"), None);

        assert_eq!(
            SettingsError::InvalidStartupMode("bogus".into()).to_string(),
            "invalid startup mode: bogus"
        );
        assert_eq!(
            SettingsError::InvalidTimestampMode("bogus".into()).to_string(),
            "invalid timestamp display mode: bogus"
        );
        assert_eq!(
            SettingsError::InvalidThemeMode("bogus".into()).to_string(),
            "invalid theme mode: bogus"
        );
        assert_eq!(
            SettingsError::TimeoutOutOfRange(u32::MAX).to_string(),
            "timeout out of range (1..=600): 4294967295"
        );
        assert_eq!(decode_startup_mode(Some("fresh")), Some(StartupMode::Fresh));
        assert_eq!(decode_theme_mode(Some("dark")), Some(ThemeMode::Dark));
        assert_eq!(
            decode_timestamp_mode(Some("utc")),
            Some(TimestampDisplayMode::Utc)
        );
        assert_eq!(decode_timeout(Some("600")), Some(600));
    }

    #[test]
    fn timeout_saves_wrap_write_errors_in_store_variant_and_validate_before_writing() {
        let store = FailingWriteStore::new();
        let connect_error = save_connect_timeout(&store, 30).unwrap_err();
        match connect_error {
            SaveTimeoutError::Store(error) => assert_eq!(error.to_string(), "write failure"),
            other => panic!("expected store error, got {other:?}"),
        }
        let query_error = save_query_timeout(&store, 60).unwrap_err();
        match query_error {
            SaveTimeoutError::Store(error) => assert_eq!(error.to_string(), "write failure"),
            other => panic!("expected store error, got {other:?}"),
        }
        assert_eq!(
            store.attempts.borrow().as_slice(),
            &[
                ("typed-connect".to_owned(), "30".to_owned()),
                ("typed-query".to_owned(), "60".to_owned()),
            ]
        );

        for invalid in [0, 601, u32::MAX] {
            assert!(matches!(
                save_connect_timeout(&store, invalid),
                Err(SaveTimeoutError::Validation(SettingsError::TimeoutOutOfRange(value))) if value == invalid
            ));
            assert!(matches!(
                save_query_timeout(&store, invalid),
                Err(SaveTimeoutError::Validation(SettingsError::TimeoutOutOfRange(value))) if value == invalid
            ));
        }
        assert_eq!(store.attempts.borrow().len(), 2);
        assert!(store.data.borrow().is_empty());
    }
}
