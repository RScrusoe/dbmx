//! Worker side for explicitly resolving truncated cells in a selected row.
//! The shell owns context capture and completion delivery; this adapter never
//! fetches from a UI callback and never mutates the immutable page snapshot.

use super::GridState;
use crate::cell_editor::CellEditorApi;
use crate::cell_editor_view::target_from_grid;
use my_dbms_ffi::ProfileAccessMode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Identifies the exact rendered context a completion belongs to. Hosts must
/// compare every field before applying returned values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectorValueContext {
    pub tab_id: String,
    pub session_id: String,
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub schema_generation: u64,
    pub page_generation: u64,
    pub row_identity: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectorValueCompletion {
    pub context: InspectorValueContext,
    pub generation: u64,
    /// Successful reads only. `None` means SQL NULL; `Some("NULL")` is text.
    pub values: Vec<(usize, Option<String>)>,
}

#[derive(Clone, Default)]
pub struct InspectorValueCancellation(Arc<AtomicU64>);

impl InspectorValueCancellation {
    pub fn issue(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }
    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
    pub fn current(&self, generation: u64) -> bool {
        self.0.load(Ordering::Acquire) == generation
    }
}

/// Small immutable worker request; the retained grid never leaves the UI thread.
#[derive(Clone)]
pub struct Request {
    pub context: InspectorValueContext,
    pub generation: u64,
    pub targets: Vec<(usize, crate::cell_editor::CellTarget)>,
}

