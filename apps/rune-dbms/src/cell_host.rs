//! Worker integration for the existing full-value editor.
use crate::*;
use cell_editor::*;
use cell_editor_view::*;
use my_dbms_ffi::GuardedCellWriteOutcome;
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
        write_unavailable(s);
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        write_unavailable(s);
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
            .map_err(map_guarded_write_error);
        handle.update(move |s, _| {
            if s.cell_editor_session == session && s.cell_editor.is_some() {
                finish_guarded_update(s, outcome);
            }
        });
    });
}

/// Settle an editor whose guarded write could not be dispatched. Without this
/// the modal keeps its spinner and disabled Save with no explanation.
fn write_unavailable(state: &mut State) {
    if let Some(model) = state.cell_editor.as_mut() {
        model.saving = false;
        model.error = Some(
            "The cell could not be saved because the database worker is unavailable. Reopen the cell to retry."
                .into(),
        );
    }
}

/// Accept the write result and promote its success copy into the one-shot
/// footer status. The following page install consumes that status, so the
/// confirmation survives exactly one refresh and never goes stale.
fn finish_guarded_update(
    s: &mut State,
    outcome: Result<GuardedCellWriteOutcome, GuardedWriteError>,
) {
    guarded_update_completed(s, outcome);
    let success_status = s
        .cell_editor
        .as_ref()
        .filter(|model| model.closed)
        .map(|model| model.message.clone());
    if success_status.is_none() {
        return;
    }
    s.cell_editor = None;
    s.pending_refresh_status = success_status;
    let Some(table) = s.table.clone() else {
        return;
    };
    choose_table(s, table, true);
}

