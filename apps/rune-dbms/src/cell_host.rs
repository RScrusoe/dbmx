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
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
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
    fn dispatch_cell_update(&mut self, request: CellUpdateRequest) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            return;
        };
        let session = self.cell_editor_session;
        std::thread::spawn(move || {
            let result =
                CellEditorController::run_confirmed_update(&FfiCellEditorApi::new(engine), request);
            handle.update(move |s, _| {
                if s.cell_editor_session == session && s.cell_editor.is_some() {
                    update_completed(s, result);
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
    fn close_cell_editor(&mut self) {
        if let Some(model) = self.cell_editor.as_mut() {
            model.cancel();
        }
        self.cell_editor = None;
        self.cell_editor_session = self.cell_editor_session.wrapping_add(1);
    }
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
    queue_open_copy(s.cell_editor_session);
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
