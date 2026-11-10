//! Per-tab SQL presentation state. Pages and editor buffers are moved between
//! the active shell and this bounded map, so a tab switch does not clone rows.

use crate::{grid::GridState, query::query_view::QueryConsoleModel};
use rune::TextEdit;

pub struct QueryTabRuntime {
    pub grid: GridState,
    pub editor: TextEdit,
    pub row_limit: u32,
    pub message: String,
    pub error: Option<String>,
    pub result_rows: usize,
    pub has_more: bool,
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
}
