//! In-process UI harness for the Rune E2E flows.
//!
//! Workers are replaced by explicit synthetic completions: every click still
//! goes through the mounted element tree, and only the engine's reply is
//! injected at the exact boundary the real worker calls. No live database is
//! involved.

use crate::*;
use my_dbms_ffi::CellUpdateInput;
use rune::{App, AppSpec, ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const VIEWPORT: (f32, f32) = (1280.0, 800.0);
static ENGINE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(crate) struct Harness {
    pub rt: Runtime<State>,
    /// Kept alive so `AppHandle` completions have a valid owner.
    sink: App<State>,
}

impl Harness {
    pub(crate) fn new(mut state: State) -> Self {
        // An isolated, idle SQLite state engine satisfies the request/response
        // lifecycle. No ACTIVE_HANDLE is installed, so no worker ever fetches.
        if state.engine.is_none() {
            let label = ENGINE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("mydbms-e2e-a-{}-{label}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("isolated engine directory");
            state.engine = Some(
                ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
                    .expect("isolated engine"),
            );
        }
        let sink = App::new(AppSpec::new("e2e", (16.0, 16.0), State::default, view));
        let mut rt = Runtime::new(state, view, VIEWPORT, Env::new(true, 1.0));
        rt.frame(0.0);
        let mut harness = Self { rt, sink };
        harness.settle(4);
        harness
    }

    pub(crate) fn fixture() -> Self {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        Self::new(state)
    }

    /// Empty startup state with real profile records, no selected connection,
    /// and a mounted tab workspace so page completions have an identity.
    pub(crate) fn empty() -> Self {
        let mut state = connections::fixture_state();
        tabs_host::initialize(&mut state, None);
        Self::new(state)
    }

    pub(crate) fn frame(&mut self, dt: f64) {
        self.rt.frame(dt);
    }

    /// Marks state changed outside a handler so the next frame rebuilds the view.
    pub(crate) fn invalidate(&mut self) {
        self.rt.invalidate();
    }

    pub(crate) fn settle(&mut self, frames: usize) {
        for index in 0..frames {
            self.rt.frame((index + 1) as f64 / 120.0);
        }
    }

    /// Frame until `predicate` holds, so a worker's side effect (a persisted
    /// preference, a queued completion) is observed instead of raced. A short
    /// sleep gives the worker thread wall-clock time between frames.
    pub(crate) fn settle_until(&mut self, what: &str, predicate: impl Fn(&Harness) -> bool) {
        for _ in 0..600 {
            self.frame(1.0 / 60.0);
            if predicate(self) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("timed out waiting for {what}");
    }

    /// Inject the export worker's progress and, when given, its final outcome
    /// into the running full-table export through the same dispatch fencing the
    /// worker callbacks use. Returns the request token so late callbacks can be
    /// proven fenced. Passing `None` stops at the progress frame so the caller
    /// can assert the mounted progress text before it settles.
    pub(crate) fn complete_full_table_export(
        &mut self,
        progress: &[complete_table_export::ExportProgress],
        result: Option<Result<usize, complete_table_export::CompleteTableExportError>>,
    ) -> complete_table_export_host::Token {
        let token = self.rt.state.complete_table_export.token();
        let tab_id = tabs_host::active_tab_id(&self.rt.state);
        for update in progress {
            complete_table_export_dispatch::apply_progress(
                &mut self.rt.state,
                &tab_id,
                token,
                *update,
            );
        }
        self.invalidate();
        self.settle(4);
        if let Some(result) = result {
            complete_table_export_dispatch::apply_finish(
                &mut self.rt.state,
                &tab_id,
                token,
                result,
            );
            self.invalidate();
            self.settle(4);
        }
        token
    }

    pub(crate) fn elements(&self) -> Vec<ElementInfo> {
        self.rt
            .elements()
            .into_iter()
            .filter(|element| !element.exiting)
            .collect()
    }

    pub(crate) fn find(&self, key: &str) -> ElementInfo {
        self.elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected mounted element {key}"))
    }

    pub(crate) fn has(&self, key: &str) -> bool {
        self.elements()
            .iter()
            .any(|element| element.key.as_deref() == Some(key))
    }

    pub(crate) fn assert_mounted(&self, key: &str, role: &str) -> ElementInfo {
        let element = self.find(key);
        assert_eq!(
            element.role, role,
            "{key} must be mounted as {role}, got {}",
            element.role
        );
        assert!(
            element.visible[2] > 0.0 && element.visible[3] > 0.0,
            "{key} must be visible"
        );
        element
    }

    pub(crate) fn find_labeled(&self, label: &str, role: &str) -> ElementInfo {
        self.elements()
            .into_iter()
            .find(|element| element.role == role && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("expected mounted {role} labeled {label}"))
    }

    pub(crate) fn click_point(&mut self, x: f32, y: f32) {
        self.rt.pointer_move(x, y);
        self.rt.frame(1.0 / 120.0);
        self.rt.pointer_down(x, y);
        self.rt.frame(1.0 / 120.0);
        self.rt.pointer_up(x, y);
        self.rt.frame(1.0 / 120.0);
    }

    pub(crate) fn center(element: &ElementInfo) -> (f32, f32) {
        (
            element.rect[0] + element.rect[2] / 2.0,
            element.rect[1] + element.rect[3] / 2.0,
        )
    }

    pub(crate) fn click_key(&mut self, key: &str) {
        let point = Self::center(&self.find(key));
        self.click_point(point.0, point.1);
    }

    pub(crate) fn click_label(&mut self, label: &str, role: &str) {
        let point = Self::center(&self.find_labeled(label, role));
        self.click_point(point.0, point.1);
    }

    /// Two presses at the same point without an intervening pointer move, as a
    /// real double click arrives.
    pub(crate) fn double_click_point(&mut self, x: f32, y: f32) {
        self.rt.pointer_move(x, y);
        self.rt.frame(1.0 / 120.0);
        for _ in 0..2 {
            self.rt.pointer_down(x, y);
            self.rt.frame(1.0 / 120.0);
            self.rt.pointer_up(x, y);
            self.rt.frame(1.0 / 120.0);
        }
    }

    pub(crate) fn key(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        self.rt.frame(1.0 / 60.0);
    }

    pub(crate) fn chord(&mut self, key: Key, mods: Mods) {
        self.rt.key(KeyEvent { key, mods });
        self.rt.frame(1.0 / 60.0);
    }

    pub(crate) fn type_text(&mut self, text: &str) {
        for (index, ch) in text.chars().enumerate() {
            self.rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            self.rt.frame((index + 1) as f64 / 60.0);
        }
    }

    pub(crate) fn cell_rect(&self, column_key: &str) -> [f32; 4] {
        self.elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(column_key))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .unwrap_or_else(|| panic!("no mounted gridcell for {column_key}"))
            .rect
    }

    /// Assert the installed page's first row and the mounted text for it.
    pub(crate) fn assert_first_cell(&self, column_key: &str, expected: &str) {
        let column = self
            .rt
            .state
            .grid
            .column_identity_at(1)
            .expect("grid column");
        assert_eq!(column, column_key);
        assert_eq!(
            self.rt.state.grid.display_cell_value(0, 1),
            Some(expected),
            "installed page does not show {expected}"
        );
        assert!(
            self.elements().iter().any(|element| {
                element.role == "text"
                    && element.path.contains(column_key)
                    && element.text.as_deref() == Some(expected)
                    && element.visible[2] > 0.0
                    && element.visible[3] > 0.0
            }),
            "no mounted grid text {expected} in {column_key}"
        );
    }

    /// Install a synthetic table page through the same completion path the
    /// browse worker uses. The generation and identities come from the state
    /// produced by the clicks under test, so a stale response would be fenced.
    pub(crate) fn complete_page(&mut self, page: TablePageRecord) {
        let state = &self.rt.state;
        let (profile, database, table) = (
            state.profile.clone().expect("profile selected"),
            state.database.clone().expect("database selected"),
            state.table.clone().expect("table selected"),
        );
        let tabs = state.tabs.as_ref().expect("mounted tab workspace");
        let (tab_id, session_id) = (tabs.active().id.clone(), tabs.active().session_id.clone());
        let generation = state.page_generation;
        let key = grid_table_key(&profile, &database, &table);
        let presentation_key = tabs_host::contextual_ui_key(&state, &profile, &database, &table);
        let has_primary_key = page
            .columns
            .as_ref()
            .is_some_and(|columns| columns.iter().any(|column| column.column_key == "PRI"));
        let prepared = grid::prepare_page(key.clone(), &page, None).expect("valid synthetic page");
        let result: PageResult = Ok((
            prepared,
            has_primary_key,
            page.has_more,
            page.row_count,
            page.offset,
            None,
            None,
        ));
        let completion = PageCompletion {
            profile,
            database,
            table,
            tab_id,
            session_id,
            generation,
            key,
            presentation_key,
            displayed_request: TableBrowseInput {
                offset: page.offset,
                page_size: state.browse.page_size,
                sort: state.browse.sort.clone(),
                filters: state.browse.filters.clone(),
                default_sort: None,
            },
            result,
            timestamp_handle: self.sink.handle(),
            refresh_status: self.rt.state.pending_refresh_status.take(),
        };
        complete_table_page(&mut self.rt.state, completion);
        self.rt.invalidate();
        self.rt.frame(1.0 / 60.0);
        self.settle(4);
    }

    /// Install this harness's sink as the active app handle, so hosts that
    /// dispatch worker completions can do so. Returns the previous handle for
    /// [`Self::restore_handle`]; the sink is never drained here, so worker
    /// results stay queued and the test injects the completion it asserts.
    pub(crate) fn activate_handle(&self) -> Option<rune::AppHandle<State>> {
        ACTIVE_HANDLE.with(|handle| handle.lock().unwrap().replace(self.sink.handle()))
    }

    pub(crate) fn restore_handle(&self, previous: Option<rune::AppHandle<State>>) {
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = previous);
    }

    /// Attach an in-memory clipboard to the runtime and return it for reads.
    pub(crate) fn use_memory_clipboard(&mut self) -> rune::clipboard::MemoryClipboard {
        let clipboard = rune::clipboard::memory();
        self.rt.use_clipboard(&clipboard);
        clipboard
    }

    /// Deliver the row-delete worker's SQL preview to the pending request.
    pub(crate) fn complete_row_delete_preview(
        &mut self,
        result: Result<Vec<String>, engine::RowDeleteError>,
    ) {
        let operation_id = self
            .rt
            .state
            .row_delete_preview
            .as_ref()
            .expect("row delete preview is pending")
            .operation_id;
        row_delete_host::complete_preview(&mut self.rt.state, operation_id, result);
        self.invalidate();
        self.settle(4);
    }

    /// Deliver the row-delete worker's deleted-row count to the pending delete.
    pub(crate) fn complete_row_delete(&mut self, result: Result<u64, engine::RowDeleteError>) {
        let operation_id = self
            .rt
            .state
            .row_delete_pending_delete
            .as_ref()
            .expect("row delete is pending")
            .operation_id;
        row_delete_host::complete_delete(&mut self.rt.state, operation_id, result);
        self.invalidate();
        self.settle(4);
    }

    /// Synthetic table catalog reply for `choose_database`.
    pub(crate) fn install_table_catalog(&mut self, tables: &[&str]) {
        let state = &mut self.rt.state;
        state.tables = tables.iter().map(|name| (*name).to_owned()).collect();
        state.loading = false;
        state.status = "Choose a table".into();
        state.error = None;
        state.set_connection_status(ConnectionStatus::Connected);
        self.rt.invalidate();
    }
}

/// Create one synthetic page with the fixture schema and event labels.
pub(crate) fn page(
    events: &[&str],
    offset: u64,
    page_size: u32,
    has_more: bool,
) -> TablePageRecord {
    let columns = vec![
        TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        },
        TableColumnRecord {
            name: "event".into(),
            data_type: "VARCHAR(128)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "state".into(),
            data_type: "VARCHAR(24)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "created_at".into(),
            data_type: "DATETIME".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "payload".into(),
            data_type: "JSON".into(),
            nullable: false,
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
        truncated_bitmap: vec![0; events.len()],
    };
    let row_count = events.len() as u32;
    TablePageRecord {
        columns: Some(columns),
        column_chunks: vec![
            chunk(
                ColumnKind::SignedInteger,
                events
                    .iter()
                    .enumerate()
                    .map(|(index, _)| 1001 + index as i64)
                    .collect(),
                Vec::new(),
            ),
            chunk(
                ColumnKind::Text,
                Vec::new(),
                events.iter().map(|value| (*value).to_owned()).collect(),
            ),
            chunk(
                ColumnKind::Text,
                Vec::new(),
                events.iter().map(|_| "queued".to_owned()).collect(),
            ),
            chunk(
                ColumnKind::DateTime,
                Vec::new(),
                events
                    .iter()
                    .map(|_| "2026-01-18 09:00:00".to_owned())
                    .collect(),
            ),
            chunk(
                ColumnKind::Json,
                Vec::new(),
                events.iter().map(|_| "{}".to_owned()).collect(),
            ),
        ],
        offset,
        page_size,
        has_more,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count,
        column_count: 5,
        schema_generation: 1,
        effective_sort: None,
    }
}

/// Stand-in for the cell editor's preview SQL worker.
struct SyntheticCellApi;

impl cell_editor::CellEditorApi for SyntheticCellApi {
    fn read_cell(
        &self,
        _: &cell_editor::CellTarget,
    ) -> Result<Option<String>, cell_editor::CellEditorError> {
        Ok(None)
    }

    fn preview_cell_update(
        &self,
        _: &cell_editor::CellTarget,
        _: CellUpdateInput,
    ) -> Result<String, cell_editor::CellEditorError> {
        Ok("UPDATE fixture_events SET event = 'invoice.updated'".into())
    }

    #[cfg(test)]
    fn update_cell(
        &self,
        _: &cell_editor::CellTarget,
        _: CellUpdateInput,
    ) -> Result<(), cell_editor::CellEditorError> {
        Ok(())
    }
}

pub(crate) fn complete_preview(harness: &mut Harness) {
    let request = harness
        .rt
        .state
        .cell_editor
        .as_mut()
        .expect("editor mounted")
        .begin_preview()
        .expect("editable draft");
    let result = cell_editor::CellEditorController::run_preview(&SyntheticCellApi, request);
    cell_editor_view::preview_completed(&mut harness.rt.state, result);
    harness.invalidate();
    harness.frame(1.0 / 60.0);
    harness.settle(4);
}
