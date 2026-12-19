//! Serial Settings writes, including the final draft captured when Rune drops its UI state.
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
        // A flush that is already waiting must recheck: a final save can be
        // queued after the worker signalled idle but before that flush returns.
        self.idle.notify_all();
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

    fn flush(self: &Arc<Self>) {
        // Shutdown can spare only ~2s for a save before terminating (see Swift's
        // applicationShouldTerminate), so stop waiting instead of hanging forever.
        const DEADLINE: Duration = Duration::from_secs(2);
        let deadline = Instant::now() + DEADLINE;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            // A pending job with no worker is exactly the final-save race: the
            // previous worker signalled idle before this job was enqueued. Drive
            // it here so shutdown cannot leave a detached write behind.
            if !state.running && state.pending.is_some() {
                state.running = true;
                let writer = Arc::clone(self);
                drop(state);
                std::thread::spawn(move || writer.run());
                state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            if !state.running && state.pending.is_none() {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _timed_out) = self
                .idle
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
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
    use std::time::{Duration, Instant};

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
    fn flush_drains_a_final_pending_save_left_without_a_worker() {
        let writer = Arc::new(SettingsWriter::default());
        let (done_tx, done_rx) = mpsc::channel();
        {
            let mut state = writer.state.lock().unwrap();
            // Simulates a job enqueued after the worker signalled idle but
            // before the lock was released: pending is set, no worker remains.
            state.pending = Some(Box::new(move || done_tx.send(()).unwrap()));
        }
        writer.flush();
        done_rx.try_recv().expect("the final pending save ran");
        let state = writer.state.lock().unwrap();
        assert!(!state.running);
        assert!(state.pending.is_none());
    }

    #[test]
    fn flush_waits_for_a_save_queued_while_it_is_waiting() {
        let writer = Arc::new(SettingsWriter::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer_for_job = writer.clone();
        writer.schedule(Box::new(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            let (late_tx, late_rx) = mpsc::channel();
            writer_for_job.schedule(Box::new(move || late_tx.send(()).unwrap()));
            late_rx.recv().unwrap();
        }));
        started_rx.recv().unwrap();
        let waiter = writer.clone();
        let (flushed_tx, flushed_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            waiter.flush();
            flushed_tx.send(()).unwrap();
        });
        release_tx.send(()).unwrap();
        flushed_rx.recv().unwrap();
        thread.join().unwrap();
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

    #[test]
    fn shutdown_flush_gives_up_when_worker_never_signals() {
        let writer = Arc::new(SettingsWriter::default());
        // The worker blocks forever on a channel nobody releases, so it never
        // reaches notify_all(). flush() must still return near the 2s deadline.
        let (_keep_alive, never_released) = mpsc::channel::<()>();
        writer.schedule(Box::new(move || {
            let _ = never_released.recv();
        }));
        let started = Instant::now();
        writer.flush();
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(2),
            "flush should wait for the save window, waited {:?}",
            waited
        );
        assert!(
            waited < Duration::from_secs(5),
            "flush must give up instead of hanging forever, waited {:?}",
            waited
        );
    }

    #[test]
    fn shutdown_flush_returns_promptly_on_normal_completion() {
        let writer = Arc::new(SettingsWriter::default());
        let (done_tx, done_rx) = mpsc::channel();
        writer.schedule(Box::new(move || {
            done_tx.send(()).unwrap();
        }));
        let started = Instant::now();
        writer.flush();
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(1),
            "flush should return promptly after a normal save, waited {:?}",
            waited
        );
        done_rx.try_recv().expect("scheduled job ran");
    }
}

#[cfg(test)]
#[path = "settings_persistence_tests.rs"]
mod settings_persistence_tests;
