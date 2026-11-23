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

    /// Returns `true` exactly once: when armed and idle, and either the launch
    /// delay elapsed or the app just backgrounded.
    pub(super) fn poll(&mut self, now: Duration, idle: bool, background: bool) -> bool {
        if self.did_run || !idle {
            return false;
        }
        let Some(armed_at) = self.armed_at else {
            return false;
        };
        let launch_due = now.saturating_sub(armed_at) >= LAUNCH_DELAY;
        if !launch_due && !background {
            return false;
        }
        self.did_run = true;
        true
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
/// `usage_cleanup` log line. The engine also records its own structured log.
pub(super) fn dispatch_cleanup(state: &State) {
    let Some(engine) = state.engine.clone() else {
        return;
    };
    std::thread::spawn(move || {
        if let Ok(record) = engine.cleanup_usage_events() {
            eprintln!(
                "usage_cleanup rows_deleted={} bytes_reclaimed_estimate={}",
                record.rows_deleted, record.bytes_reclaimed_estimate
            );
        }
    });
}

/// Early trigger on app background. The once-only guard still applies.
pub(super) fn request_if_idle(state: &mut State) {
    if !is_idle(state) {
        return;
    }
    let now = crate::browse_refresh_host::monotonic_now();
    state.usage_cleanup.arm(now);
    if state.usage_cleanup.poll(now, true, true) {
        dispatch_cleanup(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_usage_cleanup_fires_once_at_launch_deadline_when_idle() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(100);
        scheduler.arm(start);
        assert!(!scheduler.poll(start + LAUNCH_DELAY - Duration::from_secs(1), true, false));
        assert!(scheduler.poll(start + LAUNCH_DELAY, true, false));
        assert!(!scheduler.poll(start + LAUNCH_DELAY + Duration::from_secs(1), true, false));
        assert!(!scheduler.poll(start + LAUNCH_DELAY, true, true));
        assert_eq!(scheduler.next_wake_after(start + LAUNCH_DELAY), None);
    }

    #[test]
    fn startup_usage_cleanup_background_trigger_fires_once_when_idle() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(10);
        scheduler.arm(start);
        assert!(
            !scheduler.poll(start + Duration::from_secs(3), false, true),
            "a busy app ignores the background trigger"
        );
        assert!(scheduler.poll(start + Duration::from_secs(3), true, true));
        assert!(!scheduler.poll(start + Duration::from_secs(40), true, false));
    }

    #[test]
    fn startup_usage_cleanup_requires_arming_and_reports_remaining_delay() {
        let mut scheduler = UsageCleanupScheduler::default();
        let start = Duration::from_secs(50);
        assert!(!scheduler.poll(start + Duration::from_secs(60), true, true));
        assert_eq!(scheduler.next_wake_after(start), None);
        scheduler.arm(start);
        assert!(!scheduler.poll(start + Duration::from_secs(10), true, false));
        assert_eq!(
            scheduler.next_wake_after(start + Duration::from_secs(10)),
            Some(Duration::from_secs(20))
        );
        assert_eq!(
            scheduler.next_wake_after(start + LAUNCH_DELAY),
            Some(Duration::from_millis(500))
        );
    }
}
