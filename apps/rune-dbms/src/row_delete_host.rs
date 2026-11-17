//! Host-side row delete flow: primary-key targeting, exact SQL preview,
//! destructive confirmation, worker dispatch, stale-completion fencing, and
//! explicit page refresh. No FFI or file work happens on the UI thread.
use crate::*;
use my_dbms_ffi::{PrimaryKeyValueInput, RowDeleteInput, RowDeleteRowInput};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_OPERATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeleteContext {
    pub route: Route,
    pub tab_id: String,
    pub session_id: String,
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub table_key: String,
    pub generation: u64,
    pub row_identities: Vec<String>,
}

#[derive(Clone)]
pub struct PendingPreview {
    pub operation_id: u64,
    pub context: DeleteContext,
    pub input: RowDeleteInput,
    pub row_count: usize,
}

#[derive(Clone)]
pub struct Confirmation {
    pub operation_id: u64,
    pub sql: Vec<String>,
    pub input: RowDeleteInput,
    pub context: DeleteContext,
    pub row_count: usize,
}

#[derive(Clone)]
pub struct PendingDelete {
    pub operation_id: u64,
    pub context: DeleteContext,
}

pub fn access_mode(state: &State) -> ProfileAccessMode {
    state
        .profile
        .as_deref()
        .and_then(|id| state.profiles.iter().find(|profile| profile.id == id))
        .map(|profile| profile.access_mode)
        .unwrap_or(ProfileAccessMode::ReadOnly)
}

/// The cell-menu label is only offered for read-write profiles on tables with
/// a safe primary key. A missing profile is never treated as writable.
pub fn menu_label(
    access_mode: ProfileAccessMode,
    has_primary_key: bool,
    row_count: usize,
) -> Option<String> {
    if access_mode != ProfileAccessMode::ReadWrite || !has_primary_key || row_count == 0 {
        return None;
    }
    Some(if row_count == 1 {
        "Delete Row".into()
    } else {
        format!("Delete {row_count} Rows")
    })
}

fn context_for(state: &State, row_identities: Vec<String>) -> Option<DeleteContext> {
    let route = state.route;
    let generation = if route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    Some(DeleteContext {
        route,
        tab_id: tabs_host::active_tab_id(state),
        session_id: tabs_host::active_session_id(state),
        profile_id: state.profile.clone()?,
        database: state.database.clone()?,
        table: state.table.clone()?,
        table_key: state.grid_key.clone()?,
        generation,
        row_identities,
    })
}

pub fn context_is_current(state: &State, context: &DeleteContext) -> bool {
    let generation = if context.route == Route::Sql {
        state.query_generation
    } else {
        state.page_generation
    };
    if state.route != context.route
        || generation != context.generation
        || tabs_host::active_tab_id(state) != context.tab_id
        || tabs_host::active_session_id(state) != context.session_id
        || state.profile.as_deref() != Some(context.profile_id.as_str())
        || state.database.as_deref() != Some(context.database.as_str())
        || state.table.as_deref() != Some(context.table.as_str())
        || state.grid_key.as_deref() != Some(context.table_key.as_str())
    {
        return false;
    }
    if context.route == Route::Browse {
        if !state.has_page {
            return false;
        }
        let grid = &state.grid;
        if context.row_identities.iter().any(|identity| {
            !(0..grid.row_count()).any(|row| grid.row_identity_at(row) == Some(identity.as_str()))
        }) {
            return false;
        }
    }
    true
}

/// Complete, ordered primary-key identity of one bounded page row. Truncated
/// and missing key values are rejected exactly like cell edits.
pub fn primary_keys_for_row(
    grid: &grid::GridState,
    row: usize,
) -> Option<Vec<PrimaryKeyValueInput>> {
    let columns = grid.column_metadata();
    let mut keys = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        if column.column_key == "PRI" {
            let value = grid
                .raw_cell_value(row, index)
                .filter(|_| !grid.cell_is_truncated(row, index))?;
            keys.push(PrimaryKeyValueInput {
                column: column.name.clone(),
                value: value.to_owned(),
            });
        }
    }
    (!keys.is_empty()).then_some(keys)
}

fn rows_for_target(state: &State, source_row: usize) -> Vec<usize> {
    let selected = state.grid.selected_row_indices();
    if selected.contains(&source_row) {
        selected
    } else {
        vec![source_row]
    }
}

