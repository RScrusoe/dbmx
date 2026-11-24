use std::time::Duration;

use crate::State;

/// Launch delay for the once-per-launch idle retention pass (Swift parity).
const LAUNCH_DELAY: Duration = Duration::from_secs(30);

/// Pure, process-lifetime state for the single idle usage-retention pass.
/// All access happens on the UI thread (`shell_poll` and the focus callback),
/// so the once-only guard needs no synchronization.
#[derive(Debug, Default)]
pub(super) struct UsageCleanupScheduler {
    armed_at: Option<Duration>,
    did_run: bool,
}

impl UsageCleanupScheduler {
    pub(super) fn arm(&mut self, now: Duration) {
        if self.armed_at.is_none() && !self.did_run {
            self.armed_at = Some(now);
        }
    }

    /// Reports a due pass without consuming the once-guard. The caller must
    /// dispatch immediately; only a real dispatch marks the pass as consumed.
    /// A missing engine therefore leaves the pass armed for a later idle tick.
    pub(super) fn poll(&mut self, now: Duration, idle: bool, background: bool) -> bool {
        if self.did_run || !idle {
            return false;
        }
        let Some(armed_at) = self.armed_at else {
            return false;
        };
        let launch_due = now.saturating_sub(armed_at) >= LAUNCH_DELAY;
        launch_due || background
    }

    fn mark_dispatched(&mut self) {
        self.did_run = true;
    }

    pub(super) fn next_wake_after(&self, now: Duration) -> Option<Duration> {
        if self.did_run {
            return None;
        }
        let armed_at = self.armed_at?;
        let remaining = LAUNCH_DELAY.saturating_sub(now.saturating_sub(armed_at));
        Some(remaining.max(Duration::from_millis(500)))
    }
}

/// Mirrors Swift's `isUsageCleanupIdle`: no page load, query, or refresh in flight.
pub(super) fn is_idle(state: &State) -> bool {
    !state.loading
        && state.query_model.active_token.is_none()
        && state.auto_refresh_pending.is_none()
}

/// Runs the engine's retention pass off the UI thread and emits the single
/// `usage_cleanup` log line. Returns `false` without consuming the once-guard
/// when no engine can run the pass yet. The engine also records its own log.
pub(super) fn dispatch_cleanup(state: &mut State) -> bool {
    let Some(engine) = state.engine.clone() else {
        return false;
    };
    std::thread::spawn(move || {
        if let Ok(record) = engine.cleanup_usage_events() {
            eprintln!(
                "usage_cleanup rows_deleted={} bytes_reclaimed_estimate={}",
                record.rows_deleted, record.bytes_reclaimed_estimate
            );
        }
    });
    state.usage_cleanup.mark_dispatched();
    true
}

/// Early trigger on app background. The once-only guard still applies.
pub(super) fn request_if_idle(state: &mut State) {
    if !is_idle(state) {
        return;
    }
    let now = crate::browse_refresh_host::monotonic_now();
    state.usage_cleanup.arm(now);
    if state.usage_cleanup.poll(now, true, true) {
        let _ = dispatch_cleanup(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrors the real caller: a due pass is consumed only by a real dispatch.
    fn dispatched_pass(
        scheduler: &mut UsageCleanupScheduler,
        now: Duration,
        idle: bool,
        background: bool,
    ) -> bool {
        let due = scheduler.poll(now, idle, background);
        if due {
            scheduler.mark_dispatched();
        }
        due
    }

    fn test_engine() -> std::sync::Arc<my_dbms_ffi::ExplorerEngine> {
        let dir = std::env::temp_dir().join(format!("mydbms-usage-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        my_dbms_ffi::ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated test engine")
    }

    #[test]
    fn startup_usage_cleanup_fires_once_at_launch_deadline_when_idle() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(100);
        scheduler.arm(start);
        assert!(!dispatched_pass(
            &mut scheduler,
            start + LAUNCH_DELAY - Duration::from_secs(1),
            true,
            false
        ));
        assert!(dispatched_pass(
            &mut scheduler,
            start + LAUNCH_DELAY,
            true,
            false
        ));
        assert!(!dispatched_pass(
            &mut scheduler,
            start + LAUNCH_DELAY + Duration::from_secs(1),
            true,
            false
        ));
        assert!(!dispatched_pass(
            &mut scheduler,
            start + LAUNCH_DELAY,
            true,
            true
        ));
        assert_eq!(scheduler.next_wake_after(start + LAUNCH_DELAY), None);
    }

    #[test]
    fn startup_usage_cleanup_background_trigger_fires_once_when_idle() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(10);
        scheduler.arm(start);
        assert!(
            !dispatched_pass(&mut scheduler, start + Duration::from_secs(3), false, true),
            "a busy app ignores the background trigger"
        );
        assert!(dispatched_pass(
            &mut scheduler,
            start + Duration::from_secs(3),
            true,
            true
        ));
        assert!(!dispatched_pass(
            &mut scheduler,
            start + Duration::from_secs(40),
            true,
            false
        ));
    }

    #[test]
    fn startup_usage_cleanup_requires_arming_and_reports_remaining_delay() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(50);
        assert!(!dispatched_pass(
            &mut scheduler,
            start + Duration::from_secs(60),
            true,
            true
        ));
        assert_eq!(scheduler.next_wake_after(start), None);
        scheduler.arm(start);
        assert!(!dispatched_pass(
            &mut scheduler,
            start + Duration::from_secs(10),
            true,
            false
        ));
        assert_eq!(
            scheduler.next_wake_after(start + Duration::from_secs(10)),
            Some(Duration::from_secs(20))
        );
        assert_eq!(
            scheduler.next_wake_after(start + LAUNCH_DELAY),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn missing_engine_does_not_consume_the_once_per_launch_pass() {
        let mut state = State::default();
        let now = crate::browse_refresh_host::monotonic_now();
        state.usage_cleanup.arm(now);
        let due = now + LAUNCH_DELAY;
        assert!(state.usage_cleanup.poll(due, true, false));
        assert!(
            !dispatch_cleanup(&mut state),
            "no engine means no retention pass was dispatched"
        );
        assert!(!state.usage_cleanup.did_run);
        assert!(
            state.usage_cleanup.poll(due, true, false),
            "the pass stays armed for a later idle tick"
        );
        assert_eq!(
            state.usage_cleanup.next_wake_after(due),
            Some(Duration::from_millis(500))
        );

        state.engine = Some(test_engine());
        assert!(dispatch_cleanup(&mut state));
        assert!(state.usage_cleanup.did_run);
        assert!(!state.usage_cleanup.poll(due, true, false));
        assert_eq!(state.usage_cleanup.next_wake_after(due), None);
    }
}
