//! Mounts typed grid cell intents onto the existing Browse and SQL workspaces.
use super::*;
use crate::cell_editor::{CellEditorController, CellReadResult};
use crate::grid::cell_menu::{
    set_sql_result_menu, CellMenuIntent as Intent, CellTarget, CellValue, RelatedTable,
};
use crate::grid::GridStateAccess;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_READ_ID: AtomicU64 = AtomicU64::new(1);

const SQL_MISSING_PRIMARY_KEY_MESSAGE: &str =
    "This query must select the table's primary-key columns before a row can be captured.";

#[cfg(test)]
thread_local! {
    static TEST_RELATED_TABLE: std::cell::RefCell<Option<RelatedTable>> =
        std::cell::RefCell::new(None);
}

pub(super) struct PendingRead {
    model: cell_editor_view::CellEditorModel,
    target: CellTarget,
    intent: Intent,
    route: Route,
    tab_id: String,
    generation: u64,
    operation_id: u64,
}

pub(super) fn dispatch(state: &mut State, target: CellTarget, intent: Intent, tx: &mut Tx) {
    // A new user action supersedes any outstanding read for a prior menu.
    state.pending_cell_menu_read = None;
    let grid = state.grid_state();
    if !target_is_current(grid, &target) {
        state.error = Some("Cell action expired. Open the menu again.".into());
        return;
    }
    let tab_id = active_tab_id(state);
    let generation = if state.route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    if state.route == Route::Browse
        && (!state.has_page
            || state.grid_key.as_deref() != Some(target.table_key.as_str())
            || state
                .profile
                .as_deref()
                .zip(state.database.as_deref())
                .zip(state.table.as_deref())
                .map(|((profile, database), table)| grid_table_key(profile, database, table))
                .as_deref()
                != Some(target.table_key.as_str())
            || state.tabs.as_ref().is_some_and(|tabs| {
                let identity = &tabs.active().identity;
                identity.profile_id.as_deref() != state.profile.as_deref()
                    || identity.database.as_deref() != state.database.as_deref()
                    || identity.table.as_deref() != state.table.as_deref()
            }))
    {
        state.error = Some("Cell action expired because its table or page changed.".into());
        return;
    }
    if matches!(intent, Intent::DeleteRow(_)) {
        crate::row_delete_host::request(state, &target);
        return;
    }
    // Row-format copies own their truncation handling: they load the missing
    // values on demand instead of refusing the copy.
    if let Intent::CopyRowAs(format) = intent {
        crate::copy_selection_as(state, format, tx);
        return;
    }
    if matches!(target.value, CellValue::Truncated) && !matches!(intent, Intent::Open) {
        resolve_truncated(state, target, intent, tab_id, generation);
        return;
    }
    perform(state, &target, intent, canonical(&target.value), tx);
}

fn canonical(value: &CellValue) -> cell_filter_actions::CanonicalCellValue {
    use cell_filter_actions::CanonicalCellValue as C;
    match value {
        CellValue::Null => C::Null,
        CellValue::Complete(v) => C::Complete(v.clone()),
        CellValue::Truncated => C::Truncated,
    }
}

