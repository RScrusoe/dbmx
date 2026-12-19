use crate::engine::{save_settings, FfiSettingsStore};
use crate::settings::{
    load_settings, save_theme_mode, save_timestamp_mode, AppSettings, StartupMode, ThemeMode,
    TimestampDisplayMode,
};
use my_dbms_ffi::ExplorerEngine;
use std::sync::Arc;

#[test]
fn settings_round_trip_through_temporary_engine_database() {
    let directory = std::env::temp_dir().join(format!(
        "rune-dbms-settings-round-trip-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("create isolated test directory");
    let database = directory.join("state.sqlite");
    let database_path = database.to_string_lossy().into_owned();

    let expected = AppSettings {
        startup_mode: StartupMode::Fresh,
        default_timestamp_mode: TimestampDisplayMode::Utc,
        theme_mode: ThemeMode::Dark,
        connect_timeout_seconds: Some(37),
        query_timeout_seconds: Some(143),
    };

    {
        let engine = ExplorerEngine::open(database_path.clone()).expect("open temporary engine");
        let store = FfiSettingsStore::new(Arc::clone(&engine));
        save_settings(&store, &expected).expect("save startup and timeout settings");
        save_timestamp_mode(&store, expected.default_timestamp_mode)
            .expect("save timestamp display setting");
        save_theme_mode(&store, expected.theme_mode).expect("save appearance preference");
    }

    let reopened = ExplorerEngine::open(database_path).expect("reopen temporary engine");
    let store = FfiSettingsStore::new(reopened);
    assert_eq!(
        load_settings(&store).expect("load persisted settings"),
        expected
    );

    std::fs::remove_dir_all(directory).expect("remove isolated test directory");
}
