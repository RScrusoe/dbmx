//! Rune host wiring for the deterministic per-tab auto-refresh controller.

use crate::{
    auto_refresh::{
        AutoRefreshController, AutoRefreshInterval, AutoRefreshState, PauseReason, PollResult,
        RefreshTicket,
    },
    State,
};
use rune::Tx;
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct TableOwner {
    pub tab_id: String,
    pub profile_id: String,
    pub database: String,
    pub table: String,
}

#[derive(Default)]
pub(super) struct HostState {
    controller: AutoRefreshController<TableOwner>,
    ticket: Option<RefreshTicket<TableOwner>>,
    /// SQL execution only, excluding generic page loading. Mirrors Swift's
    /// `isQueryRunning`, which is set solely around `executeQuery`.
    sql_query_running: bool,
}

pub(super) fn monotonic_now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

impl HostState {
    fn selected(state: &State) -> Option<TableOwner> {
        Some(TableOwner {
            tab_id: state.tabs.as_ref()?.active().id.clone(),
            profile_id: state.profile.clone()?,
            database: state.database.clone()?,
            table: state.table.clone()?,
        })
    }

    /// Legacy cycle order, retained for the controller tests that arm a
    /// cadence without naming one. The footer now sets an explicit interval.
    #[cfg(test)]
    pub(super) fn set_interval_next(&mut self) {
        let current = self.controller.state().interval;
        let next = match current {
            None => Some(AutoRefreshInterval::FiveSeconds),
            Some(AutoRefreshInterval::FiveSeconds) => Some(AutoRefreshInterval::TenSeconds),
            Some(AutoRefreshInterval::TenSeconds) => Some(AutoRefreshInterval::ThirtySeconds),
            Some(AutoRefreshInterval::ThirtySeconds) => None,
        };
        self.controller.set_interval(next, monotonic_now());
        self.ticket = None;
    }

    pub(super) fn set_interval_off(&mut self) {
        self.controller.set_interval(None, monotonic_now());
        self.ticket = None;
    }

    /// Sets an explicit cadence from the footer menu, driving the same
    /// controller transition as the old cycle button.
    pub(super) fn set_interval(&mut self, interval: Option<AutoRefreshInterval>) {
        self.controller.set_interval(interval, monotonic_now());
        self.ticket = None;
    }

    pub(super) fn interval(&self) -> Option<AutoRefreshInterval> {
        self.controller.state().interval
    }

    pub(super) fn is_on(&self) -> bool {
        self.controller.state().interval.is_some()
    }

