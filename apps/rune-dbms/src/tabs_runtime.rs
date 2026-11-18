//! Per-tab SQL presentation state. Pages and editor buffers are moved between
//! the active shell and this bounded map, so a tab switch does not clone rows.

use crate::{grid::GridState, query::query_view::QueryConsoleModel};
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
        Self {
            grid,
            editor: std::mem::replace(&mut model.editor, TextEdit::new("")),
            row_limit: model.row_limit,
            message: std::mem::take(&mut model.message),
            error: model.error.take(),
            result_rows: model.result_rows,
            has_more: model.has_more,
            query_find_text: TextEdit::new(""),
            query_find_visible: false,
            query_find_generation: 0,
            query_local_sort: None,
            query_local_sort_generation: 0,
        }
    }

    pub fn restore(self, model: &mut QueryConsoleModel) -> GridState {
        model.editor = self.editor;
        model.row_limit = self.row_limit;
        model.message = self.message;
        model.error = self.error;
        model.result_rows = self.result_rows;
        model.has_more = self.has_more;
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
