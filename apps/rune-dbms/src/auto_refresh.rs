//! Deterministic, caller-polled port of the Swift table auto-refresh state.
//!
//! This module owns cadence and per-table interval preferences, but owns no
//! timer, thread, UI state, or database calls. A host supplies monotonic time
//! to [`AutoRefreshController::poll`] and starts a refresh only when it gets a
//! [`PollResult::Refresh`] ticket.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The opt-in cadence choices exposed by the Swift UI. `None` means Off.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AutoRefreshInterval {
    FiveSeconds,
    TenSeconds,
    ThirtySeconds,
}

impl AutoRefreshInterval {
    #[cfg(test)]
    pub const ALL: [Self; 3] = [Self::FiveSeconds, Self::TenSeconds, Self::ThirtySeconds];

    pub const fn as_duration(self) -> Duration {
        Duration::from_secs(match self {
            Self::FiveSeconds => 5,
            Self::TenSeconds => 10,
            Self::ThirtySeconds => 30,
        })
    }
}

/// Causes, in the same actionable order as Swift's footer pill.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PauseReason {
    UnappliedFilters,
    QueryRunning,
    CellEditorOpen,
    AppHidden,
}

impl PauseReason {
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::UnappliedFilters => "unapplied filter edits",
            Self::QueryRunning => "query running",
            Self::CellEditorOpen => "cell editor open",
            Self::AppHidden => "app in background",
        }
    }
}

/// State that gates a due tick. `has_unapplied_filter_edits` should only be
/// true for a valid draft that differs from applied filters; invalid drafts
/// do not pause Swift auto-refresh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutoRefreshState {
    pub interval: Option<AutoRefreshInterval>,
    pub is_cell_editor_open: bool,
    pub is_query_running: bool,
    pub has_unapplied_filter_edits: bool,
    pub is_window_visible: bool,
    /// Monotonic instant of the most recent background transition.
    pub backgrounded_since: Option<Duration>,
}

impl Default for AutoRefreshState {
    fn default() -> Self {
        Self {
            interval: None,
            is_cell_editor_open: false,
            is_query_running: false,
            has_unapplied_filter_edits: false,
            is_window_visible: true,
            backgrounded_since: None,
        }
    }
}

impl AutoRefreshState {
    pub const BACKGROUND_GRACE: Duration = Duration::from_secs(300);

    #[cfg(test)]
    pub const fn is_active(&self) -> bool {
        self.interval.is_some()
    }

    pub fn is_background_held(&self, now: Duration) -> bool {
        if self.is_window_visible {
            return false;
        }
        match self.backgrounded_since {
            None => true,
            Some(since) => now.saturating_sub(since) >= Self::BACKGROUND_GRACE,
        }
    }

    pub fn pause_reasons(&self, now: Duration) -> Vec<PauseReason> {
        let mut reasons = Vec::with_capacity(4);
        if self.has_unapplied_filter_edits {
            reasons.push(PauseReason::UnappliedFilters);
        }
        if self.is_query_running {
            reasons.push(PauseReason::QueryRunning);
        }
        if self.is_cell_editor_open {
            reasons.push(PauseReason::CellEditorOpen);
        }
        if self.is_background_held(now) {
            reasons.push(PauseReason::AppHidden);
        }
        reasons
    }

    #[cfg(test)]
    pub fn is_suspended(&self, now: Duration) -> bool {
        !self.pause_reasons(now).is_empty()
    }
}

/// Identifies one automatic refresh. The host must retain it until the work
/// completes and pass it back to `complete`; stale tickets are ignored.
#[derive(Clone, Debug)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Check before continuing refresh work after an await or other yield.
    #[cfg(test)]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl PartialEq for CancellationToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CancellationToken {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshTicket<K> {
    pub table: K,
    pub generation: u64,
    pub cancellation: CancellationToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PollResult<K> {
    NotDue,
    /// This cadence elapsed, but an existing refresh still owns the flight.
    InFlight,
    /// A due tick was deliberately skipped. The next due time is advanced;
    /// missed ticks are never queued as a catch-up burst.
    Skipped {
        pause_reasons: Vec<PauseReason>,
    },
    Refresh(RefreshTicket<K>),
}

