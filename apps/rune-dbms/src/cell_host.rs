//! Worker integration for the existing full-value editor.
use crate::*;
use cell_editor::*;
use cell_editor_view::*;
impl CellEditorHost for State {
    fn cell_editor(&self) -> &CellEditorModel {
        self.cell_editor.as_ref().expect("mounted editor")
    }
    fn cell_editor_mut(&mut self) -> &mut CellEditorModel {
        self.cell_editor.as_mut().expect("mounted editor")
    }
    fn dispatch_cell_read(&mut self, request: CellReadRequest) {
        let Some(engine) = self.engine.clone() else {
            read_unavailable(self);
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            read_unavailable(self);
            return;
        };
        let session = self.cell_editor_session;
        std::thread::spawn(move || {
            let result = CellEditorController::run_read(&FfiCellEditorApi::new(engine), request);
            handle.update(move |s, tx| {
                if s.cell_editor_session == session && s.cell_editor.is_some() {
                    read_completed(s, result);
                    if let Some(payload) = s
                        .cell_editor
                        .as_mut()
                        .and_then(CellEditorModel::take_automatic_copy)
                    {
                        tx.copy(payload);
                    }
                }
            });
        });
    }
    fn dispatch_cell_preview(&mut self, request: CellPreviewRequest) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            return;
        };
        let session = self.cell_editor_session;
        std::thread::spawn(move || {
            let result = CellEditorController::run_preview(&FfiCellEditorApi::new(engine), request);
            handle.update(move |s, _| {
                if s.cell_editor_session == session && s.cell_editor.is_some() {
                    preview_completed(s, result);
                }
            });
        });
    }
    fn dispatch_cell_update(&mut self, _request: CellUpdateRequest) {
        dispatch_guarded(self, false);
    }
    fn dispatch_conflict_overwrite(&mut self) {
        dispatch_guarded(self, true);
    }
    fn reload_cell_editor_table(&mut self) {
        if let Some(table) = self.table.clone() {
            choose_table(self, table, true);
        }
    }
    fn close_cell_editor(&mut self) {
        if let Some(model) = self.cell_editor.as_mut() {
            model.cancel();
        }
        self.cell_editor = None;
        self.cell_editor_session = self.cell_editor_session.wrapping_add(1);
    }
}

