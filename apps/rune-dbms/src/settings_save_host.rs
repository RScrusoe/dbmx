//! Serial Settings writes, including the final draft captured when Rune drops its UI state.
use std::sync::{Arc, Condvar, Mutex, OnceLock};

type SaveJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct SaveState {
    pending: Option<SaveJob>,
    running: bool,
}

#[derive(Default)]
struct SettingsWriter {
    state: Mutex<SaveState>,
    idle: Condvar,
}

impl SettingsWriter {
    fn schedule(self: &Arc<Self>, job: SaveJob) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = Some(job);
        if !state.running {
            state.running = true;
            let writer = Arc::clone(self);
            std::thread::spawn(move || writer.run());
        }
    }

    fn run(&self) {
        loop {
            let job = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.pending.take() {
                    Some(job) => job,
                    None => {
                        state.running = false;
                        self.idle.notify_all();
                        return;
                    }
                }
            };
            // A failed write or callback must not strand shutdown or later saves.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    }

    fn flush(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.running {
            state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn settings_writer() -> &'static Arc<SettingsWriter> {
    static WRITER: OnceLock<Arc<SettingsWriter>> = OnceLock::new();
    WRITER.get_or_init(|| Arc::new(SettingsWriter::default()))
}

pub(super) fn flush_settings_save() {
    settings_writer().flush();
}

pub(super) fn schedule(job: impl FnOnce() + Send + 'static) {
    settings_writer().schedule(Box::new(job));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn shutdown_waits_for_inflight_then_persists_latest_pending() {
        let writer = Arc::new(SettingsWriter::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let values = Arc::new(Mutex::new(Vec::new()));
        let first = values.clone();
        writer.schedule(Box::new(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            first.lock().unwrap().push(1);
        }));
        started_rx.recv().unwrap();
        let second = values.clone();
        writer.schedule(Box::new(move || second.lock().unwrap().push(2)));
        let latest = values.clone();
        writer.schedule(Box::new(move || latest.lock().unwrap().push(3)));
        let waiter = writer.clone();
        let (flushed_tx, flushed_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            waiter.flush();
            flushed_tx.send(()).unwrap();
        });
        assert!(flushed_rx.try_recv().is_err());
        release_tx.send(()).unwrap();
        flushed_rx.recv().unwrap();
        thread.join().unwrap();
        assert_eq!(*values.lock().unwrap(), [1, 3]);
    }

    #[test]
    fn shutdown_drains_jobs_after_worker_panic() {
        let writer = Arc::new(SettingsWriter::default());
        writer.schedule(Box::new(|| panic!("fake writer failure")));
        writer.flush();
        let (tx, rx) = mpsc::channel();
        writer.schedule(Box::new(move || tx.send(()).unwrap()));
        writer.flush();
        rx.recv().unwrap();
    }
}

#[cfg(test)]
#[path = "settings_persistence_tests.rs"]
mod settings_persistence_tests;