/// Per-workspace controller. Table keys should be stable identities (normally
/// profile/database/table), not display names. Only armed table preferences
/// are retained; turning a table Off removes its entry.
#[derive(Clone, Debug)]
pub struct AutoRefreshController<K> {
    state: AutoRefreshState,
    selected_table: Option<K>,
    intervals_by_table: HashMap<K, AutoRefreshInterval>,
    generation: u64,
    next_due: Option<Duration>,
    cycle_started_at: Option<Duration>,
    in_flight: Option<RefreshTicket<K>>,
}

impl<K: Clone + Eq + Hash> Default for AutoRefreshController<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Clone + Eq + Hash> AutoRefreshController<K> {
    pub fn new() -> Self {
        Self {
            state: AutoRefreshState::default(),
            selected_table: None,
            intervals_by_table: HashMap::new(),
            generation: 0,
            next_due: None,
            cycle_started_at: None,
            in_flight: None,
        }
    }

    pub fn state(&self) -> &AutoRefreshState {
        &self.state
    }

    pub fn selected_table(&self) -> Option<&K> {
        self.selected_table.as_ref()
    }

    #[cfg(test)]
    pub fn interval_for(&self, table: &K) -> Option<AutoRefreshInterval> {
        self.intervals_by_table.get(table).copied()
    }

    /// Drops preferences owned by a closed tab. A selected matching table is
    /// also deselected so its outstanding ticket is cancelled immediately.
    pub fn remove_tables_where(&mut self, mut predicate: impl FnMut(&K) -> bool) {
        self.intervals_by_table.retain(|table, _| !predicate(table));
        if self.selected_table.as_ref().is_some_and(&mut predicate) {
            self.select_table(None, Duration::ZERO);
        }
    }

    #[cfg(test)]
    pub fn cycle_started_at(&self) -> Option<Duration> {
        self.cycle_started_at
    }

    pub fn next_due(&self) -> Option<Duration> {
        self.next_due
    }

    pub fn is_ticket_current(&self, ticket: &RefreshTicket<K>) -> bool {
        self.in_flight.as_ref() == Some(ticket)
            && self.selected_table.as_ref() == Some(&ticket.table)
            && self.generation == ticket.generation
    }

    /// Switches ownership to a table's own saved interval. Every actual table
    /// switch invalidates queued callbacks and outstanding tickets, even if
    /// the incoming table happens to use the same cadence.
    pub fn select_table(&mut self, table: Option<K>, now: Duration) {
        if self.selected_table == table {
            return;
        }
        self.selected_table = table;
        self.state.interval = self
            .selected_table
            .as_ref()
            .and_then(|key| self.intervals_by_table.get(key).copied());
        self.invalidate_schedule(now);
    }

    /// Sets this selected table's interval. Off removes its saved preference.
    /// Like Swift, trying to arm with no selected table leaves the controller
    /// Off and cannot accidentally attribute the setting to a prior table.
    pub fn set_interval(&mut self, interval: Option<AutoRefreshInterval>, now: Duration) {
        let Some(table) = self.selected_table.clone() else {
            self.state.interval = None;
            self.invalidate_schedule(now);
            return;
        };
        if self.state.interval == interval
            && self.intervals_by_table.get(&table).copied() == interval
        {
            return;
        }
        match interval {
            Some(value) => {
                self.intervals_by_table.insert(table, value);
            }
            None => {
                self.intervals_by_table.remove(&table);
            }
        }
        self.state.interval = interval;
        self.invalidate_schedule(now);
    }

    /// Replaces suspension flags without resetting cadence. Visibility
    /// transitions mirror Swift: hiding stamps `now`; showing clears the stamp.
    pub fn set_conditions(
        &mut self,
        is_cell_editor_open: bool,
        is_query_running: bool,
        has_unapplied_filter_edits: bool,
    ) {
        self.state.is_cell_editor_open = is_cell_editor_open;
        self.state.is_query_running = is_query_running;
        self.state.has_unapplied_filter_edits = has_unapplied_filter_edits;
    }

    pub fn set_window_visible(&mut self, visible: bool, now: Duration) {
        if self.state.is_window_visible == visible
            && (visible || self.state.backgrounded_since.is_some())
        {
            return;
        }
        self.state.is_window_visible = visible;
        self.state.backgrounded_since = if visible { None } else { Some(now) };
    }

