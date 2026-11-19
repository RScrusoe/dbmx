use super::*;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn shutdown_persists_latest_draft_after_inflight_save() {
    const CHILD_HOME: &str = "MYDBMS_SHUTDOWN_TEST_DIR";
    if let Some(directory) = std::env::var_os(CHILD_HOME) {
        let database = PathBuf::from(directory).join("state.sqlite");
        let path = database.to_string_lossy().into_owned();
        let engine = ExplorerEngine::open(path.clone()).expect("open temporary engine");
        let old = settings::AppSettings {
            startup_mode: settings::StartupMode::Resume,
            default_timestamp_mode: settings::TimestampDisplayMode::Raw,
            theme_mode: settings::ThemeMode::System,
            connect_timeout_seconds: Some(10),
            query_timeout_seconds: Some(20),
        };
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (saved_tx, saved_rx) = mpsc::channel();
        let old_engine = Arc::clone(&engine);
        settings_save_host::schedule(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            saved_tx.send(persist_settings(old_engine, &old)).unwrap();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("old save starts");

        let mut state = State::default();
        install_settings_shutdown(&mut state, Arc::clone(&engine));
        state.settings.settings.startup_mode = settings::StartupMode::Fresh;
        state.settings.settings.default_timestamp_mode = settings::TimestampDisplayMode::Utc;
        state.settings.connect_timeout.text = "37".into();
        state.settings.query_timeout.text = "143".into();
        // No autosave poll: dropping captures controls before their quiet deadline.
        drop(state);
        release_tx.send(()).unwrap();
        settings_save_host::flush_settings_save();
        saved_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("older save reports its outcome")
            .expect("older settings persisted before final save");
        drop(engine);

        let reopened = ExplorerEngine::open(path).expect("reopen temporary engine");
        let store = engine::FfiSettingsStore::new(reopened);
        assert_eq!(
            settings::load_settings(&store).expect("load persisted settings"),
            settings::AppSettings {
                startup_mode: settings::StartupMode::Fresh,
                default_timestamp_mode: settings::TimestampDisplayMode::Utc,
                theme_mode: settings::ThemeMode::System,
                connect_timeout_seconds: Some(37),
                query_timeout_seconds: Some(143),
            }
        );
        return;
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = Scratch(std::env::temp_dir().join(format!(
        "mydbms-settings-shutdown-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir_all(&root.0).expect("create temporary test directory");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "settings_shutdown_tests::shutdown_persists_latest_draft_after_inflight_save",
            "--nocapture",
        ])
        .env("HOME", &root.0)
        .env(CHILD_HOME, &root.0)
        .output()
        .expect("start isolated test");
    assert!(
        output.status.success(),
        "isolated test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "isolated child must run the test"
    );
}

#[test]
fn shutdown_flush_bounded_when_worker_never_signals() {
    // A save that never completes must not stall termination: the shutdown
    // flush gives up near the 2s deadline instead of waiting forever.
    let (keep_alive_tx, never_released_rx) = mpsc::channel::<()>();
    settings_save_host::schedule(move || {
        let _ = never_released_rx.recv();
    });
    let started = Instant::now();
    settings_save_host::flush_settings_save();
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(2),
        "shutdown flush should wait for the save window, waited {:?}",
        waited
    );
    assert!(
        waited < Duration::from_secs(5),
        "shutdown flush must give up instead of hanging forever, waited {:?}",
        waited
    );
    drop(keep_alive_tx);
}
