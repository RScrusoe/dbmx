//! Per-tab SQL presentation state. Pages and editor buffers are moved between
//! the active shell and this bounded map, so a tab switch does not clone rows.

use crate::{
    grid::GridState,
    query::{
        query_completion::CompletionState, query_view::QueryConsoleModel, QueryControllerSession,
        TAB_SWITCH_CANCELLED_MESSAGE,
    },
};
use my_dbms_ffi::TableSortInput;
use rune::TextEdit;

pub struct QueryTabRuntime {
    pub grid: GridState,
    pub editor: TextEdit,
    pub row_limit: u32,
    pub message: String,
    pub error: Option<String>,
    pub result_rows: usize,
    pub has_more: bool,
    // Identity of the installed result and its buffered continuation. Without
    // these, a different tab's SQL or continuation guard survives a switch and
    // can be installed under this tab's result.
    pub last_run_sql: String,
    pub last_run_source: String,
    pub last_run_from_selection: bool,
    pub result_is_status_page: bool,
    pub load_more_unavailable: bool,
    pub controller_session: QueryControllerSession,
    /// Completion is editor context, not shared app state: a popup open in one
    /// tab must never accept a suggestion in another.
    pub completion: CompletionState,
    // Find and page-local sort describe the installed result, so they belong to
    // the tab that owns that result rather than the shared app state. The
    // snapshot/restore helpers below are the seam for the tabs host wiring.
    #[allow(dead_code)]
    pub query_find_text: TextEdit,
    #[allow(dead_code)]
    pub query_find_visible: bool,
    #[allow(dead_code)]
    pub query_find_generation: u64,
    #[allow(dead_code)]
    pub query_local_sort: Option<TableSortInput>,
    #[allow(dead_code)]
    pub query_local_sort_generation: u64,
}

impl QueryTabRuntime {
    pub fn take(grid: GridState, model: &mut QueryConsoleModel) -> Self {
        let controller_session = model.controller.take_session();
        // The hidden tab's Load more worker is fenced by the tab switch, so no
        // completion will clear this flag. Drop it now or the button stays dead
        // when the tab returns.
        model.load_more_in_flight = false;
        model.controller.take_load_more_settled();
        // A run cancelled by the switch must not restore as "Running query…".
        if controller_session.terminal_message().is_some()
            && model.message.starts_with("Running query")
        {
            model.message = TAB_SWITCH_CANCELLED_MESSAGE.into();
        }
        Self {
            grid,
            editor: {
                let editor = std::mem::replace(&mut model.editor, TextEdit::new(""));
                model.note_editor_changed();
                editor
            },
            row_limit: model.row_limit,
            message: std::mem::take(&mut model.message),
            error: model.error.take(),
            result_rows: model.result_rows,
            has_more: model.has_more,
            last_run_sql: std::mem::take(&mut model.last_run_sql),
            last_run_source: std::mem::take(&mut model.last_run_source),
            last_run_from_selection: model.last_run_from_selection,
            result_is_status_page: model.result_is_status_page,
            load_more_unavailable: model.load_more_unavailable,
            controller_session,
            completion: std::mem::take(&mut model.completion),
            query_find_text: TextEdit::new(""),
            query_find_visible: false,
            query_find_generation: 0,
            query_local_sort: None,
            query_local_sort_generation: 0,
        }
    }

    pub fn restore(self, model: &mut QueryConsoleModel) -> GridState {
        model.editor = self.editor;
        model.note_editor_changed();
        model.row_limit = self.row_limit;
        model.message = self.message;
        model.error = self.error;
        model.result_rows = self.result_rows;
        model.has_more = self.has_more;
        model.last_run_sql = self.last_run_sql;
        model.last_run_source = self.last_run_source;
        model.last_run_from_selection = self.last_run_from_selection;
        model.result_is_status_page = self.result_is_status_page;
        model.load_more_unavailable = self.load_more_unavailable;
        model.load_more_in_flight = false;
        model.completion = self.completion;
        model.controller.restore_session(self.controller_session);
        self.grid
    }

    /// Capture the shared find/sort state while this tab is still active. Call
    /// from `snapshot_active` right after `take`, before the runtime is stored.
    #[allow(dead_code)]
    pub fn capture_query_context(&mut self, state: &crate::State) {
        self.query_find_text = state.query_find_text.clone();
        self.query_find_visible = state.query_find_visible;
        self.query_find_generation = state.query_find_generation;
        self.query_local_sort = state.query_local_sort.clone();
        self.query_local_sort_generation = state.query_local_sort_generation;
    }