pub fn prepare(
    grid: &GridState,
    row: usize,
    context: InspectorValueContext,
    generation: u64,
    access_mode: ProfileAccessMode,
) -> Option<Request> {
    if grid.row_identity_at(row)? != context.row_identity {
        return None;
    }
    let mut targets = Vec::new();
    for column in 0..grid.column_count() {
        if !grid.cell_is_truncated(row, column) {
            continue;
        }
        if let Ok(target) = target_from_grid(
            grid,
            row,
            column,
            context.session_id.clone(),
            context.profile_id.clone(),
            context.database.clone(),
            context.table.clone(),
            context.page_generation,
            access_mode,
        ) {
            targets.push((column, target));
        }
    }
    Some(Request {
        context,
        generation,
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_editor::{CellEditorError, CellTarget};
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord, TablePageRecord};
    use std::sync::Mutex;

    struct FakeApi {
        calls: Mutex<Vec<String>>,
        cancel_on_read: Option<InspectorValueCancellation>,
        result: Result<Option<String>, CellEditorError>,
    }

    impl CellEditorApi for FakeApi {
        fn read_cell(&self, target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push(target.target_column.clone());
            let first = calls.len() == 1;
            drop(calls);
            if first {
                if let Some(cancel) = &self.cancel_on_read {
                    cancel.cancel();
                }
            }
            self.result.clone()
        }
        fn preview_cell_update(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            unreachable!()
        }
        fn update_cell(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            unreachable!()
        }
    }

    fn synthetic_grid(pk_null: bool, pk_truncated: bool) -> GridState {
        let columns = vec![
            TableColumnRecord {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: true,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "a".into(),
                data_type: "TEXT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "b".into(),
                data_type: "TEXT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let chunk =
            |kind, null_bitmap, int64_values, string_values, truncated_bitmap| ColumnChunk {
                kind,
                null_bitmap,
                int64_values,
                float64_values: vec![],
                string_values,
                binary_values: vec![],
                truncated_bitmap,
            };
        let page = TablePageRecord {
            columns: Some(columns),
            column_chunks: vec![
                chunk(
                    ColumnKind::SignedInteger,
                    if pk_null { vec![1] } else { vec![] },
                    vec![7],
                    vec![],
                    if pk_truncated { vec![1] } else { vec![] },
                ),
                chunk(
                    ColumnKind::Text,
                    vec![],
                    vec![],
                    vec!["preview-a".into()],
                    vec![1],
                ),
                chunk(
                    ColumnKind::Text,
                    vec![],
                    vec![],
                    vec!["preview-b".into()],
                    vec![1],
                ),
            ],
            offset: 0,
            page_size: 1,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 3,
            schema_generation: 1,
            effective_sort: None,
        };
        let mut grid = GridState::default();
        grid.install_page(crate::grid::prepare_page("p/d/t", &page, None).unwrap());
        grid
    }

    fn context(grid: &GridState) -> InspectorValueContext {
        InspectorValueContext {
            tab_id: "tab".into(),
            session_id: "session".into(),
            profile_id: "profile".into(),
            database: "db".into(),
            table: "t".into(),
            schema_generation: grid.schema_generation().unwrap(),
            page_generation: 1,
            row_identity: grid.row_identity_at(0).unwrap().into(),
        }
    }

    #[test]
    fn prepare_skips_truncated_targets_when_primary_key_is_missing_or_sql_null() {
        for (null, truncated) in [(false, true), (true, false)] {
            let grid = synthetic_grid(null, truncated);
            let request =
                prepare(&grid, 0, context(&grid), 1, ProfileAccessMode::ReadOnly).unwrap();
            assert!(request.targets.is_empty());
        }
    }

    #[test]
    fn cancellation_after_first_of_multiple_reads_prevents_second_read() {
        let grid = synthetic_grid(false, false);
        let request = prepare(&grid, 0, context(&grid), 1, ProfileAccessMode::ReadOnly).unwrap();
        assert_eq!(request.targets.len(), 2);
        let cancellation = InspectorValueCancellation::default();
        let generation = cancellation.issue();
        let api = FakeApi {
            calls: Mutex::new(vec![]),
            cancel_on_read: Some(cancellation.clone()),
            result: Ok(Some("full".into())),
        };
        assert!(run(
            &api,
            &cancellation,
            Request {
                generation,
                ..request
            }
        )
        .is_none());
        assert_eq!(*api.calls.lock().unwrap(), vec!["a"]);
    }

    // The shared scene fixture includes a truncated JSON field and an intact
    // primary key. These checks pin the safety boundary used by the inspector.
    #[test]
    fn prepare_targets_only_truncated_non_key_cells_with_complete_keys() {
        let mut state = crate::State::default();
        crate::fixture_inspector_scene(&mut state);
        let context = InspectorValueContext {
            tab_id: "tab".into(),
            session_id: "session".into(),
            profile_id: "profile".into(),
            database: "db".into(),
            table: "events".into(),
            schema_generation: state.grid.schema_generation().unwrap(),
            page_generation: 7,
            row_identity: state.grid.row_identity_at(2).unwrap().into(),
        };
        let request = prepare(&state.grid, 2, context, 4, ProfileAccessMode::ReadOnly).unwrap();
        assert_eq!(
            request
                .targets
                .iter()
                .map(|(column, _)| *column)
                .collect::<Vec<_>>(),
            vec![4]
        );
        assert_eq!(request.targets[0].1.primary_key_values[0].value, "1003");
    }

    #[test]
    fn prepare_rejects_changed_row_and_omits_untruncated_cells() {
        let mut state = crate::State::default();
        crate::fixture_inspector_scene(&mut state);
        let context = InspectorValueContext {
            tab_id: "tab".into(),
            session_id: "session".into(),
            profile_id: "profile".into(),
            database: "db".into(),
            table: "events".into(),
            schema_generation: state.grid.schema_generation().unwrap(),
            page_generation: 7,
            row_identity: "stale".into(),
        };
        assert!(prepare(&state.grid, 2, context, 4, ProfileAccessMode::ReadOnly).is_none());
    }
}

/// Failed reads leave their preview intact. Cancellation is checked on both
/// sides of each synchronous FFI call, which itself cannot be interrupted.
pub fn run(
    api: &dyn CellEditorApi,
    cancellation: &InspectorValueCancellation,
    request: Request,
) -> Option<InspectorValueCompletion> {
    let mut values = Vec::new();
    for (column, target) in request.targets {
        if !cancellation.current(request.generation) {
            return None;
        }
        let result = api.read_cell(&target);
        if !cancellation.current(request.generation) {
            return None;
        }
        if let Ok(value) = result {
            values.push((column, value));
        }
    }
    cancellation
        .current(request.generation)
        .then_some(InspectorValueCompletion {
            context: request.context,
            generation: request.generation,
            values,
        })
}