pub fn request(state: &mut State, target: &grid::cell_menu::CellTarget) {
    state.row_delete_preview = None;
    state.row_delete_confirmation = None;
    if access_mode(state) != ProfileAccessMode::ReadWrite {
        state.error = Some(engine::RowDeleteError::ReadOnly.message().into());
        return;
    }
    if state.route != Route::Browse || !state.has_page {
        state.error = Some("Rows can only be deleted from a loaded table page.".into());
        return;
    }
    let rows = rows_for_target(state, target.source_row);
    let mut input_rows = Vec::new();
    let mut identities = Vec::new();
    for row in rows {
        let Some(keys) = primary_keys_for_row(&state.grid, row) else {
            state.error = Some(engine::RowDeleteError::InvalidTarget.message().into());
            return;
        };
        let Some(identity) = state.grid.row_identity_at(row).map(str::to_owned) else {
            state.error = Some(engine::RowDeleteError::InvalidTarget.message().into());
            return;
        };
        identities.push(identity);
        input_rows.push(RowDeleteRowInput {
            primary_key_values: keys,
        });
    }
    let row_count = input_rows.len();
    let input = RowDeleteInput { rows: input_rows };
    let Some(context) = context_for(state, identities) else {
        state.error = Some("The delete target is no longer available.".into());
        return;
    };
    if !context_is_current(state, &context) {
        state.error = Some("The table changed. Open the menu again.".into());
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.error = Some("Engine unavailable".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone()))
    else {
        return;
    };
    let operation_id = NEXT_OPERATION_ID.fetch_add(1, Ordering::Relaxed);
    state.row_delete_preview = Some(PendingPreview {
        operation_id,
        context: context.clone(),
        input: input.clone(),
        row_count,
    });
    std::thread::spawn(move || {
        let api = engine::FfiRowDeleteApi::new(engine);
        let result = engine::preview_row_delete(
            &api,
            context.session_id.clone(),
            context.profile_id.clone(),
            context.database.clone(),
            context.table.clone(),
            input,
        );
        handle.update(move |state, _| complete_preview(state, operation_id, result));
    });
    state.status = "Preparing delete SQL…".into();
    state.error = None;
}

pub fn complete_preview(
    state: &mut State,
    operation_id: u64,
    result: Result<Vec<String>, engine::RowDeleteError>,
) {
    if state
        .row_delete_preview
        .as_ref()
        .is_none_or(|pending| pending.operation_id != operation_id)
    {
        return;
    }
    let Some(pending) = state.row_delete_preview.take() else {
        return;
    };
    if access_mode(state) != ProfileAccessMode::ReadWrite
        || !context_is_current(state, &pending.context)
    {
        return;
    }
    match result {
        Ok(sql) => {
            state.row_delete_confirmation = Some(Confirmation {
                operation_id: pending.operation_id,
                sql,
                input: pending.input,
                context: pending.context,
                row_count: pending.row_count,
            });
            state.status = "Review the SQL, then confirm the delete.".into();
            state.error = None;
        }
        Err(error) => {
            state.error = Some(error.message().into());
            state.status = "Could not preview the delete".into();
        }
    }
}

pub fn confirm(state: &mut State) {
    if access_mode(state) != ProfileAccessMode::ReadWrite {
        state.row_delete_confirmation = None;
        state.error = Some(engine::RowDeleteError::ReadOnly.message().into());
        return;
    }
    let Some(confirmation) = state.row_delete_confirmation.take() else {
        return;
    };
    if !context_is_current(state, &confirmation.context) {
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.error = Some("Engine unavailable".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone()))
    else {
        return;
    };
    let operation_id = confirmation.operation_id;
    let context = confirmation.context.clone();
    std::thread::spawn(move || {
        let api = engine::FfiRowDeleteApi::new(engine);
        let result = engine::delete_rows(
            &api,
            context.session_id.clone(),
            context.profile_id.clone(),
            context.database.clone(),
            context.table.clone(),
            confirmation.input,
        );
        handle.update(move |state, _| complete_delete(state, operation_id, result));
    });
    state.row_delete_pending_delete = Some(PendingDelete {
        operation_id,
        context: confirmation.context,
    });
    state.status = "Deleting rows…".into();
}

pub fn cancel(state: &mut State) {
    state.row_delete_preview = None;
    state.row_delete_confirmation = None;
    state.error = None;
}