    /// Reinstall this tab's find/sort state. Call from `restore_active` after
    /// `invalidate_query_context` has cleared the shared fields, and before
    /// `restore` consumes this runtime.
    #[allow(dead_code)]
    pub fn apply_query_context(&self, state: &mut crate::State) {
        state.query_find_text = self.query_find_text.clone();
        state.query_find_visible = self.query_find_visible;
        state.query_find_generation = self.query_find_generation;
        state.query_local_sort = self.query_local_sort.clone();
        state.query_local_sort_generation = self.query_local_sort_generation;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{QueryConsoleState, QueryContext, RunOutcome, StatementSelection};
    use my_dbms_ffi::{ProfileAccessMode, ProfileEngine};

    fn active_model() -> QueryConsoleModel {
        let mut model = QueryConsoleModel::default();
        let context = QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request = match model.controller.prepare_with_outcome(
            &context,
            "SELECT 1",
            0,
            StatementSelection::Current,
            25,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("expected a dispatch, got {other:?}"),
        };
        model.controller.set_engine(ProfileEngine::MySql);
        model.message = "Running query…".into();
        let _ = request;
        model
    }

    #[test]
    fn leaving_a_running_tab_restores_a_terminal_message_not_running_query() {
        let mut model = active_model();
        let runtime = QueryTabRuntime::take(GridState::default(), &mut model);
        assert!(matches!(
            runtime.controller_session.terminal_message(),
            Some(TAB_SWITCH_CANCELLED_MESSAGE)
        ));
        assert_ne!(runtime.message, "Running query…");
        assert!(matches!(
            model.controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));

        let mut other_tab = QueryConsoleModel::default();
        other_tab.message = "Running query…".into();
        let _grid = runtime.restore(&mut other_tab);
        assert_eq!(other_tab.message, TAB_SWITCH_CANCELLED_MESSAGE);
        assert!(matches!(
            other_tab.controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));
    }

    #[test]
    fn completion_popup_state_follows_the_tab_that_owned_it() {
        let mut model = active_model();
        model.completion.visible = true;
        model.completion.selected_index = 3;
        let runtime = QueryTabRuntime::take(GridState::default(), &mut model);
        assert!(!model.completion.visible, "the hidden tab lost its popup");

        let mut other_tab = QueryConsoleModel::default();
        other_tab.completion.visible = true;
        other_tab.completion.selected_index = 9;
        let _grid = runtime.restore(&mut other_tab);
        assert!(other_tab.completion.visible);
        assert_eq!(other_tab.completion.selected_index, 3);
    }

    #[test]
    fn query_context_round_trip_preserves_find_sort_and_their_generations() {
        use my_dbms_ffi::TableSortDirection;

        let sort = TableSortInput {
            column: "email".into(),
            direction: TableSortDirection::Descending,
        };
        let mut state = crate::State::default();
        state.query_find_text.replace_text("needle");
        state.query_find_text.focused = true;
        state.query_find_visible = true;
        state.query_find_generation = 17;
        state.query_local_sort = Some(sort.clone());
        state.query_local_sort_generation = 23;

        let mut runtime =
            QueryTabRuntime::take(GridState::default(), &mut QueryConsoleModel::default());
        runtime.capture_query_context(&state);
        assert_eq!(runtime.query_find_text.text, "needle");
        assert!(runtime.query_find_text.focused);
        assert!(runtime.query_find_visible);
        assert_eq!(runtime.query_find_generation, 17);
        assert_eq!(runtime.query_local_sort, Some(sort.clone()));
        assert_eq!(runtime.query_local_sort_generation, 23);

        // The tabs host clears shared context before restoring the returning tab.
        state.query_find_text = TextEdit::new("");
        state.query_find_visible = false;
        state.query_find_generation = 0;
        state.query_local_sort = None;
        state.query_local_sort_generation = 0;

        runtime.apply_query_context(&mut state);
        assert_eq!(state.query_find_text.text, "needle");
        assert!(state.query_find_text.focused);
        assert!(state.query_find_visible);
        assert_eq!(state.query_find_generation, 17);
        assert_eq!(state.query_local_sort, Some(sort));
        assert_eq!(state.query_local_sort_generation, 23);
    }
}
