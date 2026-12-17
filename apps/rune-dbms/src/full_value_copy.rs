//! On-demand completion of truncated cell previews before a copy.
//!
//! A bounded page may hold previews instead of full values. Instead of
//! refusing the copy, this reads exactly the missing cells from the engine by
//! primary key, installs them into the retained page, and re-runs the copy.

use crate::*;

/// What to re-run once the missing values are installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Request {
    Selection,
    Typed(grid::TypedExportFormat),
    InspectorRow(usize),
    InspectorField(usize, usize),
}

/// One copy waiting on full values. The generation fences late worker results
/// after the page, table or selection changed.
pub(super) struct Pending {
    generation: u64,
    request: Request,
    /// The page the missing values belong to. A late worker result for an old
    /// page is dropped instead of patching the wrong rows.
    table_key: String,
    context_generation: u64,
}

struct ReadTarget {
    row: usize,
    column: usize,
    column_name: String,
    primary_key_values: Vec<my_dbms_ffi::PrimaryKeyValueInput>,
}

/// Starts loading every truncated cell in the current selection. Returns
/// whether it took over the copy; `false` means there was nothing to load and
/// the caller should proceed (or report its own error).
pub(super) fn begin(state: &mut State, request: Request) -> bool {
    begin_cells(state, request, None)
}

/// Starts loading the truncated cells of one row (or one cell of it) for the
/// row inspector's copy actions.
pub(super) fn begin_inspector(
    state: &mut State,
    row: usize,
    column: Option<usize>,
    request: Request,
) -> bool {
    let columns: Vec<usize> = match column {
        Some(column) => vec![column],
        None => (0..state.grid.column_count()).collect(),
    };
    let cells = columns
        .into_iter()
        .filter(|&column| state.grid.cell_is_truncated(row, column))
        .map(|column| (row, column))
        .collect::<Vec<_>>();
    if cells.is_empty() {
        return false;
    }
    begin_cells(state, request, Some(cells))
}

fn begin_cells(
    state: &mut State,
    request: Request,
    explicit_cells: Option<Vec<(usize, usize)>>,
) -> bool {
    let cells = match explicit_cells {
        Some(cells) => cells,
        None => {
            let rows = state.grid.selected_row_indices();
            if rows.is_empty() {
                return false;
            }
            state.grid.truncated_cells_in_rows(&rows)
        }
    };
    if cells.is_empty() {
        return false;
    }
    let (Some(profile), Some(database), Some(table)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        return false;
    };
    let Some(engine) = state.engine.clone() else {
        return false;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return false;
    };
    let access = state
        .profiles
        .iter()
        .find(|item| item.id == profile)
        .map(|item| item.access_mode)
        .unwrap_or(ProfileAccessMode::ReadOnly);
    let context_generation = if state.route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    let generation = state.full_copy_generation.wrapping_add(1);
    let session = format!("copy-{generation}");
    let mut targets = Vec::new();
    for (row, column) in cells {
        let target = cell_editor_view::target_from_grid(
            &state.grid,
            row,
            column,
            session.clone(),
            profile.clone(),
            database.clone(),
            table.clone(),
            context_generation,
            access,
        );
        match target {
            Ok(target) => targets.push(ReadTarget {
                row,
                column,
                column_name: target.target_column.clone(),
                primary_key_values: target.primary_key_values.clone(),
            }),
            Err(_) => {
                state.status =
                    "The full value needs a complete primary key. Open the cell to read it.".into();
                return true;
            }
        }
    }
    state.full_copy_generation = generation;
    state.full_copy = Some(Pending {
        generation,
        request,
        table_key: state.grid.table_key().to_owned(),
        context_generation,
    });
    state.error = None;
    state.status = format!(
        "Fetching {} full value{}…",
        targets.len(),
        if targets.len() == 1 { "" } else { "s" }
    );
    std::thread::spawn(move || {
        let mut results = Vec::with_capacity(targets.len());
        for target in targets {
            let input = my_dbms_ffi::CellReadInput {
                target_column: target.column_name,
                primary_key_values: target.primary_key_values,
            };
            let result = engine.read_cell(
                session.clone(),
                profile.clone(),
                database.clone(),
                table.clone(),
                input,
            );
            results.push(((target.row, target.column), result));
        }
        handle.update(move |state, tx| complete(state, generation, results, tx));
    });
    true
}