/// Applies a fenced completion without touching browse state. Returns the
/// fenced context when a successful delete must refresh the current page.
fn apply_delete_result(
    state: &mut State,
    operation_id: u64,
    result: Result<u64, engine::RowDeleteError>,
) -> Option<DeleteContext> {
    if state
        .row_delete_pending_delete
        .as_ref()
        .is_none_or(|pending| pending.operation_id != operation_id)
    {
        return None;
    }
    let pending = state.row_delete_pending_delete.take()?;
    if !context_is_current(state, &pending.context) {
        return None;
    }
    match result {
        Ok(deleted) => {
            state.error = None;
            state.status = format!(
                "Deleted {deleted} row{}.",
                if deleted == 1 { "" } else { "s" }
            );
            Some(pending.context)
        }
        Err(error) => {
            state.error = Some(error.message().into());
            state.status = "Delete failed".into();
            None
        }
    }
}

pub fn complete_delete_with(
    state: &mut State,
    operation_id: u64,
    result: Result<u64, engine::RowDeleteError>,
    refresh: impl FnOnce(&mut State),
) {
    if apply_delete_result(state, operation_id, result).is_some() {
        refresh(state);
    }
}

pub fn complete_delete(
    state: &mut State,
    operation_id: u64,
    result: Result<u64, engine::RowDeleteError>,
) {
    complete_delete_with(state, operation_id, result, |state| {
        request_table_page(state, true, None);
    });
}