/// Runs the guarded write off the UI thread. The engine re-reads and locks the
/// row with `SELECT ... FOR UPDATE` inside the same transaction as the UPDATE;
/// a conflict never reaches the write statement.
fn dispatch_guarded(s: &mut State, overwrite: bool) {
    let Some(engine) = s.engine.clone() else {
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    let session = s.cell_editor_session;
    let Some((target, input, loaded)) = s.cell_editor.as_ref().and_then(guard_input_from_model)
    else {
        if let Some(model) = s.cell_editor.as_mut() {
            model.saving = false;
            model.error = Some("This cell cannot be safely targeted by primary key.".into());
        }
        return;
    };
    std::thread::spawn(move || {
        let outcome = engine
            .update_cell_guarded(
                target.session_id.clone(),
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
                input,
                loaded,
                overwrite,
            )
            .map_err(|_| CellEditorError::ApiFailure);
        handle.update(move |s, _| {
            if s.cell_editor_session == session && s.cell_editor.is_some() {
                guarded_update_completed(s, outcome);
                if s.cell_editor.as_ref().is_some_and(|m| m.closed) {
                    s.cell_editor = None;
                    if let Some(table) = s.table.clone() {
                        choose_table(s, table, true);
                    }
                }
            }
        });
    });
}

pub(crate) fn open(s: &mut State, row: usize, column: usize) {
    let (Some(profile), Some(database), Some(table)) =
        (s.profile.clone(), s.database.clone(), s.table.clone())
    else {
        return;
    };
    let access = s
        .profiles
        .iter()
        .find(|p| p.id == profile)
        .map(|p| p.access_mode)
        .unwrap_or(ProfileAccessMode::ReadOnly);
    s.cell_editor_session = s.cell_editor_session.wrapping_add(1);
    s.cell_editor = model_from_grid(
        &s.grid,
        row,
        column,
        format!("cell-{}", s.cell_editor_session),
        profile,
        database,
        table,
        s.page_generation,
        access,
    )
    .ok();
    if let Some(model) = s.cell_editor.as_mut() {
        model.timestamp_preview = timestamp_preview_for_column(&s.grid, column);
    }
    if let Some(request) = s.cell_editor.as_mut().and_then(prepare_open_read) {
        s.dispatch_cell_read(request);
    }
    queue_open_copy(s.cell_editor_session);
}

/// Build the interpreted-local preview renderer for a datetime column. The
/// closure captures only the bounded column kind; it reads the cached system
/// zone lazily so the view can call it on Rune's thread without worker access.
fn timestamp_preview_for_column(
    grid: &crate::grid::GridState,
    column: usize,
) -> Option<TimestampPreview> {
    let kind = grid.column_metadata().get(column).and_then(|metadata| {
        timestamp_formatter::TimestampKind::from_mysql_type(&metadata.data_type)
    })?;
    Some(Box::new(move |raw| {
        let zone = timestamp_host::cached_local_zone()
            .cloned()
            .or_else(timestamp_host::system_local_zone)?;
        let rendered = timestamp_formatter::render(
            raw,
            kind,
            timestamp_formatter::Interpretation::default(),
            timestamp_formatter::DisplayMode::Local,
            Some(&zone),
            timestamp_host::now_unix_seconds(),
        );
        (rendered != raw).then_some(rendered)
    }))
}

/// Runs once at modal installation, never during rendering. Complete snapshots
/// need no read; incomplete values remain protected when safe targeting is absent.
fn prepare_open_read(model: &mut CellEditorModel) -> Option<CellReadRequest> {
    if !model.truncated || model.loading {
        return None;
    }
    if model.target.is_none() {
        model.error =
            Some("The complete value cannot be loaded without an intact primary key.".into());
        return None;
    }
    let request = model.begin_full_value_read().ok()?;
    model.message = "Loading complete value…".into();
    Some(request)
}

fn read_unavailable(state: &mut State) {
    if let Some(model) = state.cell_editor.as_mut() {
        model.loading = false;
        model.error =
            Some("The complete value could not be loaded. Reopen the cell to retry.".into());
    }
}

/// Queue clipboard work on Rune's thread after the editor has been installed.
/// The session check prevents an older open from copying a newly opened cell.
fn queue_open_copy(session: u64) {
    if let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) {
        handle.update(move |s, tx| {
            if s.cell_editor_session == session {
                if let Some(payload) = s
                    .cell_editor
                    .as_mut()
                    .and_then(CellEditorModel::take_automatic_copy)
                {
                    tx.copy(payload);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(truncated: bool, read_only: bool) -> CellEditorModel {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut model = model_from_grid(
            &state.grid,
            0,
            4,
            "test-session".into(),
            "fixture-profile".into(),
            "fixture_database".into(),
            "fixture_events".into(),
            1,
            if read_only {
                ProfileAccessMode::ReadOnly
            } else {
                ProfileAccessMode::ReadWrite
            },
        )
        .unwrap();
        model.truncated = truncated;
        model
    }

    #[test]
    fn modal_open_automatically_reads_truncated_values_once_in_both_access_modes() {
        for read_only in [true, false] {
            let mut model = model(true, read_only);
            assert!(model.target.is_some());
            assert!(prepare_open_read(&mut model).is_some());
            assert!(model.loading);
            assert!(!model.editable());
            assert_eq!(model.message, "Loading complete value…");
            assert!(prepare_open_read(&mut model).is_none());
        }
    }

    #[test]
    fn modal_open_does_not_refetch_complete_or_unsafe_values() {
        let mut complete = model(false, false);
        let original = complete.editor.text.clone();
        assert!(prepare_open_read(&mut complete).is_none());
        assert!(!complete.loading);
        assert_eq!(complete.editor.text, original);
        let mut unsafe_value =
            CellEditorModel::new(None, CellValue::Text("preview".into()), true, false);
        assert!(prepare_open_read(&mut unsafe_value).is_none());
        assert!(!unsafe_value.loading);
        assert!(!unsafe_value.editable());
        assert!(unsafe_value
            .error
            .as_deref()
            .unwrap()
            .contains("primary key"));
    }

    #[test]
    fn timestamp_preview_is_attached_only_for_datetime_columns() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        assert!(timestamp_preview_for_column(&state.grid, 3).is_some());
        assert!(timestamp_preview_for_column(&state.grid, 4).is_none());
        assert!(timestamp_preview_for_column(&state.grid, 99).is_none());

        open(&mut state, 0, 3);
        assert!(state
            .cell_editor
            .as_ref()
            .unwrap()
            .timestamp_preview
            .is_some());
        open(&mut state, 0, 4);
        assert!(state
            .cell_editor
            .as_ref()
            .unwrap()
            .timestamp_preview
            .is_none());
    }

    #[test]
    fn modal_open_reports_unavailable_worker_without_staying_loading() {
        let mut state = State::default();
        state.cell_editor = Some(model(true, false));
        let request = prepare_open_read(state.cell_editor.as_mut().unwrap()).unwrap();
        state.dispatch_cell_read(request);
        let model = state.cell_editor.as_ref().unwrap();
        assert!(!model.loading);
        assert!(model.truncated);
        assert!(model.error.is_some());
        assert!(!model.editable());
    }
}