    pub(super) fn label(&self) -> &'static str {
        match self.controller.state().interval {
            None => "Auto: Off",
            Some(AutoRefreshInterval::FiveSeconds) => "Auto: 5s",
            Some(AutoRefreshInterval::TenSeconds) => "Auto: 10s",
            Some(AutoRefreshInterval::ThirtySeconds) => "Auto: 30s",
        }
    }

    pub(super) fn pause_help(&self) -> Option<String> {
        let reasons = self
            .controller
            .state()
            .pause_reasons(monotonic_now())
            .into_iter()
            .filter(|reason| *reason != PauseReason::QueryRunning || self.sql_query_running)
            .collect::<Vec<_>>();
        (!reasons.is_empty()).then(|| {
            format!(
                "Refresh paused: {}",
                reasons
                    .iter()
                    .map(|r| r.short_label())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    pub(super) fn complete_current(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            self.controller.complete(&ticket);
        }
    }

    pub(super) fn dispose_tab(&mut self, tab_id: &str) {
        self.controller
            .remove_tables_where(|owner| owner.tab_id == tab_id);
        if self
            .controller
            .selected_table()
            .is_some_and(|owner| owner.tab_id == tab_id)
        {
            self.controller.select_table(None, monotonic_now());
        }
        if self
            .ticket
            .as_ref()
            .is_some_and(|ticket| ticket.table.tab_id == tab_id)
        {
            self.ticket = None;
        }
    }

    pub(super) fn poll(
        &mut self,
        selected: Option<TableOwner>,
        cell_editor_open: bool,
        query_running: bool,
        valid_unapplied_filter: bool,
        now: Duration,
    ) -> bool {
        self.controller.select_table(selected, now);
        self.controller
            .set_conditions(cell_editor_open, query_running, valid_unapplied_filter);
        if self
            .ticket
            .as_ref()
            .is_some_and(|ticket| !self.controller.is_ticket_current(ticket))
        {
            self.ticket = None;
        }
        match self.controller.poll(now) {
            PollResult::Refresh(ticket) => {
                self.ticket = Some(ticket);
                true
            }
            _ => false,
        }
    }

    pub(super) fn next_wake_after(&self, now: Duration) -> Option<Duration> {
        let interval = self.controller.state().interval?;
        self.controller.selected_table()?;
        let next_due = self
            .controller
            .next_due()
            .unwrap_or_else(|| now.saturating_add(interval.as_duration()));
        let until_due = next_due.saturating_sub(now);
        if self.controller.state().is_window_visible {
            return Some(until_due);
        }
        let backgrounded_since = self.controller.state().backgrounded_since?;
        let grace_remaining = AutoRefreshState::BACKGROUND_GRACE
            .saturating_sub(now.saturating_sub(backgrounded_since));
        (!grace_remaining.is_zero()).then_some(until_due.min(grace_remaining))
    }
}

pub(super) fn reconcile_count_context(state: &mut State) {
    let context = Some(crate::row_count_host::CountContext {
        profile_id: state.profile.clone().unwrap_or_default(),
        database: state.database.clone().unwrap_or_default(),
        table: state.table.clone().unwrap_or_default(),
        session_id: state
            .tabs
            .as_ref()
            .map(|tabs| tabs.active().session_id.clone())
            .unwrap_or_default(),
    })
    .filter(crate::row_count_host::CountContext::valid);
    state
        .row_count
        .reconcile_context(context, state.browse.filters.clone());
}

pub(super) fn set_window_visible(state: &mut State, visible: bool) {
    state
        .browse_refresh
        .controller
        .set_window_visible(visible, monotonic_now());
}

pub(super) fn poll_at(state: &mut State, now: Duration) -> bool {
    // A hidden window does no work and gets no catch-up ticks: the next poll
    // after it shows sees one due cadence at most.
    if state.window_hidden_since.is_some() {
        return false;
    }
    reconcile_count_context(state);
    let selected = HostState::selected(state);
    let valid_unapplied_filter = state
        .filter_editor
        .prepare(&state.grid.column_metadata(), |_, value| value.to_owned())
        .is_ok_and(|draft| draft != state.filter_editor.applied);
    let sql_query_running = state.query_model.active_token.is_some();
    let query_running = sql_query_running
        || state.route != crate::Route::Browse
        || !state.has_page
        || state.loading;
    state.browse_refresh.sql_query_running = sql_query_running;
    state.browse_refresh.poll(
        selected,
        state.cell_editor.is_some(),
        query_running,
        valid_unapplied_filter,
        now,
    )
}

pub(super) fn poll(state: &mut State, _now: f64) -> bool {
    poll_at(state, monotonic_now())
}

pub(super) fn schedule_wake(state: &State, tx: &mut Tx) {
    if state.window_hidden_since.is_some() {
        return;
    }
    if let Some(delay) = state.browse_refresh.next_wake_after(monotonic_now()) {
        tx.wake_after(delay);
    }
}

pub(super) fn dispatch_count(state: &mut State, exact: bool) {
    let (Some(profile_id), Some(database), Some(table), Some(engine)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
        state.engine.clone(),
    ) else {
        return;
    };
    let session_id = state
        .tabs
        .as_ref()
        .map(|tabs| tabs.active().session_id.clone())
        .unwrap_or_default();
    let context = crate::row_count_host::CountContext {
        profile_id,
        database,
        table,
        session_id,
    };
    let request = if exact {
        state.row_count.exact_request()
    } else {
        state
            .row_count
            .set_context(Some(context), state.browse.filters.clone())
    };
    let Some(request) = request else { return };
    let api = Arc::new(crate::row_count_host::FfiCountApi::new(engine));
    let handle = crate::ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone()));
    let Some(handle) = handle else {
        state
            .row_count
            .complete_worker(request.completion(Err(crate::row_count_host::CountFailure)));
        return;
    };
    crate::row_count_host::spawn_count_worker(api, request, move |completion| {
        handle.update(move |state, _| {
            state.row_count.complete_worker(completion);
        });
    });
}