    /// Caller-driven timer contract. Call at a reasonable app polling cadence
    /// with monotonic `now`; only one ticket can be outstanding. A delayed
    /// poll consumes exactly one tick and starts the next wait window at `now`.
    pub fn poll(&mut self, now: Duration) -> PollResult<K> {
        let Some(interval) = self.state.interval else {
            return PollResult::NotDue;
        };
        let Some(table) = self.selected_table.clone() else {
            return PollResult::NotDue;
        };
        if self.next_due.is_none() {
            self.next_due = Some(now.saturating_add(interval.as_duration()));
            self.cycle_started_at = Some(now);
            return PollResult::NotDue;
        }
        if now < self.next_due.expect("checked above") {
            return PollResult::NotDue;
        }

        // Consume the elapsed cadence even if blocked or already refreshing.
        self.next_due = Some(now.saturating_add(interval.as_duration()));
        self.cycle_started_at = Some(now);
        if self.in_flight.is_some() {
            return PollResult::InFlight;
        }
        let pause_reasons = self.state.pause_reasons(now);
        if !pause_reasons.is_empty() {
            return PollResult::Skipped { pause_reasons };
        }

        let ticket = RefreshTicket {
            table,
            generation: self.generation,
            cancellation: CancellationToken::new(),
        };
        self.in_flight = Some(ticket.clone());
        PollResult::Refresh(ticket)
    }

    /// Releases single-flight ownership only for the currently valid ticket.
    /// Returns false for a stale completion from an old table/cadence.
    pub fn complete(&mut self, ticket: &RefreshTicket<K>) -> bool {
        if !self.is_ticket_current(ticket) {
            return false;
        }
        self.in_flight = None;
        true
    }

    fn invalidate_schedule(&mut self, now: Duration) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(ticket) = self.in_flight.take() {
            ticket.cancellation.cancel();
        }
        self.cycle_started_at = self.state.interval.map(|_| now);
        self.next_due = self
            .state
            .interval
            .map(|interval| now.saturating_add(interval.as_duration()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    fn armed(table: &str, interval: AutoRefreshInterval) -> AutoRefreshController<String> {
        let mut controller = AutoRefreshController::new();
        controller.select_table(Some(table.to_owned()), secs(0));
        controller.set_interval(Some(interval), secs(0));
        controller
    }

    #[test]
    fn off_by_default_and_fixed_cadences() {
        let mut controller = AutoRefreshController::<String>::new();
        assert!(!controller.state().is_active());
        assert_eq!(
            AutoRefreshInterval::ALL.map(AutoRefreshInterval::as_duration),
            [secs(5), secs(10), secs(30)]
        );
        assert_eq!(controller.poll(secs(100)), PollResult::NotDue);
    }

    #[test]
    fn cadence_is_due_once_and_delayed_poll_skips_missed_ticks() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        assert_eq!(controller.poll(secs(4)), PollResult::NotDue);
        let PollResult::Refresh(ticket) = controller.poll(secs(5)) else {
            panic!("expected first refresh")
        };
        assert_eq!(controller.cycle_started_at(), Some(secs(5)));
        assert_eq!(controller.poll(secs(35)), PollResult::InFlight);
        assert_eq!(controller.next_due(), Some(secs(40)));
        assert!(controller.complete(&ticket));
        assert_eq!(controller.poll(secs(39)), PollResult::NotDue);
        assert!(matches!(controller.poll(secs(40)), PollResult::Refresh(_)));
    }

    #[test]
    fn pause_reasons_match_swift_order_and_filter_validity_contract() {
        let mut controller = armed("events", AutoRefreshInterval::TenSeconds);
        controller.set_conditions(true, true, true);
        controller.set_window_visible(false, secs(1));
        assert_eq!(
            controller.state().pause_reasons(secs(300)),
            vec![
                PauseReason::UnappliedFilters,
                PauseReason::QueryRunning,
                PauseReason::CellEditorOpen,
            ]
        );
        assert_eq!(
            controller.state().pause_reasons(secs(301)),
            vec![
                PauseReason::UnappliedFilters,
                PauseReason::QueryRunning,
                PauseReason::CellEditorOpen,
                PauseReason::AppHidden,
            ]
        );
        assert_eq!(
            controller.poll(secs(10)),
            PollResult::Skipped {
                pause_reasons: vec![
                    PauseReason::UnappliedFilters,
                    PauseReason::QueryRunning,
                    PauseReason::CellEditorOpen,
                ]
            }
        );
        // The host sets false for invalid drafts, which do not suspend refresh.
        controller.set_conditions(false, false, false);
        assert!(matches!(controller.poll(secs(20)), PollResult::Refresh(_)));
    }

    #[test]
    fn background_grace_and_visibility_transitions_match_swift() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        controller.set_window_visible(false, secs(1));
        assert_eq!(controller.state().pause_reasons(secs(300)), Vec::new());
        assert_eq!(
            controller.state().pause_reasons(secs(301)),
            vec![PauseReason::AppHidden]
        );
        let PollResult::Refresh(ticket) = controller.poll(secs(5)) else {
            panic!("hidden window should still refresh during grace")
        };
        assert!(controller.complete(&ticket));
        assert_eq!(
            controller.poll(secs(305)),
            PollResult::Skipped {
                pause_reasons: vec![PauseReason::AppHidden]
            }
        );
        controller.set_window_visible(true, secs(400));
        assert_eq!(controller.state().backgrounded_since, None);
        assert_eq!(controller.state().pause_reasons(secs(400)), Vec::new());

        controller.state.backgrounded_since = None;
        controller.state.is_window_visible = false;
        assert_eq!(
            controller.state().pause_reasons(secs(400)),
            vec![PauseReason::AppHidden]
        );
    }

