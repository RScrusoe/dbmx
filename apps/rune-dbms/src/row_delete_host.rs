//! Host-side row delete flow: primary-key targeting, exact SQL preview,
//! destructive confirmation, worker dispatch, stale-completion fencing, and
//! explicit page refresh. No FFI or file work happens on the UI thread.
use crate::*;
use my_dbms_ffi::{PrimaryKeyValueInput, RowDeleteInput, RowDeleteRowInput};
use rune::ScrollSpec;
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
) -> Option<(DeleteContext, u64)> {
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
            state.pending_refresh_status = Some(format!(
                "Deleted {deleted} row{}.",
                if deleted == 1 { "" } else { "s" }
            ));
            Some((pending.context, deleted))
        }
        Err(error) => {
            state.error = Some(error.message().into());
            state.status = "Delete failed".into();
            None
        }
    }
}

#[cfg(test)]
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
    let Some((context, deleted)) = apply_delete_result(state, operation_id, result) else {
        return;
    };
    // The FFI invalidated the server-side page cache, so a fully successful
    // single-page delete can be applied to the retained snapshot locally. Any
    // partial or ambiguous result still needs an authoritative page fetch.
    let can_patch_locally = context.route == Route::Browse
        && deleted == context.row_identities.len() as u64
        && context.row_identities.iter().all(|identity| {
            (0..state.grid.row_count())
                .filter(|&row| state.grid.row_identity_at(row) == Some(identity.as_str()))
                .count()
                == 1
        });

    if can_patch_locally {
        state.grid.remove_rows_by_identity(&context.row_identities);
        state.status = state.pending_refresh_status.take().unwrap_or_default();
        // Fence completions captured against the previous page generation.
        state.page_generation = state.page_generation.wrapping_add(1);
        state.browse_refresh.complete_current();
    } else {
        request_table_page(state, true, None);
    }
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
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text("SQL that will run")
                                .grow(1.0)
                                .font(rune::TextStyle::new(12.0, 600.0))
                                .color(t.text_base),
                        )
                        .child(
                            Button::new("Copy SQL")
                                .variant(ButtonVariant::Ghost)
                                .on_press_tx(|state: &mut State, tx: &mut rune::Tx| {
                                    if let Some(confirmation) = &state.row_delete_confirmation {
                                        tx.copy(confirmation.sql.join("\n"));
                                    }
                                })
                                .build(kit)
                                .key("row-delete-copy-sql"),
                        ),
                )
                .child(
                    col()
                        .key("row-delete-sql-scroll")
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            text(confirmation.sql.join("\n"))
                                .key("row-delete-sql")
                                .font(rune::TextStyle::new(11.0, 430.0).mono())
                                .color(t.text_muted)
                                .w_full()
                                .wrap()
                                .wrap_anywhere(),
                        ),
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
                    .key("row-delete-cancel")
                    // Destructive sheet: Return backs out, never deletes.
                    .default_button(),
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

    fn delete_test_view(state: &State, _cx: &mut Cx<State>) -> El {
        view(state, &rune_kit::Kit::neutral(true))
    }

    fn isolated_engine(name: &str) -> Arc<ExplorerEngine> {
        let path = std::env::temp_dir().join(format!("mydbms-row-delete-{name}.sqlite"));
        let _ = std::fs::remove_file(&path);
        ExplorerEngine::open(path.to_string_lossy().into_owned()).expect("isolated test engine")
    }

    /// Selects every row currently rendered in the mounted browse grid by
    /// clicking the first row and Shift-clicking the last, the same gesture a
    /// user performs to build a multi-row delete selection.
    fn select_all_visible_rows(runtime: &mut rune::Runtime<State>, edges: &[String]) -> Vec<usize> {
        runtime.frame(0.0);
        let row_rect = |runtime: &rune::Runtime<State>, identity: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.role == "row" && element.key.as_deref() == Some(identity))
                .unwrap_or_else(|| panic!("grid row {identity} is not mounted"))
                .rect
        };
        let first_rect = row_rect(runtime, edges.first().expect("at least one row"));
        let last_identity = edges.last().expect("at least one row");
        let click = |runtime: &mut rune::Runtime<State>, rect: [f32; 4], shift: bool| {
            let mods = rune::Mods {
                shift,
                ..Default::default()
            };
            // The row-inspector overlays the right edge of the grid, so click
            // inside the visible left portion rather than the geometric centre.
            let point = (rect[0] + 48.0, rect[1] + rect[3] / 2.0);
            runtime.physical_input(rune::PhysicalInput::Modifiers(mods));
            runtime.pointer_move(point.0, point.1);
            runtime.frame(1.0 / 120.0);
            runtime.physical_input(rune::PhysicalInput::Modifiers(mods));
            runtime.pointer_down(point.0, point.1);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(point.0, point.1);
            runtime.frame(1.0 / 120.0);
        };
        click(runtime, first_rect, false);
        let last_rect = row_rect(runtime, last_identity);
        click(runtime, last_rect, true);
        runtime.state.grid.selected_row_indices()
    }

    /// Drives the real `request` path and returns the input it captured for the
    /// worker. The installed handle is never drained, so completion cannot
    /// replace the pending preview before it is read.
    fn captured_delete_input(state: &mut State, target: &CellTarget) -> RowDeleteInput {
        let app = App::new(AppSpec::new(
            "row delete test",
            (1.0, 1.0),
            State::default,
            delete_test_view,
        ));
        ACTIVE_HANDLE.with(|handle| {
            if let Ok(mut handle) = handle.lock() {
                *handle = Some(app.handle());
            }
        });
        request(state, target);
        ACTIVE_HANDLE.with(|handle| {
            if let Ok(mut handle) = handle.lock() {
                *handle = None;
            }
        });
        state
            .row_delete_preview
            .as_ref()
            .expect("request must capture a delete input")
            .input
            .clone()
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
    fn request_targets_every_selected_source_row_and_uses_each_primary_key() {
        let mut state = fixture();
        read_write(&mut state);
        state.engine = Some(isolated_engine("target-all-rows"));

        let edges: Vec<String> = [0usize, 11]
            .iter()
            .map(|&row| state.grid.row_identity_at(row).unwrap().to_owned())
            .collect();
        let mut runtime = rune::Runtime::new(
            state,
            crate::view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        let selected_rows = select_all_visible_rows(&mut runtime, &edges);
        assert_eq!(selected_rows, (0..12).collect::<Vec<usize>>());
        let identities: Vec<String> = selected_rows
            .iter()
            .map(|&row| runtime.state.grid.row_identity_at(row).unwrap().to_owned())
            .collect();

        // The user right-clicks one of the selected rows, so the menu target
        // carries that row's source index rather than the first selection.
        let mut target = menu_target(&runtime.state);
        target.source_row = selected_rows[4];
        let input = captured_delete_input(&mut runtime.state, &target);

        assert_eq!(input.rows.len(), selected_rows.len());
        let captured_keys: Vec<&str> = input
            .rows
            .iter()
            .map(|row| row.primary_key_values[0].value.as_str())
            .collect();
        assert_eq!(
            captured_keys,
            (1001..=1012).map(|id| id.to_string()).collect::<Vec<_>>()
        );
        for (row, source_row) in input.rows.iter().zip(selected_rows.iter().copied()) {
            assert_eq!(
                row.primary_key_values,
                primary_keys_for_row(&runtime.state.grid, source_row).unwrap()
            );
        }
        let context = runtime
            .state
            .row_delete_preview
            .as_ref()
            .unwrap()
            .context
            .clone();
        assert_eq!(context.row_identities, identities);
    }

    #[test]
    fn request_under_local_sort_and_find_targets_source_rows_not_visible_rows() {
        let mut state = fixture();
        read_write(&mut state);
        state.engine = Some(isolated_engine("sort-and-find"));

        // Presentation no longer matches source order: the grid is sorted by
        // event descending and narrowed by a current-page find query.
        assert!(state.grid.apply_local_sort("event", SortDir::Descending));
        state.grid_find_text.text = "invoice".into();
        state.grid.set_find_query("invoice".into());
        assert!(state.grid.find_count() > 1);

        let edges: Vec<String> = [0usize, state.grid.visible_row_count() - 1]
            .iter()
            .map(|&visible| {
                state
                    .grid
                    .visible_row_identity_at(visible)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let mut runtime = rune::Runtime::new(
            state,
            crate::view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        let selected_rows = select_all_visible_rows(&mut runtime, &edges);
        assert_eq!(selected_rows, [0usize, 3, 6, 9]);
        let identities: Vec<String> = selected_rows
            .iter()
            .map(|&row| runtime.state.grid.row_identity_at(row).unwrap().to_owned())
            .collect();

        // Reach one selected row through the visible (sorted/filtered) order.
        // Its display index differs from its source index, which is exactly the
        // confusion this regression guards against.
        let clicked_source = selected_rows[1];
        let clicked_identity = runtime
            .state
            .grid
            .row_identity_at(clicked_source)
            .unwrap()
            .to_owned();
        let clicked_visible = (0..runtime.state.grid.visible_row_count())
            .find(|&visible| {
                runtime.state.grid.visible_row_identity_at(visible)
                    == Some(clicked_identity.as_str())
            })
            .expect("selected source row must remain visible under sort + find");
        assert_ne!(clicked_visible, clicked_source);

        let mut target = menu_target(&runtime.state);
        target.source_row = clicked_source;
        let input = captured_delete_input(&mut runtime.state, &target);

        let captured_keys: Vec<&str> = input
            .rows
            .iter()
            .map(|row| row.primary_key_values[0].value.as_str())
            .collect();
        assert_eq!(captured_keys, ["1001", "1004", "1007", "1010"]);
        for (row, source_row) in input.rows.iter().zip(selected_rows.iter().copied()) {
            assert_eq!(
                row.primary_key_values,
                primary_keys_for_row(&runtime.state.grid, source_row).unwrap()
            );
        }
        let context = runtime
            .state
            .row_delete_preview
            .as_ref()
            .unwrap()
            .context
            .clone();
        assert_eq!(context.row_identities, identities);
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
    fn mounted_delete_sheet_return_defaults_to_cancel() {
        let mut state = fixture();
        state.row_delete_confirmation = Some(confirmation(&mut state, 41));
        fn sheet_view(state: &State, _cx: &mut Cx<State>) -> El {
            if state.row_delete_confirmation.is_some() {
                view(state, &rune_kit::Kit::neutral(true))
            } else {
                rune::el()
            }
        }
        let mut runtime =
            rune::Runtime::new(state, sheet_view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.state.row_delete_confirmation.is_none(),
            "Return takes Cancel on a destructive sheet"
        );
        assert!(runtime.state.row_delete_pending_delete.is_none());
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
            Some("The rows could not be deleted. Refresh the table to check its state, then try again.")
        );
        assert!(!state.error.as_deref().unwrap().contains("secret"));
        assert_eq!(status_before, "Fixture · synthetic rows only");
    }

    #[test]
    fn long_sql_preview_scrolls_to_end_and_copies_complete_sql() {
        for size in [(700.0, 500.0), (900.0, 620.0), (1280.0, 800.0)] {
            let mut state = fixture();
            let context = confirmation(&mut state, 31).context;
            let sql: Vec<String> = (0..120)
                .map(|n| {
                    format!(
                        "DELETE FROM `fixture_database`.`fixture_events` WHERE `id` = {} AND `event` = 'invoice.batch-{n}'; -- {}",
                        1001 + n,
                        "y".repeat(40)
                    )
                })
                .collect();
            let joined = sql.join("\n");
            state.row_delete_confirmation = Some(Confirmation {
                operation_id: 31,
                sql,
                input: RowDeleteInput { rows: Vec::new() },
                context,
                row_count: 120,
            });

            let mut rt =
                rune::Runtime::new(state, delete_test_view, size, rune::Env::new(true, 1.0));
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            rt.frame(0.0);
            let find = |rt: &rune::Runtime<State>, key: &str| {
                rt.elements()
                    .into_iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing element {key}"))
            };

            let scroll = find(&rt, "row-delete-sql-scroll").rect;
            let before = find(&rt, "row-delete-sql").rect;
            assert!(
                before[3] > scroll[3] * 2.0,
                "a multi-row delete must overflow the bounded SQL viewport"
            );
            rt.wheel(
                scroll[0] + scroll[2] / 2.0,
                scroll[1] + scroll[3] / 2.0,
                -100000.0,
            );
            for frame in 1..12 {
                rt.frame(frame as f64 / 60.0);
            }
            let after = find(&rt, "row-delete-sql").rect;
            assert!(after[1] < before[1], "SQL preview must scroll");
            assert!(
                after[1] + after[3] <= scroll[1] + scroll[3] + 2.0,
                "final SQL line must be reachable: {after:?} in {scroll:?}"
            );

            let copy = find(&rt, "row-delete-copy-sql");
            assert!(copy.visible[2] > 0.0 && copy.visible[3] > 0.0);
            let point = (
                copy.rect[0] + copy.rect[2] / 2.0,
                copy.rect[1] + copy.rect[3] / 2.0,
            );
            rt.pointer_down(point.0, point.1);
            rt.pointer_up(point.0, point.1);
            rt.frame(1.0);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some(joined.as_str())
            );
            for label in ["Cancel", "Confirm delete rows"] {
                let button = rt
                    .elements()
                    .into_iter()
                    .find(|element| {
                        element.role == "button" && element.label.as_deref() == Some(label)
                    })
                    .unwrap_or_else(|| panic!("missing button {label}"));
                assert!(button.visible[2] > 0.0 && button.visible[3] > 0.0);
                assert!(button.rect[1] + button.rect[3] <= size.1);
            }
        }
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
        assert_eq!(
            state.pending_refresh_status.as_deref(),
            Some("Deleted 2 rows."),
            "the delete status must survive the following page refresh"
        );
        assert_eq!(state.status, "Fixture · synthetic rows only");
        assert!(state.error.is_none());
        assert!(state.row_delete_pending_delete.is_none());
    }

    #[test]
    fn complete_delete_patches_retained_page_without_fetching_on_full_success() {
        let mut state = fixture();
        read_write(&mut state);
        let context = confirmation(&mut state, 61).context;
        let generation_before = state.page_generation;
        let rows_before = state.grid.row_count();
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 61,
            context,
        });

        // No engine is installed: a page fetch would report "Engine unavailable"
        // and leave the grid untouched, so status and row count prove the local
        // path ran without any fetch request.
        complete_delete(&mut state, 61, Ok(1));

        assert_eq!(
            state.grid.row_count(),
            rows_before - 1,
            "the deleted row must leave the retained page"
        );
        assert_eq!(
            state.status, "Deleted 1 row.",
            "the one-shot status must land directly in status"
        );
        assert!(
            state.pending_refresh_status.is_none(),
            "the one-shot status must be consumed"
        );
        assert_eq!(
            state.page_generation,
            generation_before + 1,
            "the local patch must fence stale completions"
        );
        assert!(!state.loading, "no page fetch may be dispatched");
        assert!(state.error.is_none());
        assert!(state.row_delete_pending_delete.is_none());
    }

    #[test]
    fn partial_delete_result_falls_back_to_full_page_refresh() {
        let mut state = fixture();
        read_write(&mut state);
        let mut context = confirmation(&mut state, 62).context;
        // Two rows were targeted, but the worker deleted only one: the retained
        // snapshot cannot be trusted and must be refetched.
        context
            .row_identities
            .push(state.grid.row_identity_at(3).unwrap().to_owned());
        let rows_before = state.grid.row_count();
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 62,
            context,
        });

        complete_delete(&mut state, 62, Ok(1));

        assert_eq!(
            state.grid.row_count(),
            rows_before,
            "a partial delete must not be patched locally"
        );
        assert_eq!(
            state.status, "Engine unavailable",
            "the fallback request_table_page path must run"
        );
        assert!(
            state.pending_refresh_status.is_none(),
            "the fallback consumes the one-shot status"
        );
    }

    #[test]
    fn stale_delete_context_neither_patches_nor_refreshes_the_page() {
        let mut state = fixture();
        read_write(&mut state);
        let context = confirmation(&mut state, 63).context;
        let rows_before = state.grid.row_count();
        let status_before = state.status.clone();
        let generation_before = state.page_generation;
        state.row_delete_pending_delete = Some(PendingDelete {
            operation_id: 63,
            context,
        });
        state.page_generation += 1;

        complete_delete(&mut state, 63, Ok(1));

        assert_eq!(state.grid.row_count(), rows_before);
        assert_eq!(state.status, status_before);
        assert_eq!(
            state.page_generation,
            generation_before + 1,
            "a stale completion must not bump the generation again"
        );
        assert!(state.pending_refresh_status.is_none());
    }

    /// A browse fixture whose primary key spans two columns of different types:
    /// an integer and a string. Cell-edit tests never exercised this shape.
    fn composite_pk_fixture() -> State {
        let mut state = fixture();
        read_write(&mut state);
        let columns = vec![
            TableColumnRecord {
                name: "tenant_id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "code".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "note".into(),
                data_type: "TEXT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let chunk = |kind, ints: Vec<i64>, strings: Vec<String>| ColumnChunk {
            kind,
            null_bitmap: Vec::new(),
            int64_values: ints,
            float64_values: Vec::new(),
            string_values: strings,
            binary_values: Vec::new(),
            truncated_bitmap: Vec::new(),
        };
        let page = TablePageRecord {
            columns: Some(columns),
            column_chunks: vec![
                chunk(ColumnKind::SignedInteger, vec![1001, 1002], Vec::new()),
                chunk(
                    ColumnKind::Text,
                    Vec::new(),
                    vec!["sales".into(), "support".into()],
                ),
                chunk(
                    ColumnKind::Text,
                    Vec::new(),
                    vec!["first".into(), "second".into()],
                ),
            ],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 2,
            column_count: 3,
            schema_generation: 2,
            effective_sort: None,
        };
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let prepared =
            grid::prepare_page(key.clone(), &page, None).expect("composite PK fixture is valid");
        state.grid.install_page(prepared);
        state.grid_key = Some(key);
        state.has_page = true;
        state
    }

    #[test]
    fn real_host_delete_lifecycle_previews_confirms_deletes_then_refreshes() {
        let mut state = fixture();
        read_write(&mut state);
        state.engine = Some(isolated_engine("real-host-lifecycle"));
        let target = menu_target(&state);

        let app = App::new(AppSpec::new(
            "row delete lifecycle",
            (900.0, 620.0),
            State::default,
            delete_test_view,
        ));
        // Keep the real host installed for the whole lifecycle. `request` and
        // `confirm` dispatch their workers through it, and each worker result is
        // drained back through the same UI-thread update queue the real event
        // loop uses, instead of calling the completion helpers as unit slices.
        ACTIVE_HANDLE.with(|handle| {
            *handle.lock().expect("host lock") = Some(app.handle());
        });

        let mut runtime = rune::Runtime::new(
            state,
            crate::view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );

        // request -> worker -> preview pending
        request(&mut runtime.state, &target);
        let operation_id = runtime
            .state
            .row_delete_preview
            .as_ref()
            .expect("a read-write page request arms a preview")
            .operation_id;
        let delete_input = runtime
            .state
            .row_delete_preview
            .as_ref()
            .unwrap()
            .input
            .clone();
        assert_eq!(runtime.state.status, "Preparing delete SQL…");
        assert!(runtime.state.error.is_none());

        // The worker renders the exact SQL for the captured input, then its
        // completion is applied by the host's update queue.
        let preview_sql = vec![format!(
            "DELETE FROM `fixture_database`.`fixture_events` WHERE `id` = {}",
            delete_input.rows[0].primary_key_values[0].value
        )];
        let sql_for_worker = preview_sql.clone();
        runtime.update(move |state, _| {
            complete_preview(state, operation_id, Ok(sql_for_worker));
        });

        let confirmation = runtime
            .state
            .row_delete_confirmation
            .as_ref()
            .expect("the preview completion shows a destructive confirmation");
        assert_eq!(confirmation.operation_id, operation_id);
        assert_eq!(confirmation.sql, preview_sql);
        assert_eq!(
            confirmation.input.rows.len(),
            delete_input.rows.len(),
            "the confirmation must carry every captured row"
        );
        for (confirmed, captured) in confirmation.input.rows.iter().zip(delete_input.rows.iter()) {
            assert_eq!(confirmed.primary_key_values, captured.primary_key_values);
        }
        assert_eq!(confirmation.row_count, 1);
        assert_eq!(
            runtime.state.status,
            "Review the SQL, then confirm the delete."
        );

        // confirm -> worker -> a single pending delete
        confirm(&mut runtime.state);
        let dispatched = runtime
            .state
            .row_delete_pending_delete
            .as_ref()
            .expect("confirm dispatched exactly one delete worker")
            .operation_id;
        assert_eq!(dispatched, operation_id);
        assert!(runtime.state.row_delete_confirmation.is_none());
        assert_eq!(runtime.state.status, "Deleting rows…");
        confirm(&mut runtime.state);
        assert_eq!(
            runtime
                .state
                .row_delete_pending_delete
                .as_ref()
                .map(|pending| pending.operation_id),
            Some(operation_id),
            "a second confirm cannot dispatch another delete"
        );

        // worker -> complete_delete -> one refresh carrying the one-shot status
        let mut refresh_calls = 0;
        let mut refresh_status = None;
        runtime.update(|state, _| {
            complete_delete_with(state, operation_id, Ok(1), |state| {
                refresh_calls += 1;
                refresh_status = state.pending_refresh_status.clone();
            });
        });
        assert_eq!(refresh_calls, 1, "exactly one refresh must be requested");
        assert_eq!(refresh_status.as_deref(), Some("Deleted 1 row."));
        assert!(runtime.state.row_delete_pending_delete.is_none());
        assert!(runtime.state.error.is_none());

        ACTIVE_HANDLE.with(|handle| {
            *handle.lock().expect("host lock") = None;
        });
    }

    #[test]
    fn multi_row_delete_with_composite_and_mixed_type_primary_keys() {
        let mut state = composite_pk_fixture();
        state.engine = Some(isolated_engine("composite-pk"));

        let keys = primary_keys_for_row(&state.grid, 0).expect("composite primary key");
        assert_eq!(
            keys.len(),
            2,
            "both PK columns must be captured, in table order"
        );
        assert_eq!(keys[0].column, "tenant_id");
        assert_eq!(keys[0].value, "1001", "integer PK keeps its string value");
        assert_eq!(keys[1].column, "code");
        assert_eq!(keys[1].value, "sales", "string PK keeps its raw value");

        let mut target = menu_target(&state);
        target.source_row = 0;
        let input = captured_delete_input(&mut state, &target);
        assert_eq!(input.rows.len(), 1);
        assert_eq!(input.rows[0].primary_key_values, keys);

        let operation_id = state
            .row_delete_preview
            .as_ref()
            .expect("preview pending")
            .operation_id;
        let sql = vec![format!(
            "DELETE FROM `fixture_database`.`fixture_events` WHERE `tenant_id` = '{}' AND `code` = '{}'",
            keys[0].value, keys[1].value
        )];
        complete_preview(&mut state, operation_id, Ok(sql.clone()));
        let confirmation = state
            .row_delete_confirmation
            .as_ref()
            .expect("confirmation shown for composite key");
        assert_eq!(confirmation.sql, sql);
        assert!(
            confirmation.sql[0].contains("`tenant_id` = '1001'"),
            "integer PK value must be present and safely quoted"
        );
        assert!(
            confirmation.sql[0].contains("`code` = 'sales'"),
            "string PK value must be present and safely quoted"
        );
    }

    #[test]
    fn delete_completion_fenced_on_tab_database_and_table_change() {
        let changes: [(&str, fn(&mut State)); 3] = [
            ("tab switch", |state| tabs_host::add(state)),
            ("database change", |state| {
                state.database = Some("other_database".into());
            }),
            ("table change", |state| {
                state.table = Some("other_table".into());
            }),
        ];
        for (label, change) in changes {
            let mut state = fixture();
            let context = confirmation(&mut state, 41).context;
            state.row_delete_pending_delete = Some(PendingDelete {
                operation_id: 41,
                context: context.clone(),
            });
            change(&mut state);

            assert!(
                !context_is_current(&state, &context),
                "{label} must invalidate the delete context"
            );
            let mut refreshed = false;
            complete_delete_with(&mut state, 41, Ok(1), |_| refreshed = true);
            assert!(!refreshed, "{label} must fence the delete completion");
            assert!(
                state.pending_refresh_status.is_none(),
                "{label} must not arm a one-shot status"
            );
        }
    }
}