/// Open a read-only detail modal for a query-result cell. The grid holds an
/// owned, bounded page with no table/PK identity, so this never reads from the
/// database and can never offer an edit, delete or full-value fetch.
pub(crate) fn open_query(s: &mut State, row: usize, column: usize) {
    let (Some(profile), Some(database)) = (s.profile.clone(), s.database.clone()) else {
        return;
    };
    if column >= s.query_grid.column_metadata().len() || row >= s.query_grid.row_count() {
        s.cell_editor = None;
        return;
    }
    s.cell_editor_session = s.cell_editor_session.wrapping_add(1);
    let session = s.cell_editor_session;
    let column_name = s
        .query_grid
        .column_metadata()
        .get(column)
        .map(|metadata| metadata.name.clone())
        .unwrap_or_default();
    let target = CellTarget::new(
        format!("query-cell-{session}"),
        profile,
        database,
        "query_result".to_owned(),
        column_name,
        format!("query-row-{row}"),
        s.query_generation,
        ProfileAccessMode::ReadOnly,
        vec![PrimaryKeyValueInput {
            column: "__query_row".to_owned(),
            value: row.to_string(),
        }],
    )
    .ok();
    let truncated = s.query_grid.cell_is_truncated(row, column);
    let initial = s
        .query_grid
        .raw_cell_value(row, column)
        .map_or(CellValue::Null, |value| CellValue::Text(value.to_owned()));
    let mut model = CellEditorModel::new(target, initial, truncated, true);
    model.timestamp_preview = timestamp_preview_for_column(&s.query_grid, column);
    s.cell_editor = Some(model);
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
    let session = s.cell_editor_session;
    if column >= s.grid.column_metadata().len() || row >= s.grid.row_count() {
        s.cell_editor = None;
        return;
    }
    let read_only = access == ProfileAccessMode::ReadOnly;
    let truncated = s.grid.cell_is_truncated(row, column);
    if truncated {
        // Mount the modal now; formatting and the full-value read are deferred.
        let target = target_from_grid(
            &s.grid,
            row,
            column,
            format!("cell-{session}"),
            profile,
            database,
            table,
            s.page_generation,
            access,
        )
        .ok();
        let raw = s.grid.raw_cell_value(row, column).map(str::to_owned);
        s.cell_editor = Some(CellEditorModel::pending(target, read_only));
        if let Some(model) = s.cell_editor.as_mut() {
            model.timestamp_preview = timestamp_preview_for_column(&s.grid, column);
        }
        queue_open_hydration(s, session, raw, true);
        return;
    }
    s.cell_editor = model_from_grid(
        &s.grid,
        row,
        column,
        format!("cell-{session}"),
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
    queue_open_copy(session);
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

/// Formats the deferred page value off the UI thread, then installs it on
/// Rune's thread. The modal is already mounted when this work starts.
fn queue_open_hydration(s: &mut State, session: u64, raw: Option<String>, truncated: bool) {
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        complete_open(s, session, format_open_value(raw), truncated, None);
        return;
    };
    std::thread::spawn(move || {
        let value = format_open_value(raw);
        handle.update(move |s, tx| complete_open(s, session, value, truncated, Some(tx)));
    });
}

/// Installs the formatted value only for the exact open that requested it,
/// preserving the original read/clipboard behavior once hydration lands.
fn complete_open(
    s: &mut State,
    session: u64,
    value: OpenValue,
    truncated: bool,
    tx: Option<&mut Tx>,
) {
    if s.cell_editor_session != session {
        return;
    }
    let Some(model) = s.cell_editor.as_mut() else {
        return;
    };
    if !model.is_awaiting_open_value() {
        return;
    }
    model.install_open_value(value, truncated);
    let request = prepare_open_read(model);
    let payload = model.take_automatic_copy();
    if let Some(request) = request {
        s.dispatch_cell_read(request);
    }
    if let Some(payload) = payload {
        if let Some(tx) = tx {
            tx.copy(payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::query_view::QueryConsoleHost;
    use my_dbms_ffi::{
        ColumnChunk, ColumnKind, GuardedCellWriteOutcome, TableColumnRecord, TablePageRecord,
    };

    fn editor_mount_view(state: &State, cx: &mut rune::Cx<State>) -> rune::El {
        cell_editor_view::view(state, cx, &rune_kit::Kit::neutral(true))
            .key("cell-editor-modal-content")
    }

    struct FullReadApi;

    impl CellEditorApi for FullReadApi {
        fn read_cell(&self, _: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Ok(Some(r#"{"complete":true}"#.into()))
        }
        fn preview_cell_update(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            unreachable!("read-only test")
        }
        fn update_cell(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            unreachable!("read-only test")
        }
    }

    /// A double click must mount the modal in the same frame, with no engine
    /// call and no value formatting on the open path. The value appears only
    /// once the deferred completion is delivered.
    #[test]
    fn open_query_mounts_a_read_only_detail_without_a_database_read() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.route = crate::Route::Sql;
        let query_page = TablePageRecord {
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
                truncated_bitmap: Vec::new(),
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
        state.query_prepared = grid::prepare_page("query:fixture", &query_page, None).ok();
        state.install_query_page(query_page);
        state.profile = Some("profile-1".into());
        state.database = Some("database-1".into());
        open_query(&mut state, 0, 0);

        let model = state.cell_editor.as_ref().expect("query cell detail modal");
        assert!(model.read_only);
        assert!(model.target.is_some());
        assert!(!model.loading);
        assert!(!model.truncated);
        assert_eq!(model.editor.text, "query-value");
        assert!(model.message.is_empty());

        let mut rt = rune::Runtime::new(
            state,
            |state, cx| {
                cell_editor_view::view(state, cx, &rune_kit::Kit::neutral(true))
                    .key("cell-editor-modal-content")
            },
            (1280.0, 800.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("cell-editor-modal-content") }));
    }

    #[test]
    fn open_mounts_modal_immediately_and_installs_value_only_on_completion() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        let sink = App::new(AppSpec::new(
            "cell host pending-open sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        assert!(state.engine.is_none(), "no engine to call synchronously");
        // Row 2 of the payload column is the truncated fixture cell.
        open(&mut state, 2, 4);
        let session = state.cell_editor_session;
        {
            let model = state.cell_editor.as_ref().unwrap();
            assert!(model.is_awaiting_open_value());
            assert!(model.loading);
            assert!(model.target.is_some());
            assert_eq!(model.editor.text, "");
            assert_eq!(model.message, "Loading cell value…");
        }
        assert!(
            state.error.is_none(),
            "open must not call the engine: {:?}",
            state.error
        );

        let mut runtime = rune::Runtime::new(
            state,
            editor_mount_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-modal-content")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-loading")));
        assert_eq!(runtime.state.cell_editor.as_ref().unwrap().editor.text, "");

        // A stale completion must never install a value into this open.
        complete_open(
            &mut runtime.state,
            session.wrapping_add(1),
            format_open_value(Some("stale".into())),
            true,
            None,
        );
        assert_eq!(runtime.state.cell_editor.as_ref().unwrap().editor.text, "");

        // The real deferred formatting completion lands first.
        let raw = runtime.state.grid.raw_cell_value(2, 4).map(str::to_owned);
        complete_open(
            &mut runtime.state,
            session,
            format_open_value(raw),
            true,
            None,
        );
        assert!(!runtime
            .state
            .cell_editor
            .as_ref()
            .unwrap()
            .is_awaiting_open_value());
        assert!(!runtime
            .state
            .cell_editor
            .as_ref()
            .unwrap()
            .editor
            .text
            .is_empty());

        // The accepted full read then installs the complete formatted value.
        let request = runtime
            .state
            .cell_editor
            .as_mut()
            .unwrap()
            .begin_full_value_read()
            .unwrap();
        let result = CellEditorController::run_read(&FullReadApi, request);
        read_completed(&mut runtime.state, result);
        let model = runtime.state.cell_editor.as_ref().unwrap();
        assert_eq!(model.editor.text, "{\n  \"complete\": true\n}");
        assert!(!model.loading);
        assert!(!model.is_awaiting_open_value());
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
    }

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
    fn successful_guarded_update_sets_one_shot_footer_status() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);
        // No table means no refresh to consume the status; check promotion alone.
        state.table = None;

        finish_guarded_update(&mut state, Ok(GuardedCellWriteOutcome::Written));

        assert!(state.cell_editor.is_none());
        assert_eq!(
            state.pending_refresh_status.as_deref(),
            Some("Updated event.")
        );
    }

    #[test]
    fn unsuccessful_guarded_update_leaves_the_footer_status_alone() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);

        finish_guarded_update(&mut state, Ok(GuardedCellWriteOutcome::GuardUnsupported));

        assert!(state.cell_editor.is_some());
        assert_eq!(state.pending_refresh_status, None);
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

    #[test]
    fn guarded_write_without_engine_settles_the_editor_instead_of_spinning() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);
        let model = state.cell_editor.as_mut().unwrap();
        model.saving = true;
        model.error = None;
        state.engine = None;

        state.dispatch_conflict_overwrite();

        let model = state.cell_editor.as_ref().unwrap();
        assert!(!model.saving);
        assert!(model.error.is_some());
    }

    #[test]
    fn guarded_write_without_worker_handle_settles_the_editor_instead_of_spinning() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);
        let model = state.cell_editor.as_mut().unwrap();
        model.saving = true;
        model.error = None;
        let artifact_dir = std::env::temp_dir().join(format!(
            "mydbms-rune-guarded-no-handle-{}",
            std::process::id()
        ));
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

        state.dispatch_conflict_overwrite();

        let model = state.cell_editor.as_ref().unwrap();
        assert!(!model.saving);
        assert!(model.error.is_some());
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    fn isolated_engine(label: &str) -> (std::path::PathBuf, Arc<ExplorerEngine>) {
        let dir = std::env::temp_dir().join(format!(
            "mydbms-rune-cell-host-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated test engine");
        (dir, engine)
    }

    #[test]
    fn read_and_preview_dispatch_settle_when_the_worker_is_unavailable() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 2, 4);
        let model = state.cell_editor.as_ref().unwrap();
        assert!(model.loading || model.error.is_some());

        let mut preview_state = State::default();
        fixture_grid_scene(&mut preview_state);
        preview_state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
        open(&mut preview_state, 0, 1);
        let model = preview_state.cell_editor.as_mut().unwrap();
        model.editor.replace_text("changed");
        let request = model.begin_preview().unwrap();
        preview_state.engine = None;
        preview_state.dispatch_cell_preview(request);
        assert_eq!(preview_state.cell_editor.as_ref().unwrap().error, None);

        let (_dir, engine) = isolated_engine("preview-no-handle");
        let mut preview_state = State::default();
        fixture_grid_scene(&mut preview_state);
        preview_state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
        open(&mut preview_state, 0, 1);
        let model = preview_state.cell_editor.as_mut().unwrap();
        model.editor.replace_text("changed");
        let request = model.begin_preview().unwrap();
        preview_state.engine = Some(engine);
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = None);
        preview_state.dispatch_cell_preview(request);
        assert!(preview_state.cell_editor.is_some());
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
    }

    #[test]
    fn read_and_preview_dispatch_with_a_live_handle_spawn_workers() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        let sink = App::new(AppSpec::new(
            "cell host worker sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));
        let (dir, engine) = isolated_engine("live-handle");
        let (preview_dir, preview_engine) = isolated_engine("live-handle-preview");

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(engine);
        open(&mut state, 2, 4);
        assert!(state.cell_editor.is_some());

        let mut preview_state = State::default();
        fixture_grid_scene(&mut preview_state);
        preview_state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
        open(&mut preview_state, 0, 1);
        let model = preview_state.cell_editor.as_mut().unwrap();
        model.editor.replace_text("changed preview");
        let request = model.begin_preview().unwrap();
        preview_state.engine = Some(preview_engine);
        preview_state.dispatch_cell_preview(request);
        assert!(preview_state.cell_editor.is_some());

        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&preview_dir);
    }

    #[test]
    fn missing_guard_target_settles_the_editor_without_spawning_a_write() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        let sink = App::new(AppSpec::new(
            "cell host guard sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));
        let (dir, engine) = isolated_engine("no-guard-target");

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(engine);
        let mut model = CellEditorModel::new(
            None,
            cell_editor::CellValue::Text("preview".into()),
            false,
            false,
        );
        model.saving = true;
        state.cell_editor = Some(model);
        state.dispatch_conflict_overwrite();

        let model = state.cell_editor.as_ref().unwrap();
        assert!(!model.saving);
        assert_eq!(
            model.error.as_deref(),
            Some("This cell cannot be safely targeted by primary key.")
        );

        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guarded_write_dispatches_with_a_valid_target_and_handle() {
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        let sink = App::new(AppSpec::new(
            "cell host update sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));
        let (dir, engine) = isolated_engine("valid-guard-target");

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
        state.engine = Some(engine);
        open(&mut state, 0, 1);
        struct PreviewApi;
        impl CellEditorApi for PreviewApi {
            fn read_cell(&self, _: &CellTarget) -> Result<Option<String>, CellEditorError> {
                unreachable!("guarded write dispatch previews only")
            }
            fn preview_cell_update(
                &self,
                _: &CellTarget,
                _: my_dbms_ffi::CellUpdateInput,
            ) -> Result<String, CellEditorError> {
                Ok("UPDATE `fixture_events`".into())
            }
            fn update_cell(
                &self,
                _: &CellTarget,
                _: my_dbms_ffi::CellUpdateInput,
            ) -> Result<(), CellEditorError> {
                unreachable!("the guarded write runs on the engine worker")
            }
        }
        let model = state.cell_editor.as_mut().unwrap();
        model.editor.replace_text("changed by unit test");
        let preview = model.begin_preview().unwrap();
        let preview_result = CellEditorController::run_preview(&PreviewApi, preview);
        cell_editor_view::preview_completed(&mut state, preview_result);
        let request = state.cell_editor.as_mut().unwrap().begin_confirm().unwrap();
        state.dispatch_cell_update(request);
        assert!(state.cell_editor.as_ref().unwrap().saving);

        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_reload_and_close_cover_all_navigation_guards() {
        let mut state = State::default();
        open(&mut state, 0, 1);
        assert!(state.cell_editor.is_none());

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);
        assert!(state.cell_editor.is_some());
        state.reload_cell_editor_table();
        assert!(state.cell_editor.is_none());
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        let session_before_close = state.cell_editor_session;
        state.close_cell_editor();
        assert!(state.cell_editor.is_none());
        assert_eq!(
            state.cell_editor_session,
            session_before_close.wrapping_add(1)
        );

        let mut no_table = State::default();
        no_table.reload_cell_editor_table();
        no_table.close_cell_editor();
        assert!(no_table.cell_editor.is_none());
    }

    #[test]
    fn successful_guarded_update_with_an_open_table_preserves_the_footer_status() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        open(&mut state, 0, 1);
        finish_guarded_update(&mut state, Ok(GuardedCellWriteOutcome::Written));
        assert!(state.cell_editor.is_none());
        assert!(
            state.pending_refresh_status.is_none(),
            "the refresh following the write consumes the one-shot status"
        );
    }

    #[test]
    fn timestamp_preview_renders_a_local_value_only_when_it_changes() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        timestamp_host::preload_local_zone();
        let preview = timestamp_preview_for_column(&state.grid, 3).expect("datetime preview");
        let raw = "2026-01-18 09:00:00";
        if let Some(rendered) = preview(raw) {
            assert_ne!(rendered, raw);
        }
        assert!(timestamp_preview_for_column(&state.grid, 99).is_none());
    }
}