pub(super) fn install_estimate(state: &mut State) {
    dispatch_count(state, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(tab_id: &str, table: &str) -> TableOwner {
        TableOwner {
            tab_id: tab_id.into(),
            profile_id: "profile".into(),
            database: "tenant".into(),
            table: table.into(),
        }
    }

    #[test]
    fn mounted_host_arms_per_tab_table_and_completes_single_flight() {
        let mut host = HostState::default();
        let table = owner("tab-1", "events");
        host.controller
            .select_table(Some(table.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        assert!(!host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(4)
        ));
        assert!(host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(5)
        ));
        assert!(!host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(10)
        ));
        host.complete_current();
        assert!(host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(15)
        ));
        let other = owner("tab-2", "events");
        assert!(!host.poll(
            Some(other.clone()),
            false,
            false,
            false,
            Duration::from_secs(16)
        ));
        assert_eq!(
            host.controller.interval_for(&table),
            Some(AutoRefreshInterval::FiveSeconds)
        );
        assert_eq!(host.controller.interval_for(&other), None);
        host.dispose_tab("tab-1");
        assert_eq!(host.controller.interval_for(&table), None);
    }

    #[test]
    fn visibility_focus_callback_keeps_five_minute_grace_and_resumes_without_rearming() {
        let mut host = HostState::default();
        let table = owner("tab-1", "events");
        host.controller
            .select_table(Some(table.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        host.controller
            .set_window_visible(false, Duration::from_secs(1));
        assert!(host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(5)
        ));
        host.complete_current();
        assert!(!host.poll(
            Some(table.clone()),
            false,
            false,
            false,
            Duration::from_secs(305)
        ));
        host.controller
            .set_window_visible(true, Duration::from_secs(306));
        assert!(host.poll(Some(table), false, false, false, Duration::from_secs(310)));
    }

    #[test]
    fn mounted_poll_ignores_invalid_drafts_but_holds_for_valid_edits_query_and_cell_editor() {
        let mut invalid = State::default();
        crate::fixture_grid_scene(&mut invalid);
        let table = HostState::selected(&invalid).unwrap();
        invalid
            .browse_refresh
            .controller
            .select_table(Some(table), Duration::ZERO);
        invalid
            .browse_refresh
            .controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        invalid
            .filter_editor
            .add_row(&invalid.grid.column_metadata());
        assert!(invalid
            .filter_editor
            .prepare(&invalid.grid.column_metadata(), |_, value| value.to_owned())
            .is_err());
        assert!(poll_at(&mut invalid, Duration::from_secs(5)));

        let mut valid = State::default();
        crate::fixture_grid_scene(&mut valid);
        let columns = valid.grid.column_metadata();
        valid.filter_editor.add_row(&columns);
        let id = valid.filter_editor.rows.last().unwrap().id;
        valid.filter_editor.edit_value(id, false, "paid".into());
        let table = HostState::selected(&valid).unwrap();
        valid
            .browse_refresh
            .controller
            .select_table(Some(table), Duration::ZERO);
        valid
            .browse_refresh
            .controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        assert!(!poll_at(&mut valid, Duration::from_secs(5)));

        let mut query = State::default();
        crate::fixture_grid_scene(&mut query);
        let table = HostState::selected(&query).unwrap();
        query
            .browse_refresh
            .controller
            .select_table(Some(table), Duration::ZERO);
        query
            .browse_refresh
            .controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        query.route = crate::Route::Sql;
        assert!(!poll_at(&mut query, Duration::from_secs(5)));

        let mut editor = State::default();
        crate::fixture_grid_scene(&mut editor);
        let table = HostState::selected(&editor).unwrap();
        editor
            .browse_refresh
            .controller
            .select_table(Some(table), Duration::ZERO);
        editor
            .browse_refresh
            .controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        editor.cell_editor = Some(crate::cell_editor_view::CellEditorModel::new(
            None,
            crate::cell_editor::CellValue::Null,
            false,
            true,
        ));
        assert!(!poll_at(&mut editor, Duration::from_secs(5)));
    }

    #[test]
    fn auto_refresh_menu_sets_interval() {
        let mut host = HostState::default();
        host.controller
            .select_table(Some(owner("tab-1", "events")), Duration::ZERO);

        host.set_interval(Some(AutoRefreshInterval::TenSeconds));
        assert_eq!(host.interval(), Some(AutoRefreshInterval::TenSeconds));
        assert!(host.is_on());
        assert_eq!(host.label(), "Auto: 10s");

        host.set_interval(Some(AutoRefreshInterval::ThirtySeconds));
        assert_eq!(host.interval(), Some(AutoRefreshInterval::ThirtySeconds));

        host.set_interval(None);
        assert_eq!(host.interval(), None);
        assert!(!host.is_on());
    }

    #[test]
    fn disposing_a_different_tab_mid_flight_keeps_the_active_ticket() {
        let mut host = HostState::default();
        let active = owner("tab-1", "events");
        host.controller
            .select_table(Some(active.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        assert!(host.poll(
            Some(active.clone()),
            false,
            false,
            false,
            Duration::from_secs(5)
        ));
        let ticket = host.ticket.clone().expect("refresh should start a ticket");
        assert!(host.controller.is_ticket_current(&ticket));

        host.dispose_tab("tab-2");

        assert_eq!(host.ticket, Some(ticket.clone()));
        assert!(host.controller.is_ticket_current(&ticket));
        host.complete_current();
        assert!(host.ticket.is_none());
        assert!(!host.controller.is_ticket_current(&ticket));
    }

    #[test]
    fn disposing_the_owning_tab_clears_the_ticket() {
        let mut host = HostState::default();
        let active = owner("tab-1", "events");
        host.controller
            .select_table(Some(active.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        assert!(host.poll(
            Some(active.clone()),
            false,
            false,
            false,
            Duration::from_secs(5)
        ));
        assert!(host.ticket.is_some());

        host.dispose_tab("tab-1");

        assert!(host.ticket.is_none());
        assert_eq!(host.controller.interval_for(&active), None);
        assert_eq!(host.controller.selected_table(), None);
    }

    #[test]
    fn auto_refresh_resumes_after_a_background_tab_close() {
        let mut host = HostState::default();
        let active = owner("tab-1", "events");
        host.controller
            .select_table(Some(active.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);
        assert!(host.poll(
            Some(active.clone()),
            false,
            false,
            false,
            Duration::from_secs(5)
        ));

        host.dispose_tab("tab-9");

        assert!(!host.poll(
            Some(active.clone()),
            false,
            false,
            false,
            Duration::from_secs(10)
        ));
        host.complete_current();
        assert!(host.poll(Some(active), false, false, false, Duration::from_secs(15)));
    }

    #[test]
    fn pause_help_hides_loading_only_query_running_but_keeps_sql_query_running() {
        let mut host = HostState::default();
        let table = owner("tab-1", "events");
        host.controller
            .select_table(Some(table.clone()), Duration::ZERO);
        host.controller
            .set_interval(Some(AutoRefreshInterval::FiveSeconds), Duration::ZERO);

        // Loading gates the tick, but no SQL statement is executing.
        assert!(!host.poll(
            Some(table.clone()),
            false,
            true,
            false,
            Duration::from_secs(5)
        ));
        host.sql_query_running = false;
        assert_eq!(host.pause_help(), None);

        // Real SQL execution keeps the reason visible.
        assert!(!host.poll(
            Some(table.clone()),
            false,
            true,
            false,
            Duration::from_secs(10)
        ));
        host.sql_query_running = true;
        assert_eq!(
            host.pause_help().as_deref(),
            Some("Refresh paused: query running")
        );
    }
}