    #[test]
    fn editor_closing_resumes_without_rearming_cadence() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        let due = controller.next_due();
        controller.set_conditions(true, false, false);
        assert!(matches!(
            controller.poll(secs(5)),
            PollResult::Skipped { .. }
        ));
        controller.set_conditions(false, false, false);
        assert_eq!(due, Some(secs(5)));
        assert!(matches!(controller.poll(secs(10)), PollResult::Refresh(_)));
    }

    #[test]
    fn interval_change_off_and_rearm_invalidate_stale_generation() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        let PollResult::Refresh(stale) = controller.poll(secs(5)) else {
            panic!("expected ticket")
        };
        controller.set_interval(Some(AutoRefreshInterval::TenSeconds), secs(5));
        assert!(stale.cancellation.is_cancelled());
        assert!(!controller.complete(&stale));
        assert_eq!(controller.poll(secs(14)), PollResult::NotDue);
        assert!(matches!(controller.poll(secs(15)), PollResult::Refresh(_)));
        controller.set_interval(None, secs(15));
        assert_eq!(controller.poll(secs(100)), PollResult::NotDue);
        assert_eq!(controller.interval_for(&"events".to_owned()), None);
        controller.set_interval(Some(AutoRefreshInterval::ThirtySeconds), secs(100));
        assert_eq!(controller.poll(secs(129)), PollResult::NotDue);
        assert!(matches!(controller.poll(secs(130)), PollResult::Refresh(_)));
    }

    #[test]
    fn active_table_switch_restores_only_its_interval_and_rejects_stale_tick_and_completion() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        let PollResult::Refresh(old_ticket) = controller.poll(secs(5)) else {
            panic!("expected ticket")
        };
        controller.select_table(Some("orders".to_owned()), secs(5));
        assert_eq!(controller.state().interval, None);
        assert!(!controller.is_ticket_current(&old_ticket));
        assert!(old_ticket.cancellation.is_cancelled());
        assert!(!controller.complete(&old_ticket));
        assert_eq!(controller.poll(secs(100)), PollResult::NotDue);

        controller.set_interval(Some(AutoRefreshInterval::TenSeconds), secs(100));
        controller.select_table(Some("events".to_owned()), secs(101));
        assert_eq!(
            controller.state().interval,
            Some(AutoRefreshInterval::FiveSeconds)
        );
        assert_eq!(
            controller.interval_for(&"orders".to_owned()),
            Some(AutoRefreshInterval::TenSeconds)
        );
        assert_eq!(controller.poll(secs(105)), PollResult::NotDue);
        assert!(matches!(controller.poll(secs(106)), PollResult::Refresh(_)));
        controller.select_table(None, secs(106));
        assert_eq!(controller.state().interval, None);
        assert_eq!(controller.selected_table(), None);
    }

    #[test]
    fn cadence_flags_do_not_churn_generation_but_table_switch_does() {
        let mut controller = armed("events", AutoRefreshInterval::FiveSeconds);
        let PollResult::Refresh(ticket) = controller.poll(secs(5)) else {
            panic!("expected ticket")
        };
        controller.set_conditions(true, true, true);
        assert!(controller.is_ticket_current(&ticket));
        controller.select_table(Some("orders".to_owned()), secs(5));
        assert!(!controller.is_ticket_current(&ticket));
    }
}