/// Cancels a pending copy, e.g. when its page is replaced.
#[allow(dead_code)]
pub(super) fn clear(state: &mut State) {
    state.full_copy = None;
    state.full_copy_generation = state.full_copy_generation.wrapping_add(1);
}

fn complete(
    state: &mut State,
    generation: u64,
    results: Vec<(
        (usize, usize),
        Result<Option<String>, my_dbms_ffi::ExplorerError>,
    )>,
    tx: &mut Tx,
) {
    if state.full_copy.as_ref().map(|item| item.generation) != Some(generation) {
        return;
    }
    let Some(pending) = state.full_copy.take() else {
        return;
    };
    let current = if state.route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    if current != pending.context_generation || state.grid.table_key() != pending.table_key {
        state.status = "The page changed before its full values arrived".into();
        return;
    }
    let mut failed = 0usize;
    for ((row, column), result) in results {
        match result {
            Ok(value) => state.grid.install_full_cell_value(row, column, value),
            Err(_) => failed += 1,
        }
    }
    if failed > 0 {
        state.status = format!(
            "{failed} full value{} could not be loaded",
            if failed == 1 { "" } else { "s" }
        );
        return;
    }
    match pending.request {
        Request::Selection => crate::copy_grid_selection(state, tx),
        Request::Typed(format) => crate::copy_selection_as(state, format, tx),
        Request::InspectorRow(row) => crate::copy_inspector_row(state, row, tx),
        Request::InspectorField(row, column) => crate::copy_inspector_field(state, row, column, tx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord, TablePageRecord};

    fn truncated_state() -> State {
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "note".into(),
                data_type: "text".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: vec![],
                int64_values: vec![],
                float64_values: vec![],
                string_values: vec!["preview".into()],
                binary_values: vec![],
                truncated_bitmap: vec![1],
            }],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 1,
            schema_generation: 7,
            effective_sort: None,
        };
        let mut state = State::default();
        state
            .grid
            .install_page(grid::prepare_page("profile/db/table", &page, None).unwrap());
        state.page_generation = 5;
        state.full_copy = Some(Pending {
            generation: 3,
            request: Request::Selection,
            table_key: state.grid.table_key().to_owned(),
            context_generation: 5,
        });
        state
    }

    #[test]
    fn a_late_result_for_another_generation_is_dropped() {
        let mut state = truncated_state();
        let mut tx = Tx::default();
        complete(
            &mut state,
            2,
            vec![((0, 0), Ok(Some("full".into())))],
            &mut tx,
        );
        assert!(state.grid.cell_is_truncated(0, 0));
        assert_eq!(
            state.full_copy.as_ref().map(|item| item.generation),
            Some(3)
        );
    }

    #[test]
    fn a_result_for_a_replaced_page_installs_nothing() {
        let mut state = truncated_state();
        state.page_generation = 6;
        let mut tx = Tx::default();
        complete(
            &mut state,
            3,
            vec![((0, 0), Ok(Some("full".into())))],
            &mut tx,
        );
        assert!(state.grid.cell_is_truncated(0, 0));
        assert!(state.full_copy.is_none());
        assert_eq!(
            state.status,
            "The page changed before its full values arrived"
        );
    }

    #[test]
    fn loaded_values_replace_the_previews_before_the_copy_runs_again() {
        let mut state = truncated_state();
        let mut tx = Tx::default();
        complete(
            &mut state,
            3,
            vec![((0, 0), Ok(Some("full".into())))],
            &mut tx,
        );
        assert!(!state.grid.cell_is_truncated(0, 0));
        assert_eq!(state.grid.raw_cell_value(0, 0), Some("full"));
        assert!(state.full_copy.is_none());
    }

    #[test]
    fn a_failed_read_reports_the_count_and_keeps_the_copy_undone() {
        let mut state = truncated_state();
        let mut tx = Tx::default();
        complete(
            &mut state,
            3,
            vec![((0, 0), Err(my_dbms_ffi::ExplorerError::Connection))],
            &mut tx,
        );
        assert!(state.grid.cell_is_truncated(0, 0));
        assert!(state.full_copy.is_none());
        assert_eq!(state.status, "1 full value could not be loaded");
    }

    #[test]
    fn begin_inspector_without_truncated_cells_declines_the_copy() {
        let mut state = State::default();
        assert!(!begin_inspector(
            &mut state,
            0,
            None,
            Request::InspectorRow(0)
        ));
    }
}