/// Resolves one FK target for the current browse cell from the in-memory
/// schema tier. This is the seam `GridStateAccess::related_table_for` delegates
/// to; the default grid behavior stays unchanged for every other host.
pub(super) fn related_table_for(state: &State, target: &CellTarget) -> Option<RelatedTable> {
    set_sql_result_menu(state.route == Route::Sql);
    if state.route == Route::Sql
        || !matches!(target.value, CellValue::Complete(_) | CellValue::Truncated)
    {
        return None;
    }
    #[cfg(test)]
    if let Some(related) = TEST_RELATED_TABLE.with(|cell| cell.borrow().clone()) {
        return Some(related);
    }
    let (Some(profile), Some(database), Some(table), Some(engine)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
        state.engine.clone(),
    ) else {
        return None;
    };
    if target.table_key != grid_table_key(&profile, &database, &table) {
        return None;
    }
    let fk = engine.cached_foreign_key(&profile, &database, &table, &target.column_name)?;
    Some(RelatedTable {
        table: fk.referenced_table,
        column: fk.referenced_column,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RelatedRowJump {
    pub table: String,
    pub filter: TableFilterInput,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RelatedRowError {
    NullValue,
    TruncatedValue,
}

/// Builds the equality filter for a one-hop jump. The filter uses the engine's
/// existing `TableFilterInput` shape, so it travels through the same validated
/// server-side filter pushdown as a user-typed filter — never a new SQL path.
pub(super) fn related_row_jump(
    related: &RelatedTable,
    value: &cell_filter_actions::CanonicalCellValue,
) -> Result<RelatedRowJump, RelatedRowError> {
    let value = match value {
        cell_filter_actions::CanonicalCellValue::Complete(value) => value.clone(),
        cell_filter_actions::CanonicalCellValue::Null => return Err(RelatedRowError::NullValue),
        cell_filter_actions::CanonicalCellValue::Truncated => {
            return Err(RelatedRowError::TruncatedValue);
        }
    };
    Ok(RelatedRowJump {
        table: related.table.clone(),
        filter: TableFilterInput {
            column: related.column.clone(),
            operator: TableFilterOperator::Equal,
            value: Some(value),
            second_value: None,
        },
    })
}

fn resolve_truncated(
    state: &mut State,
    target: CellTarget,
    intent: Intent,
    tab_id: String,
    generation: u64,
) {
    if state.route != Route::Browse {
        state.error = Some(
            "This SQL result preview cannot be resolved safely to a source table cell.".into(),
        );
        return;
    }
    let (Some(profile), Some(database), Some(table)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        return;
    };
    let access = state
        .profiles
        .iter()
        .find(|p| p.id == profile)
        .map(|p| p.access_mode)
        .unwrap_or(ProfileAccessMode::ReadOnly);
    let model = match cell_editor_view::model_from_grid(
        &state.grid,
        target.source_row,
        target.schema_column,
        format!("cell-menu:{}:{}", tab_id, generation),
        profile,
        database,
        table,
        generation,
        access,
    ) {
        Ok(model) => model,
        Err(_) => {
            state.error =
                Some("This cell has no safe ordered primary key for a complete read.".into());
            return;
        }
    };
    let mut model = model;
    let request = match model.begin_full_value_read() {
        Ok(request) => request,
        Err(_) => {
            state.error =
                Some("This cell has no safe ordered primary key for a complete read.".into());
            return;
        }
    };
    let Some(engine) = state.engine.clone() else {
        state.error = Some("Engine unavailable".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.error =
            Some("Could not load the complete cell value. Reopen the menu to retry.".into());
        return;
    };
    let operation_id = NEXT_READ_ID.fetch_add(1, Ordering::Relaxed);
    state.pending_cell_menu_read = Some(PendingRead {
        model,
        target: target.clone(),
        intent,
        route: state.route,
        tab_id,
        generation,
        operation_id,
    });
    std::thread::spawn(move || {
        let result =
            CellEditorController::run_read(&cell_editor::FfiCellEditorApi::new(engine), request);
        handle.update(move |s, tx| complete_read(s, operation_id, result, tx));
    });
    state.status = "Loading complete cell value".into();
}

struct ResolvedRead {
    target: CellTarget,
    intent: Intent,
    value: cell_filter_actions::CanonicalCellValue,
}

fn resolve_read(
    state: &mut State,
    operation_id: u64,
    result: CellReadResult,
) -> Result<Option<ResolvedRead>, ()> {
    // A worker callback can only consume the intent that launched that exact
    // operation. A late callback leaves a newer intent for its own worker.
    if !state
        .pending_cell_menu_read
        .as_ref()
        .is_some_and(|pending| pending.operation_id == operation_id)
    {
        return Ok(None);
    }
    let Some(mut pending) = state.pending_cell_menu_read.take() else {
        return Ok(None);
    };
    let tab_id = active_tab_id(state);
    let generation = if pending.route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    let grid = if pending.route == Route::Sql {
        &state.query_grid
    } else {
        &state.grid
    };
    let browse_context_is_current = pending.route != Route::Browse
        || (state.has_page
            && state.grid_key.as_deref() == Some(pending.target.table_key.as_str())
            && state
                .profile
                .as_deref()
                .zip(state.database.as_deref())
                .zip(state.table.as_deref())
                .map(|((profile, database), table)| grid_table_key(profile, database, table))
                .as_deref()
                == Some(pending.target.table_key.as_str())
            && state.tabs.as_ref().is_none_or(|tabs| {
                let identity = &tabs.active().identity;
                identity.profile_id.as_deref() == state.profile.as_deref()
                    && identity.database.as_deref() == state.database.as_deref()
                    && identity.table.as_deref() == state.table.as_deref()
            }));
    if state.route != pending.route
        || tab_id != pending.tab_id
        || generation != pending.generation
        || !browse_context_is_current
        || !target_is_current(grid, &pending.target)
    {
        return Ok(None);
    }
    let Some(controller) = pending.model.controller.as_mut() else {
        return Ok(None);
    };
    if controller.accept_read(result).is_err() {
        return Err(());
    }
    let value = match controller.value() {
        cell_editor::CellValue::Null => CellValue::Null,
        cell_editor::CellValue::Text(v) => CellValue::Complete(v.clone()),
    };
    pending.target.value = value.clone();
    Ok(Some(ResolvedRead {
        target: pending.target,
        intent: pending.intent,
        value: canonical(&value),
    }))
}

fn complete_read(state: &mut State, operation_id: u64, result: CellReadResult, tx: &mut Tx) {
    complete_read_with(
        state,
        operation_id,
        result,
        |state, target, intent, value| perform(state, target, intent, value, tx),
    );
}

fn complete_read_with(
    state: &mut State,
    operation_id: u64,
    result: CellReadResult,
    apply: impl FnOnce(&mut State, &CellTarget, Intent, cell_filter_actions::CanonicalCellValue),
) {
    match resolve_read(state, operation_id, result) {
        Ok(Some(resolved)) => apply(state, &resolved.target, resolved.intent, resolved.value),
        Ok(None) => {}
        Err(()) => state.error = Some("Could not load the complete cell value.".into()),
    }
}

fn perform(
    state: &mut State,
    target: &CellTarget,
    intent: Intent,
    value: cell_filter_actions::CanonicalCellValue,
    tx: &mut Tx,
) {
    let sql_route = state.route == Route::Sql;
    match intent {
        Intent::CopyRowAs(_) => return,
        Intent::CopyValue => match &value {
            cell_filter_actions::CanonicalCellValue::Null => tx.copy("NULL"),
            cell_filter_actions::CanonicalCellValue::Complete(v) => tx.copy(v.clone()),
            _ => return,
        },
        Intent::Filter(_operator) if sql_route => {
            state.error = Some("Browse filters cannot be applied to SQL result cells.".into())
        }
        Intent::Filter(operator) => {
            let columns = state.grid.column_metadata();
            let column = columns.iter().find(|c| c.name == target.column_name);
            match cell_filter_actions::filter_row(column, operator, &value) {
                Ok(Some(action)) => {
                    let added = action.into_filter_input();
                    let mut filters = state.browse.filters.clone();
                    filters.push(added.clone());
                    let mut drafts = state.filter_editor.draft_rows();
                    drafts.push(filter_editor::FilterRowDraft {
                        enabled: true,
                        column: added.column.clone(),
                        operator,
                        value: added.value.clone().unwrap_or_default(),
                        second_value: String::new(),
                    });
                    state.filter_editor.restore(&columns, &filters, &drafts);
                    state.browse.filters = filters;
                    state.browse.filter_draft = state.filter_editor.draft_rows();
                    state.browse.offset = 0;
                    state
                        .filter_value
                        .replace_text(added.value.unwrap_or_default());
                    state.filter_column = Some(added.column);
                    request_table_page(state, true, None);
                    state.status = crate::filter_host::FILTER_APPLIED_STATUS.into();
                    state.error = None;
                }
                Ok(None) => state.error = Some("This value cannot be used by that filter.".into()),
                Err(_) => {
                    state.error = Some("Load the complete cell value before filtering.".into())
                }
            }
        }
        Intent::CopyFilterClause => {
            match cell_filter_actions::sql_clause(&target.column_name, &value) {
                Ok(clause) => {
                    tx.copy(clause);
                    state.status = "Filter clause copied".into();
                    state.error = None;
                }
                Err(_) => {
                    state.error =
                        Some("Load the complete cell value before copying a filter clause.".into())
                }
            }
        }
        Intent::AddToScratchpad if sql_route => {
            let columns = state.query_grid.column_metadata();
            let raw = match &value {
                cell_filter_actions::CanonicalCellValue::Null => None,
                cell_filter_actions::CanonicalCellValue::Complete(v) => Some(v.clone()),
                _ => {
                    state.error = Some("Load the complete cell value before capturing it.".into());
                    return;
                }
            };
            if target.source_row >= state.query_grid.row_count()
                || target.schema_column >= columns.len()
                || state
                    .query_grid
                    .cell_is_truncated(target.source_row, target.schema_column)
            {
                state.error = Some("This SQL result cell is only a truncated preview.".into());
                return;
            }
            let primary_keys = columns
                .iter()
                .enumerate()
                .filter(|(_, column)| column.column_key == "PRI")
                .map(|(index, column)| (index, column.name.clone()))
                .collect::<Vec<_>>();
            if primary_keys.iter().any(|(index, _)| {
                state
                    .query_grid
                    .cell_is_truncated(target.source_row, *index)
            }) {
                state.error = Some(SQL_MISSING_PRIMARY_KEY_MESSAGE.into());
                return;
            }
            let row_values = (0..columns.len())
                .map(|index| {
                    state
                        .query_grid
                        .raw_cell_value(target.source_row, index)
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>();
            let (Some(profile), Some(database)) = (state.profile.clone(), state.database.clone())
            else {
                state.error = Some("SQL result source context is no longer present.".into());
                return;
            };
            let entry = scratchpad::ScratchpadEntry::capture_sql_result(
                state.table.clone().unwrap_or_else(|| "SQL result".into()),
                target.column_name.clone(),
                raw.as_deref(),
                profile,
                database,
                &primary_keys,
                &row_values,
            );
            state.scratchpad.add(entry);
            state.status = "SQL result cell added to scratchpad".into();
            state.error = None;
        }
        Intent::AddToScratchpad => {
            let columns = state.grid.column_metadata();
            let raw = match &value {
                cell_filter_actions::CanonicalCellValue::Null => None,
                cell_filter_actions::CanonicalCellValue::Complete(v) => Some(v.clone()),
                _ => {
                    state.error = Some("Load the complete cell value before capturing it.".into());
                    return;
                }
            };
            let primary_keys = columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.column_key == "PRI")
                .map(|(i, c)| (i, c.name.clone()))
                .collect::<Vec<_>>();
            if primary_keys
                .iter()
                .any(|(index, _)| state.grid.cell_is_truncated(target.source_row, *index))
            {
                state.error = Some("Scratchpad capture needs complete primary-key values; refresh this page first.".into());
                return;
            }
            let row_values = (0..columns.len())
                .map(|i| {
                    state
                        .grid
                        .raw_cell_value(target.source_row, i)
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>();
            let entry = scratchpad::ScratchpadEntry::capture(
                state.table.clone().unwrap_or_default(),
                target.column_name.clone(),
                raw.as_deref(),
                state.profile.clone().unwrap_or_default(),
                state.database.clone().unwrap_or_default(),
                &primary_keys,
                &row_values,
            );
            state.scratchpad.add(entry);
            state.status = "Cell added to scratchpad".into();
            state.error = None;
        }
        Intent::CopyLocalIso => {
            let Some(raw) = (match &value {
                cell_filter_actions::CanonicalCellValue::Complete(v) => Some(v.as_str()),
                _ => None,
            }) else {
                return;
            };
            let zone = timestamp_host::system_local_zone();
            let Some(zone) = zone else {
                state.error = Some("Local time zone is unavailable.".into());
                return;
            };
            let Some(iso) = timestamp_formatter::local_iso(
                raw,
                timestamp_formatter::Interpretation::default(),
                &zone,
            ) else {
                state.error = Some("This value cannot be converted to local ISO.".into());
                return;
            };
            tx.copy(iso);
            state.status = "Local ISO value copied".into();
            state.error = None;
        }
        Intent::Open if !sql_route => {
            cell_host::open(state, target.source_row, target.schema_column)
        }
        Intent::Open => cell_host::open_query(state, target.source_row, target.schema_column),
        Intent::InspectRow => {
            if sql_route {
                query::query_view::inspect_query_row(state, target.source_row, tx);
            } else {
                if let Some(id) = state
                    .grid
                    .row_identity_at(target.source_row)
                    .map(str::to_owned)
                {
                    state.grid.table_state_mut().select(id);
                }
                state.grid.remember_hovered_cell_for_row(target.source_row);
                state.inspector = grid::inspector::inspect_row(&state.grid, target.source_row);
            }
        }
        Intent::OpenRelatedRow if sql_route => {
            state.error = Some("Foreign-key jumps cannot be applied to SQL result cells.".into());
        }
        Intent::OpenRelatedRow => {
            let Some(related) = related_table_for(state, target) else {
                state.error = Some("This column has no cached foreign-key target.".into());
                return;
            };
            let jump = match related_row_jump(&related, &value) {
                Ok(jump) => jump,
                Err(RelatedRowError::NullValue) => {
                    state.error = Some("A NULL value has no referenced row to open.".into());
                    return;
                }
                Err(RelatedRowError::TruncatedValue) => {
                    state.error = Some("Load the complete cell value before jumping.".into());
                    return;
                }
            };
            let same_table = state.table.as_deref() == Some(jump.table.as_str());
            if same_table {
                state.browse.filters = vec![jump.filter.clone()];
                state.browse.filter_draft.clear();
                state.browse.offset = 0;
                state.filter_editor_key = None;
                state
                    .filter_value
                    .replace_text(jump.filter.value.clone().unwrap_or_default());
                state.filter_column = Some(jump.filter.column.clone());
                let columns = state.grid.column_metadata();
                state
                    .filter_editor
                    .restore(&columns, &state.browse.filters, &[]);
                // A self-referential FK needs no table switch, so the ordinary
                // filter path is the one that must refetch. Without this the
                // grid keeps the unfiltered snapshot while the status claims
                // the jump succeeded.
                request_table_page(state, true, None);
                state.status = format!("Opened referenced rows in {}", jump.table);
                state.error = None;
                return;
            }
            if let (Some(profile), Some(database)) = (state.profile.clone(), state.database.clone())
            {
                let ui_key = tabs_host::contextual_ui_key(state, &profile, &database, &jump.table);
                let mut destination = state.ui_sessions.get(&ui_key);
                destination.filters = vec![jump.filter.clone()];
                destination.filter_draft.clear();
                destination.offset = 0;
                state.ui_sessions.save(ui_key, destination);
            }
            // The normal table-switch path restores that table's UI session,
            // including the equality filter injected above, and issues exactly
            // one page request through the regular server-side filter path.
            crate::choose_table(state, jump.table.clone(), false);
            state.status = format!("Opened referenced rows in {}", jump.table);
            state.error = None;
        }
        Intent::DeleteRow(_) => {
            state.error = Some("Row deletion must be requested before value resolution.".into())
        }
    }
}

fn active_tab_id(state: &State) -> String {
    state
        .tabs
        .as_ref()
        .map(|tabs| tabs.active().id.clone())
        .unwrap_or_default()
}

/// Column identity embeds schema generation; raw/null/truncation checks also
/// prevent a same-index replacement from inheriting an old menu target.
fn target_is_current(grid: &grid::GridState, target: &CellTarget) -> bool {
    let columns = grid.column_metadata();
    let Some(column) = columns.get(target.schema_column) else {
        return false;
    };
    if grid.table_key() != target.table_key
        || grid.column_identity_at(target.schema_column) != Some(target.column_identity.as_str())
        || grid.row_identity_at(target.source_row).is_none()
        || column.name != target.column_name
        || column.data_type != target.data_type
    {
        return false;
    }
    let current = if grid.cell_is_truncated(target.source_row, target.schema_column) {
        CellValue::Truncated
    } else if grid
        .raw_cell_value(target.source_row, target.schema_column)
        .is_none()
    {
        CellValue::Null
    } else {
        CellValue::Complete(
            grid.raw_cell_value(target.source_row, target.schema_column)
                .unwrap_or_default()
                .to_owned(),
        )
    };
    current == target.value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_editor::{CellEditorApi, CellEditorError};
    use crate::filter_editor::FilterOperator;
    use crate::query::query_view::QueryConsoleHost;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord, TablePageRecord};

    struct FakeApi(Result<Option<String>, CellEditorError>);

    impl CellEditorApi for FakeApi {
        fn read_cell(
            &self,
            _target: &cell_editor::CellTarget,
        ) -> Result<Option<String>, CellEditorError> {
            self.0.clone()
        }

        fn preview_cell_update(
            &self,
            _target: &cell_editor::CellTarget,
            _input: my_dbms_ffi::CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            unreachable!("cell menu only issues reads")
        }

        fn update_cell(
            &self,
            _target: &cell_editor::CellTarget,
            _input: my_dbms_ffi::CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            unreachable!("cell menu only issues reads")
        }
    }

    fn query_fixture() -> State {
        let mut state = State::default();
        state.route = Route::Sql;
        state.profile = Some("profile-1".into());
        state.database = Some("database-1".into());
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "value".into(),
                data_type: "VARCHAR(32)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["query-value".into()],
                binary_values: Vec::new(),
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
            schema_generation: 1,
            effective_sort: None,
        };
        state.query_prepared = grid::prepare_page("query:fixture", &page, None).ok();
        state.install_query_page(page);
        state
    }

    fn fixture() -> State {
        let mut state = State::default();
        super::super::fixture_grid_scene(&mut state);
        state
    }

    fn menu_target(grid: &grid::GridState, row: usize, column: usize) -> CellTarget {
        let metadata = grid.column_metadata();
        let value = if grid.cell_is_truncated(row, column) {
            CellValue::Truncated
        } else if let Some(raw) = grid.raw_cell_value(row, column) {
            CellValue::Complete(raw.to_owned())
        } else {
            CellValue::Null
        };
        CellTarget {
            table_key: grid.table_key().to_owned(),
            schema_generation: 1,
            source_row: row,
            schema_column: column,
            column_identity: grid.column_identity_at(column).unwrap().to_owned(),
            column_name: metadata[column].name.clone(),
            data_type: metadata[column].data_type.clone(),
            value,
        }
    }

    fn start_fake_read(
        state: &mut State,
        operation_id: u64,
        intent: Intent,
    ) -> cell_editor::CellReadRequest {
        let target = menu_target(&state.grid, 2, 4);
        assert_eq!(target.value, CellValue::Truncated);
        let profile = state.profile.clone().unwrap();
        let database = state.database.clone().unwrap();
        let table = state.table.clone().unwrap();
        let tab_id = active_tab_id(state);
        let generation = state.page_generation;
        let mut model = cell_editor_view::model_from_grid(
            &state.grid,
            target.source_row,
            target.schema_column,
            format!("cell-menu:{tab_id}:{generation}"),
            profile,
            database,
            table,
            generation,
            ProfileAccessMode::ReadOnly,
        )
        .unwrap();
        let request = model.begin_full_value_read().unwrap();
        state.pending_cell_menu_read = Some(PendingRead {
            model,
            target,
            intent,
            route: state.route,
            tab_id,
            generation,
            operation_id,
        });
        request
    }

    fn fake_result(
        api_result: Result<Option<String>, CellEditorError>,
        request: cell_editor::CellReadRequest,
    ) -> CellReadResult {
        CellEditorController::run_read(&FakeApi(api_result), request)
    }

    #[test]
    fn dispatch_still_rejects_a_target_after_the_table_or_page_changed() {
        let mut state = fixture();
        let target = menu_target(&state.grid, 0, 1);
        // A real table change: the old grid snapshot is still installed, but
        // the navigation context now belongs to another table.
        crate::choose_table(&mut state, "another_table".into(), false);
        dispatch(&mut state, target.clone(), Intent::Open, &mut Tx::default());
        assert!(state.cell_editor.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("Cell action expired because its table or page changed.")
        );

        // A replaced page for the same table is equally stale.
        let mut state = fixture();
        state.error = None;
        state.grid_key = None;
        dispatch(&mut state, target, Intent::Open, &mut Tx::default());
        assert!(state.cell_editor.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("Cell action expired because its table or page changed.")
        );
    }

    #[test]
    fn related_row_jump_builds_one_equality_filter_on_the_referenced_column() {
        let related = RelatedTable {
            table: "customers".into(),
            column: "id".into(),
        };
        let jump = related_row_jump(
            &related,
            &cell_filter_actions::CanonicalCellValue::Complete("42".into()),
        )
        .expect("complete value produces a jump");
        assert_eq!(jump.table, "customers");
        assert_eq!(jump.filter.column, "id");
        assert_eq!(jump.filter.operator, TableFilterOperator::Equal);
        assert_eq!(jump.filter.value.as_deref(), Some("42"));
        assert_eq!(jump.filter.second_value, None);
    }

    #[test]
    fn related_row_jump_rejects_null_and_truncated_values() {
        let related = RelatedTable {
            table: "customers".into(),
            column: "id".into(),
        };
        assert_eq!(
            related_row_jump(&related, &cell_filter_actions::CanonicalCellValue::Null),
            Err(RelatedRowError::NullValue)
        );
        assert_eq!(
            related_row_jump(
                &related,
                &cell_filter_actions::CanonicalCellValue::Truncated
            ),
            Err(RelatedRowError::TruncatedValue)
        );
    }

    #[test]
    fn self_referential_fk_jump_installs_the_filter_and_requests_a_page() {
        let mut state = fixture();
        let artifact_dir =
            std::env::temp_dir().join(format!("mydbms-rune-self-fk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        let engine = ExplorerEngine::open(
            artifact_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("isolated test engine");
        state.engine = Some(engine);

        let source_table = state.table.clone().expect("fixture table");
        TEST_RELATED_TABLE.with(|cell| {
            *cell.borrow_mut() = Some(RelatedTable {
                table: source_table.clone(),
                column: "id".into(),
            });
        });
        let target = menu_target(&state.grid, 0, 0);
        let value = canonical(&target.value);
        let before_generation = state.page_generation;
        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            value,
            &mut Tx::default(),
        );
        TEST_RELATED_TABLE.with(|cell| *cell.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&artifact_dir);

        assert_eq!(state.browse.filters.len(), 1);
        assert_eq!(state.browse.filters[0].column, "id");
        assert_eq!(state.browse.filters[0].operator, TableFilterOperator::Equal);
        assert_eq!(state.browse.offset, 0);
        assert!(
            state.page_generation > before_generation,
            "a self-referential jump must request a fresh filtered page"
        );
        assert_eq!(
            state.status,
            format!("Opened referenced rows in {}", source_table)
        );
    }

    #[test]
    fn related_table_for_is_absent_without_an_engine_or_fk_metadata() {
        let mut state = fixture();
        let target = menu_target(&state.grid, 0, 0);
        assert!(related_table_for(&state, &target).is_none());
        state.engine = None;
        assert!(related_table_for(&state, &target).is_none());
        state.route = Route::Sql;
        assert!(related_table_for(&state, &target).is_none());
    }

    #[test]
    fn sql_route_host_omits_unusable_actions_and_reports_missing_pk_columns() {
        assert_eq!(
            SQL_MISSING_PRIMARY_KEY_MESSAGE,
            "This query must select the table's primary-key columns before a row can be captured."
        );
        let mut state = fixture();
        state.route = Route::Sql;
        let target = menu_target(&state.grid, 0, 0);
        assert!(related_table_for(&state, &target).is_none());
        let actions = crate::grid::cell_menu::actions_for_target_with_related(&target, None);
        set_sql_result_menu(false);
        assert!(!actions
            .iter()
            .any(|action| matches!(action, Intent::Filter(_))));
        assert!(!actions.contains(&Intent::OpenRelatedRow));
        assert!(actions.contains(&Intent::CopyFilterClause));

        perform(
            &mut state,
            &target,
            Intent::Filter(FilterOperator::Equal),
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Browse filters cannot be applied to SQL result cells.")
        );

        let no_key = crate::grid::cell_menu::CellTarget {
            table_key: "query:p:d:1".into(),
            schema_generation: 1,
            source_row: 0,
            schema_column: 1,
            column_identity: "column".into(),
            column_name: "note".into(),
            data_type: "TEXT".into(),
            value: CellValue::Complete("value".into()),
        };
        state.error = None;
        crate::grid::cell_menu::set_sql_result_menu(true);
        let sql_actions = crate::grid::cell_menu::actions_for_target_with_related(&no_key, None);
        crate::grid::cell_menu::set_sql_result_menu(false);
        assert!(!sql_actions
            .iter()
            .any(|action| matches!(action, Intent::Filter(_))));
    }

    #[test]
    fn complete_read_uses_full_value_and_the_exact_requested_action() {
        let mut state = fixture();
        let request = start_fake_read(&mut state, 40, Intent::CopyFilterClause);
        let mut applied = None;
        complete_read_with(
            &mut state,
            40,
            fake_result(Ok(Some("{\"full\":true}".into())), request),
            |_, target, intent, value| applied = Some((target.clone(), intent, value)),
        );
        let (target, intent, value) = applied.expect("matching completion applies its action");
        assert_eq!(intent, Intent::CopyFilterClause);
        assert_eq!(target.value, CellValue::Complete("{\"full\":true}".into()));
        assert_eq!(
            value,
            cell_filter_actions::CanonicalCellValue::Complete("{\"full\":true}".into())
        );
        assert!(state.pending_cell_menu_read.is_none());
    }

    #[test]
    fn old_completion_cannot_consume_a_newer_pending_action() {
        let mut state = fixture();
        let old_request = start_fake_read(&mut state, 50, Intent::CopyValue);
        let newer_request = start_fake_read(&mut state, 51, Intent::CopyFilterClause);
        let old_result = fake_result(Ok(Some("old full value".into())), old_request);

        let mut applied = false;
        complete_read_with(&mut state, 50, old_result, |_, _, _, _| applied = true);
        assert!(!applied);
        assert_eq!(
            state
                .pending_cell_menu_read
                .as_ref()
                .map(|pending| pending.operation_id),
            Some(51)
        );

        let new_result = fake_result(Ok(Some("new full value".into())), newer_request);
        complete_read_with(&mut state, 51, new_result, |_, target, intent, value| {
            applied = true;
            assert_eq!(intent, Intent::CopyFilterClause);
            assert_eq!(target.value, CellValue::Complete("new full value".into()));
            assert_eq!(
                value,
                cell_filter_actions::CanonicalCellValue::Complete("new full value".into())
            );
        });
        assert!(applied);
        assert!(state.pending_cell_menu_read.is_none());
    }

    #[test]
    fn changed_route_tab_page_or_schema_invalidates_without_resolving_intent() {
        for context_change in ["route", "tab", "page", "schema"] {
            let mut state = fixture();
            let request = start_fake_read(&mut state, 60, Intent::CopyValue);
            match context_change {
                "route" => state.route = Route::Sql,
                "tab" => state.tabs.as_mut().unwrap().active_mut().id = "other-tab".into(),
                "page" => state.page_generation += 1,
                "schema" => {
                    state
                        .pending_cell_menu_read
                        .as_mut()
                        .unwrap()
                        .target
                        .column_identity = "replacement-schema-column".into();
                }
                _ => unreachable!(),
            }
            let result = fake_result(Ok(Some("must not escape".into())), request);

            let mut applied = false;
            complete_read_with(&mut state, 60, result, |_, _, _, _| applied = true);
            assert!(!applied, "{context_change}");
            assert!(state.pending_cell_menu_read.is_none(), "{context_change}");
            assert!(state.browse.filters.is_empty(), "{context_change}");
            assert!(state.error.is_none(), "{context_change}");
        }
    }

    #[test]
    fn failed_worker_read_returns_safe_error_and_never_resolves_partial_value() {
        let mut state = fixture();
        let request = start_fake_read(&mut state, 70, Intent::Filter(FilterOperator::Equal));
        let result = fake_result(Err(CellEditorError::ApiFailure), request);

        complete_read_with(&mut state, 70, result, |_, _, _, _| {
            panic!("failed read must not apply the truncated preview")
        });
        assert!(state.pending_cell_menu_read.is_none());
        assert!(state.browse.filters.is_empty());
        assert_eq!(
            state.error.as_deref(),
            Some("Could not load the complete cell value.")
        );
    }

    #[test]
    fn missing_worker_handle_reports_why_the_complete_value_was_not_loaded() {
        let mut state = fixture();
        let artifact_dir =
            std::env::temp_dir().join(format!("mydbms-rune-menu-no-handle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        state.engine = Some(
            ExplorerEngine::open(
                artifact_dir
                    .join("state.sqlite")
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated test engine"),
        );

        let target = menu_target(&state.grid, 2, 4);
        assert_eq!(target.value, CellValue::Truncated);
        let tab_id = active_tab_id(&state);
        let generation = state.page_generation;
        resolve_truncated(&mut state, target, Intent::CopyValue, tab_id, generation);
        let _ = std::fs::remove_dir_all(&artifact_dir);

        assert!(state.pending_cell_menu_read.is_none());
        assert!(state
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Could not load the complete cell value"));
    }

    #[test]
    fn truncated_sql_preview_and_missing_safe_key_cannot_start_a_full_read() {
        let mut state = fixture();
        state.route = Route::Sql;
        let sql_target = menu_target(&state.grid, 2, 4);
        let tab_id = active_tab_id(&state);
        let generation = state.query_generation;
        resolve_truncated(
            &mut state,
            sql_target,
            Intent::CopyValue,
            tab_id,
            generation,
        );
        assert!(state.pending_cell_menu_read.is_none());
        assert!(state
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("SQL result preview"));

        state.route = Route::Browse;
        state.error = None;
        let table_key = grid_table_key("fixture-profile", "fixture_database", "no_pk_table");
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "payload".into(),
                data_type: "TEXT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["bounded preview".into()],
                binary_values: Vec::new(),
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
            schema_generation: 2,
            effective_sort: None,
        };
        state
            .grid
            .install_page(grid::prepare_page(table_key.clone(), &page, None).unwrap());
        state.grid_key = Some(table_key);
        let target = menu_target(&state.grid, 0, 0);
        let tab_id = active_tab_id(&state);
        let generation = state.page_generation;
        resolve_truncated(&mut state, target, Intent::CopyValue, tab_id, generation);
        assert!(state.pending_cell_menu_read.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("This cell has no safe ordered primary key for a complete read.")
        );
    }

    #[test]
    fn dispatch_rejects_a_changed_value_and_routes_row_deletion_first() {
        let mut state = fixture();
        let mut stale = menu_target(&state.grid, 0, 1);
        stale.value = CellValue::Complete("replacement".into());
        dispatch(&mut state, stale, Intent::Open, &mut Tx::default());
        assert_eq!(
            state.error.as_deref(),
            Some("Cell action expired. Open the menu again.")
        );

        let target = menu_target(&state.grid, 0, 1);
        state.error = None;
        dispatch(&mut state, target, Intent::DeleteRow(0), &mut Tx::default());
        assert!(state.cell_editor.is_none());
        assert!(state.row_delete_preview.is_none());
        assert!(state.error.is_some());
    }

    #[test]
    fn browse_intents_cover_copy_filter_clause_scratchpad_and_iso_paths() {
        let mut state = fixture();
        let target = menu_target(&state.grid, 0, 1);
        let complete = canonical(&target.value);
        assert_eq!(
            canonical(&CellValue::Truncated),
            cell_filter_actions::CanonicalCellValue::Truncated
        );

        perform(
            &mut state,
            &target,
            Intent::CopyValue,
            complete.clone(),
            &mut Tx::default(),
        );
        assert!(state.error.is_none());

        perform(
            &mut state,
            &target,
            Intent::CopyFilterClause,
            complete.clone(),
            &mut Tx::default(),
        );
        assert_eq!(state.status, "Filter clause copied");
        assert!(state.error.is_none());

        perform(
            &mut state,
            &target,
            Intent::AddToScratchpad,
            complete.clone(),
            &mut Tx::default(),
        );
        assert_eq!(state.status, "Cell added to scratchpad");
        assert_eq!(state.scratchpad.entries().len(), 1);

        perform(
            &mut state,
            &target,
            Intent::Filter(FilterOperator::Equal),
            complete,
            &mut Tx::default(),
        );
        assert_eq!(state.browse.filters.len(), 1);
        assert_eq!(state.browse.filters[0].column, "event");
        assert_eq!(state.status, crate::filter_host::FILTER_APPLIED_STATUS);

        let null_value = cell_filter_actions::CanonicalCellValue::Null;
        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::CopyValue,
            null_value.clone(),
            &mut Tx::default(),
        );
        assert!(state.error.is_none());
        perform(
            &mut state,
            &target,
            Intent::CopyFilterClause,
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Load the complete cell value before copying a filter clause.")
        );

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::Filter(FilterOperator::Equal),
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Load the complete cell value before filtering.")
        );

        let date_target = menu_target(&state.grid, 0, 3);
        let iso_value = canonical(&date_target.value);
        perform(
            &mut state,
            &date_target,
            Intent::CopyLocalIso,
            iso_value,
            &mut Tx::default(),
        );
        assert_eq!(state.status, "Local ISO value copied");
        assert!(state.error.is_none());

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::CopyLocalIso,
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("This value cannot be converted to local ISO.")
        );
    }

    #[test]
    fn sql_result_intents_report_unusable_actions_and_truncated_previews() {
        let mut state = query_fixture();
        let target = menu_target(&state.query_grid, 0, 0);

        perform(
            &mut state,
            &target,
            Intent::Open,
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(state.error.as_deref(), None);
        let editor = state
            .cell_editor
            .as_ref()
            .expect("read-only query cell detail");
        assert!(editor.read_only);
        assert_eq!(editor.editor.text, "query-value");
        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Foreign-key jumps cannot be applied to SQL result cells.")
        );

        state.error = None;
        state.cell_editor = None;
        let truncated_target = CellTarget {
            value: CellValue::Truncated,
            ..target
        };
        let target = truncated_target;
        perform(
            &mut state,
            &target,
            Intent::AddToScratchpad,
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Load the complete cell value before capturing it.")
        );

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::AddToScratchpad,
            cell_filter_actions::CanonicalCellValue::Complete("full".into()),
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("This SQL result cell is only a truncated preview.")
        );
        assert!(state.scratchpad.is_empty());
    }

    #[test]
    fn browse_scratchpad_capture_rejects_truncated_values_and_accepts_nulls() {
        let mut state = fixture();
        let target = menu_target(&state.grid, 0, 1);
        perform(
            &mut state,
            &target,
            Intent::AddToScratchpad,
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Load the complete cell value before capturing it.")
        );

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::AddToScratchpad,
            cell_filter_actions::CanonicalCellValue::Null,
            &mut Tx::default(),
        );
        assert!(state.error.is_none());
        assert!(!state.scratchpad.is_empty());
        assert_eq!(state.status, "Cell added to scratchpad");

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::CopyValue,
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert!(state.error.is_none());

        state.error = None;
        perform(
            &mut state,
            &target,
            Intent::Filter(FilterOperator::Equal),
            cell_filter_actions::CanonicalCellValue::Null,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("This value cannot be used by that filter.")
        );
    }

    #[test]
    fn related_row_jumps_report_missing_target_null_and_truncated_values() {
        let mut state = fixture();
        TEST_RELATED_TABLE.with(|cell| *cell.borrow_mut() = None);
        let target = menu_target(&state.grid, 0, 0);
        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("This column has no cached foreign-key target.")
        );

        let related = RelatedTable {
            table: "another_table".into(),
            column: "id".into(),
        };
        TEST_RELATED_TABLE.with(|cell| *cell.borrow_mut() = Some(related.clone()));
        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            cell_filter_actions::CanonicalCellValue::Null,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("A NULL value has no referenced row to open.")
        );
        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            cell_filter_actions::CanonicalCellValue::Truncated,
            &mut Tx::default(),
        );
        assert_eq!(
            state.error.as_deref(),
            Some("Load the complete cell value before jumping.")
        );

        perform(
            &mut state,
            &target,
            Intent::OpenRelatedRow,
            canonical(&target.value),
            &mut Tx::default(),
        );
        assert_eq!(state.table.as_deref(), Some("another_table"));
        assert_eq!(state.status, "Opened referenced rows in another_table");
        TEST_RELATED_TABLE.with(|cell| *cell.borrow_mut() = None);
    }

    #[test]
    fn truncated_resolution_settles_every_precondition() {
        let mut state = fixture();
        state.profile = None;
        let truncated = menu_target(&state.grid, 2, 4);
        let tab_id = active_tab_id(&state);
        let generation = state.page_generation;
        resolve_truncated(
            &mut state,
            truncated.clone(),
            Intent::CopyValue,
            tab_id.clone(),
            generation,
        );
        assert!(state.pending_cell_menu_read.is_none());
        assert!(state.error.is_none());

        let mut state = fixture();
        let mut out_of_range = truncated.clone();
        out_of_range.source_row = 99;
        resolve_truncated(
            &mut state,
            out_of_range,
            Intent::CopyValue,
            tab_id.clone(),
            generation,
        );
        assert_eq!(
            state.error.as_deref(),
            Some("This cell has no safe ordered primary key for a complete read.")
        );

        let mut state = fixture();
        state.engine = None;
        resolve_truncated(
            &mut state,
            truncated.clone(),
            Intent::CopyValue,
            tab_id.clone(),
            generation,
        );
        assert_eq!(state.error.as_deref(), Some("Engine unavailable"));

        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        let sink = App::new(AppSpec::new(
            "cell menu sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = Some(sink.handle()));
        let dir = std::env::temp_dir().join(format!(
            "rune-cell-menu-read-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut state = fixture();
        state.engine = Some(
            ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
                .expect("isolated test engine"),
        );
        resolve_truncated(&mut state, truncated, Intent::CopyValue, tab_id, generation);
        assert!(state.pending_cell_menu_read.is_some());
        assert_eq!(state.status, "Loading complete cell value");

        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_routed_and_controllerless_reads_are_discarded() {
        let mut state = fixture();
        let request = start_fake_read(&mut state, 91, Intent::CopyValue);
        state.pending_cell_menu_read.as_mut().unwrap().route = Route::Sql;
        let result = fake_result(Ok(Some("full".into())), request);
        let mut applied = false;
        complete_read_with(&mut state, 91, result, |_, _, _, _| applied = true);
        assert!(!applied);
        assert!(state.pending_cell_menu_read.is_none());

        let mut state = fixture();
        let request = start_fake_read(&mut state, 92, Intent::CopyValue);
        state
            .pending_cell_menu_read
            .as_mut()
            .unwrap()
            .model
            .controller = None;
        let result = fake_result(Ok(Some("full".into())), request);
        complete_read_with(&mut state, 92, result, |_, _, _, _| applied = true);
        assert!(!applied);
        assert!(state.pending_cell_menu_read.is_none());
    }

    #[test]
    fn complete_read_applies_the_resolved_value_to_the_requested_action() {
        let mut state = fixture();
        let request = start_fake_read(&mut state, 93, Intent::CopyValue);
        let result = fake_result(Ok(Some("complete value".into())), request);
        complete_read(&mut state, 93, result, &mut Tx::default());
        assert!(state.pending_cell_menu_read.is_none());
        assert!(state.error.is_none());
    }
}