pub fn view(state: &State, kit: &rune_kit::Kit) -> El {
    let confirmation = state
        .row_delete_confirmation
        .as_ref()
        .expect("row delete sheet is mounted only while a confirmation exists");
    let t = &kit.c;
    let target = format!(
        "{}.{}",
        confirmation.context.database, confirmation.context.table
    );
    let mut body = col()
        .key("row-delete-content")
        .w_full()
        .gap(12.0)
        .child(
            text(if confirmation.row_count == 1 {
                "Delete row"
            } else {
                "Delete rows"
            })
            .font(rune::TextStyle::new(16.0, 600.0))
            .color(kit.c.text_base)
            .key("row-delete-title"),
        )
        .child(
            text(format!(
                "{} row{} from {} · This cannot be undone.",
                confirmation.row_count,
                if confirmation.row_count == 1 { "" } else { "s" },
                target
            ))
            .font(kit.ty.body)
            .color(kit.c.text_muted)
            .key("row-delete-subtitle"),
        )
        .child(
            col()
                .key("row-delete-sql-panel")
                .w_full()
                .h(150.0)
                .min_h(120.0)
                .padding(10.0)
                .radius(6.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    text("SQL that will run")
                        .font(rune::TextStyle::new(12.0, 600.0))
                        .color(t.text_base),
                )
                .child(
                    text(confirmation.sql.join("\n"))
                        .key("row-delete-sql")
                        .font(rune::TextStyle::new(11.0, 430.0).mono())
                        .color(t.text_muted)
                        .w_full()
                        .wrap()
                        .wrap_anywhere(),
                ),
        );
    body = body.child(
        row()
            .key("row-delete-actions")
            .w_full()
            .gap(8.0)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Neutral)
                    .on_press(cancel)
                    .build(kit)
                    .key("row-delete-cancel"),
            )
            .child(
                Button::new(if confirmation.row_count == 1 {
                    "Confirm delete"
                } else {
                    "Confirm delete rows"
                })
                .variant(ButtonVariant::Danger)
                .on_press(confirm)
                .build(kit)
                .key("row-delete-confirm"),
            ),
    );
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::cell_menu::CellTarget;

    fn fixture() -> State {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state
    }

    fn read_write(state: &mut State) {
        if let Some(profile) = state.profiles.first_mut() {
            profile.access_mode = ProfileAccessMode::ReadWrite;
        }
    }

    fn menu_target(state: &State) -> CellTarget {
        let grid = &state.grid;
        let metadata = grid.column_metadata();
        CellTarget {
            table_key: grid.table_key().to_owned(),
            schema_generation: grid.schema_generation().unwrap_or(1),
            source_row: 2,
            schema_column: 1,
            column_identity: grid.column_identity_at(1).unwrap().to_owned(),
            column_name: metadata[1].name.clone(),
            data_type: metadata[1].data_type.clone(),
            value: crate::grid::cell_menu::CellValue::Complete("value".into()),
        }
    }

    fn confirmation(state: &mut State, operation_id: u64) -> Confirmation {
        let target = menu_target(state);
        let keys = primary_keys_for_row(&state.grid, target.source_row).unwrap();
        let context = context_for(
            state,
            vec![state
                .grid
                .row_identity_at(target.source_row)
                .unwrap()
                .to_owned()],
        )
        .unwrap();
        Confirmation {
            operation_id,
            sql: vec!["DELETE FROM `fixture_events` WHERE `id` = 1003".into()],
            input: RowDeleteInput {
                rows: vec![RowDeleteRowInput {
                    primary_key_values: keys,
                }],
            },
            context,
            row_count: 1,
        }
    }

    #[test]
    fn menu_label_is_read_write_only_and_singular_or_plural() {
        assert_eq!(
            menu_label(ProfileAccessMode::ReadWrite, true, 1).as_deref(),
            Some("Delete Row")
        );
        assert_eq!(
            menu_label(ProfileAccessMode::ReadWrite, true, 3).as_deref(),
            Some("Delete 3 Rows")
        );
        assert_eq!(menu_label(ProfileAccessMode::ReadOnly, true, 1), None);
        assert_eq!(menu_label(ProfileAccessMode::ReadWrite, false, 1), None);
        assert_eq!(menu_label(ProfileAccessMode::ReadWrite, true, 0), None);
    }

    #[test]
    fn read_only_and_missing_profile_refuse_delete_before_preview() {
        let mut state = fixture();
        let target = menu_target(&state);
        request(&mut state, &target);
        assert!(state.row_delete_preview.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some(engine::RowDeleteError::ReadOnly.message())
        );

        state.error = None;
        state.profile = None;
        request(&mut state, &target);
        assert!(state.row_delete_preview.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some(engine::RowDeleteError::ReadOnly.message())
        );
    }

    #[test]
    fn cancel_clears_confirmation_without_dispatching() {
        let mut state = fixture();
        state.row_delete_confirmation = Some(confirmation(&mut state, 1));
        cancel(&mut state);
        assert!(state.row_delete_confirmation.is_none());
        assert!(state.row_delete_preview.is_none());
        assert!(state.row_delete_pending_delete.is_none());
    }

    #[test]
    fn stale_completion_is_rejected_by_operation_id_and_context() {
        let mut state = fixture();
        let confirmed = confirmation(&mut state, 7);
        state.row_delete_confirmation = Some(confirmed);

        let mut refreshed = false;
        complete_delete_with(&mut state, 6, Ok(1), |_| refreshed = true);
        assert!(!refreshed);

        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 7,
            context: state
                .row_delete_confirmation
                .as_ref()
                .unwrap()
                .context
                .clone(),
        });
        state.page_generation += 1;
        complete_delete_with(&mut state, 7, Ok(1), |_| refreshed = true);
        assert!(!refreshed, "a newer page generation must fence the result");
        assert!(state.status.is_empty() || state.status.contains("Fixture"));

        state.page_generation -= 1;
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 7,
            context: state
                .row_delete_confirmation
                .as_ref()
                .unwrap()
                .context
                .clone(),
        });
        complete_delete_with(&mut state, 7, Ok(1), |_| refreshed = true);
        assert!(refreshed);
        assert!(state.row_delete_pending_delete.is_none());
    }

    #[test]
    fn failed_delete_keeps_browse_state_and_reports_redacted_error() {
        let mut state = fixture();
        let context = confirmation(&mut state, 9).context;
        let status_before = state.status.clone();
        let generation_before = state.page_generation;
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 9,
            context,
        });
        let mut refreshed = false;
        complete_delete_with(
            &mut state,
            9,
            Err(engine::RowDeleteError::ApiFailure),
            |_| refreshed = true,
        );
        assert!(!refreshed);
        assert_eq!(state.page_generation, generation_before);
        assert_eq!(state.status, "Delete failed");
        assert_eq!(
            state.error.as_deref(),
            Some("The delete failed. Refresh the table and try again.")
        );
        assert!(!state.error.as_deref().unwrap().contains("secret"));
        assert_eq!(status_before, "Fixture · synthetic rows only");
    }

    #[test]
    fn successful_delete_completion_requests_a_page_refresh() {
        let mut state = fixture();
        read_write(&mut state);
        let context = confirmation(&mut state, 11).context;
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 11,
            context,
        });
        let mut refresh_calls = 0;
        complete_delete_with(&mut state, 11, Ok(2), |state| {
            refresh_calls += 1;
            let _ = state;
        });
        assert_eq!(refresh_calls, 1);
        assert_eq!(state.status, "Deleted 2 rows.");
        assert!(state.error.is_none());
        assert!(state.row_delete_pending_delete.is_none());
    }
}
