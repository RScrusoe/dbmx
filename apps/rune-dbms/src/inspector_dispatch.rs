//! Selected-row full values are private to the inspector, never installed into
//! the immutable browse page. The poll hook reconciles every ownership change.
use crate::*;
use grid::inspector::json::{build_json_tree_model, JsonTreeNode};
use grid::inspector::value_host::{
    self, InspectorValueCancellation, InspectorValueCompletion, InspectorValueContext,
};
use rune::Tx;
use rune_kit::TreeModel;
use std::collections::HashMap;

#[derive(Default)]
pub struct HostState {
    context: Option<InspectorValueContext>,
    cancellation: InspectorValueCancellation,
    generation: u64,
    values: Vec<(usize, Option<String>)>,
    /// Per-column virtualized JSON trees. Kept here so no FFI or `State` layout change
    /// is needed: the row detail already owns this host for full-value reads.
    pub json_trees: HashMap<usize, TreeModel<JsonTreeNode>>,
    json_tree_signatures: HashMap<usize, String>,
}

/// Mirrors the presentation rule in the shell so the tree and raw views cannot
/// disagree without depending on a private helper there.
fn shows_raw(s: &State, column: &str) -> bool {
    let presentation = &s.inspector_presentation;
    presentation
        .row_identity
        .as_deref()
        .zip(s.inspector.as_ref().map(|row| row.row_identity.as_str()))
        .is_some_and(|(owner, current)| owner == current)
        && presentation.raw_columns.contains(column)
}

/// Rebuild only trees whose source cell changed. Row identity, raw toggle, data type,
/// truncation, value and column all take part in the signature, so a stale row or a
/// resolved full value can never leave an old tree mounted. Closing the inspector or
/// switching rows clears the trees with the rest of the row-scoped presentation state.
pub fn sync_json_trees(s: &mut State) {
    let Some(inspector) = s.inspector.as_ref() else {
        s.inspector_values.json_trees.clear();
        s.inspector_values.json_tree_signatures.clear();
        return;
    };
    let row_identity = inspector.row_identity.as_str();
    let mut trees = HashMap::new();
    let mut signatures = HashMap::new();
    for (column, cell) in inspector.cells.iter().enumerate() {
        let tree = cell.cached_json_tree.as_ref();
        let raw = shows_raw(s, &cell.column_name);
        if tree.is_none() || raw {
            continue;
        }
        let signature = format!(
            "{row_identity}|{column}|{raw}|{}|{}|{:?}",
            cell.data_type, cell.truncated, cell.value
        );
        if s.inspector_values.json_tree_signatures.get(&column) == Some(&signature) {
            if let Some(model) = s.inspector_values.json_trees.remove(&column) {
                trees.insert(column, model);
            }
        } else {
            let key = format!("row-inspector-json-tree-{column}");
            trees.insert(column, build_json_tree_model(tree.unwrap(), key));
        }
        signatures.insert(column, signature);
    }
    s.inspector_values.json_trees = trees;
    s.inspector_values.json_tree_signatures = signatures;
}

fn context(s: &State) -> Option<InspectorValueContext> {
    if s.route != Route::Browse || !s.has_page || s.loading {
        return None;
    }
    let inspector = s.inspector.as_ref()?;
    if s.grid.row_identity_at(inspector.row_index)? != inspector.row_identity {
        return None;
    }
    Some(InspectorValueContext {
        tab_id: tabs_host::active_tab_id(s),
        session_id: tabs_host::active_session_id(s),
        profile_id: s.profile.clone()?,
        database: s.database.clone()?,
        table: s.table.clone()?,
        schema_generation: s.grid.schema_generation()?,
        page_generation: s.page_generation,
        row_identity: inspector.row_identity.clone(),
    })
}

/// Install resolved full values and refresh their derived JSON/caption caches.
/// Returns true when a cell changed, so callers can rebuild row-scoped tree models.
fn apply_values(s: &mut State) -> bool {
    let Some(inspector) = s.inspector.as_mut() else {
        return false;
    };
    let mut changed = false;
    for (column, value) in &s.inspector_values.values {
        if let Some(cell) = inspector
            .cells
            .get_mut(*column)
            .filter(|cell| cell.truncated)
        {
            cell.value = value.clone();
            cell.rendered_value = value.clone();
            cell.truncated = false;
            cell.refresh_caches();
            changed = true;
        }
    }
    changed
}

/// Select/copy the canonical text of one inspector field. Uses the same
/// identity fence and resolved-value fallback as the existing Copy action, and
/// never logs a value.
pub fn select_field_text(s: &mut State, row: usize, column: usize, tx: &mut Tx) {
    let resolved = s
        .inspector
        .as_ref()
        .filter(|inspected| {
            inspected.row_index == row
                && Some(inspected.row_identity.as_str()) == s.grid.row_identity_at(row)
        })
        .and_then(|inspected| inspected.cells.get(column))
        .filter(|cell| !cell.truncated)
        .and_then(|cell| crate::grid::inspector::canonical_field_text(cell.value.as_deref()));
    let text = match resolved {
        Some(text) => text,
        None if s.grid.cell_is_truncated(row, column) => {
            s.error = Some("Select text blocked: this field is only a truncated preview".into());
            return;
        }
        None => s
            .grid
            .raw_cell_value(row, column)
            .and_then(|raw| crate::grid::inspector::canonical_field_text(Some(raw)))
            .unwrap_or_else(|| "NULL".to_owned()),
    };
    tx.copy(text);
    s.error = None;
    s.status = "Field text selected".into();
}

pub fn values_current(s: &State) -> bool {
    context(s).is_some() && context(s) == s.inspector_values.context
}

pub fn complete(s: &mut State, completion: InspectorValueCompletion) -> bool {
    if context(s).as_ref() != Some(&completion.context)
        || s.inspector_values.context.as_ref() != Some(&completion.context)
        || s.inspector_values.generation != completion.generation
        || !s
            .inspector_values
            .cancellation
            .current(completion.generation)
    {
        return false;
    }
    s.inspector_values.values = completion.values;
    if apply_values(s) {
        sync_json_trees(s);
    }
    true
}

pub fn poll(s: &mut State) -> bool {
    let next = context(s);
    if next == s.inspector_values.context {
        apply_values(s);
        sync_json_trees(s);
        return false;
    }
    sync_json_trees(s);
    s.inspector_values.cancellation.cancel();
    s.inspector_values.values.clear();
    s.inspector_values.context = next.clone();
    let Some(next) = next else {
        return false;
    };
    let row = s.inspector.as_ref().unwrap().row_index;
    let generation = s.inspector_values.cancellation.issue();
    s.inspector_values.generation = generation;
    let access = s
        .profiles
        .iter()
        .find(|p| p.id == next.profile_id)
        .map(|p| p.access_mode)
        .unwrap_or(ProfileAccessMode::ReadOnly);
    let Some(request) = value_host::prepare(&s.grid, row, next, generation, access) else {
        return false;
    };
    if request.targets.is_empty() {
        return false;
    }
    let Some(engine) = s.engine.clone() else {
        return false;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return false;
    };
    let cancellation = s.inspector_values.cancellation.clone();
    std::thread::spawn(move || {
        let api = cell_editor::FfiCellEditorApi::new(engine);
        if let Some(result) = value_host::run(&api, &cancellation, request) {
            handle.update(move |s, _| {
                complete(s, result);
            });
        }
    });
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_editor::{CellEditorApi, CellEditorError, CellTarget};
    struct Api {
        value: Result<Option<String>, CellEditorError>,
        cancel: Option<InspectorValueCancellation>,
    }
    impl CellEditorApi for Api {
        fn read_cell(&self, target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            assert_eq!(target.target_column, "payload");
            assert_eq!(target.primary_key_values[0].value, "1003");
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
            self.value.clone()
        }
        fn preview_cell_update(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            panic!("read only")
        }
        fn update_cell(
            &self,
            _: &CellTarget,
            _: my_dbms_ffi::CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            panic!("read only")
        }
    }
    fn setup() -> (State, value_host::Request) {
        let mut s = State::default();
        fixture_inspector_scene(&mut s);
        poll(&mut s);
        let request = value_host::prepare(
            &s.grid,
            2,
            context(&s).unwrap(),
            s.inspector_values.generation,
            ProfileAccessMode::ReadOnly,
        )
        .unwrap();
        assert_eq!(request.targets.len(), 1);
        (s, request)
    }
    fn api(value: Result<Option<String>, CellEditorError>) -> Api {
        Api {
            value,
            cancel: None,
        }
    }
    #[test]
    fn inspector_full_read_preserves_page_and_distinguishes_null() {
        for value in [
            Some("{\"complete\":true}".into()),
            Some("NULL".into()),
            None,
        ] {
            let (mut s, request) = setup();
            let raw = s.grid.raw_cell_value(2, 4).map(str::to_owned);
            let result = value_host::run(
                &api(Ok(value.clone())),
                &s.inspector_values.cancellation,
                request,
            )
            .unwrap();
            assert!(complete(&mut s, result));
            let field = &s.inspector.as_ref().unwrap().cells[4];
            assert_eq!(field.value, value);
            assert!(!field.truncated);
            assert_eq!(s.grid.raw_cell_value(2, 4), raw.as_deref());
            assert!(s.grid.cell_is_truncated(2, 4));
        }
    }
    #[test]
    fn resolved_json_full_read_auto_builds_the_virtualized_tree() {
        let (mut s, request) = setup();
        let json = r#"{"background_tracing_id":42,"changed_at":"2026-11-20"}"#;
        let result = value_host::run(
            &api(Ok(Some(json.into()))),
            &s.inspector_values.cancellation,
            request,
        )
        .unwrap();
        assert!(complete(&mut s, result));

        let cell = &s.inspector.as_ref().unwrap().cells[4];
        assert!(!cell.truncated);
        assert!(
            cell.cached_json_tree.is_some(),
            "the resolved full value must be auto-detected as JSON"
        );
        let model = s
            .inspector_values
            .json_trees
            .get(&4)
            .expect("tree model built from the resolved value");
        let ids = (0..model.visible_len())
            .filter_map(|row| model.visible_id(row).map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(ids.contains(&grid::inspector::json::json_node_id("$")));
        assert!(ids.contains(&grid::inspector::json::json_node_id(
            "$/background_tracing_id"
        )));
        assert!(ids.contains(&grid::inspector::json::json_node_id("$/changed_at")));
        assert_eq!(
            cell.value.as_deref(),
            Some(json),
            "canonical bytes unchanged"
        );
    }

    #[test]
    fn inspector_failed_and_cancelled_reads_keep_preview() {
        let (mut s, request) = setup();
        let result = value_host::run(
            &api(Err(CellEditorError::ApiFailure)),
            &s.inspector_values.cancellation,
            request.clone(),
        )
        .unwrap();
        assert!(complete(&mut s, result));
        assert!(s.inspector.as_ref().unwrap().cells[4].truncated);
        let mut fake = api(Ok(Some("complete".into())));
        fake.cancel = Some(s.inspector_values.cancellation.clone());
        assert!(value_host::run(&fake, &s.inspector_values.cancellation, request).is_none());
        assert!(s.inspector.as_ref().unwrap().cells[4].truncated);
    }
    #[test]
    fn missing_profile_defaults_read_only_value_read() {
        let mut s = State::default();
        fixture_inspector_scene(&mut s);
        // The active profile is intentionally absent from the catalog. The
        // inspector must still resolve truncated values, but read-only only.
        s.profiles.clear();
        poll(&mut s);
        let cx = context(&s).unwrap();
        let access = s
            .profiles
            .iter()
            .find(|p| p.id == cx.profile_id)
            .map(|p| p.access_mode)
            .unwrap_or(ProfileAccessMode::ReadOnly);
        assert_eq!(access, ProfileAccessMode::ReadOnly);
        let request = value_host::prepare(&s.grid, 2, cx, s.inspector_values.generation, access)
            .expect("a missing profile still prepares the truncated cell read-only");
        assert_eq!(request.targets.len(), 1);
        assert_eq!(
            request.targets[0].1.access_mode,
            ProfileAccessMode::ReadOnly,
            "a missing profile fails closed to read-only"
        );
        let raw = s.grid.raw_cell_value(2, 4).map(str::to_owned);
        // The fake Api panics on any preview/update call, so completing the
        // read proves no write is dispatched for the read-only target.
        let result = value_host::run(
            &api(Ok(Some("complete".into()))),
            &s.inspector_values.cancellation,
            request,
        )
        .expect("a read-only target still allows the value read");
        assert!(complete(&mut s, result));
        assert_eq!(
            s.inspector.as_ref().unwrap().cells[4].value.as_deref(),
            Some("complete")
        );
        assert_eq!(s.grid.raw_cell_value(2, 4), raw.as_deref());
    }
    #[test]
    fn inspector_completion_rejects_row_page_tab_schema_and_close_changes() {
        for change in 0..5 {
            let (mut s, request) = setup();
            let mut result = value_host::run(
                &api(Ok(Some("complete".into()))),
                &s.inspector_values.cancellation,
                request,
            )
            .unwrap();
            match change {
                0 => s.inspector = grid::inspector::inspect_row(&s.grid, 1),
                1 => s.page_generation += 1,
                2 => {
                    tabs_host::initialize(&mut s, None);
                    tabs_host::add(&mut s);
                }
                3 => result.context.schema_generation += 1,
                _ => s.inspector = None,
            }
            assert!(!complete(&mut s, result));
        }
    }
    fn inspector_test_view(s: &State, cx: &mut Cx<State>) -> El {
        let kit = app_kit(s, cx.system_dark());
        row_inspector(s, s.inspector.as_ref().unwrap(), &kit)
    }
    #[test]
    fn mounted_inspector_resolved_copy_uses_complete_canonical_json_at_both_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let (mut s, request) = setup();
            let raw = " {\"complete\":true} ";
            let result = value_host::run(
                &api(Ok(Some(raw.into()))),
                &s.inspector_values.cancellation,
                request,
            )
            .unwrap();
            assert!(complete(&mut s, result));
            let mut runtime =
                rune::Runtime::new(s, inspector_test_view, size, rune::Env::new(false, 1.0));
            let clipboard = rune::clipboard::memory();
            runtime.use_clipboard(&clipboard);
            runtime.frame(0.0);
            let rect = runtime
                .elements()
                .iter()
                .find(|e| e.key.as_deref() == Some("row-inspector-copy-2-4"))
                .unwrap()
                .rect;
            runtime.pointer_down(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            runtime.pointer_up(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            runtime.frame(0.0);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some("{\"complete\":true}")
            );
            assert!(runtime.state.grid.cell_is_truncated(2, 4));
            let json = inspector_row_json_resolved(
                &runtime.state.grid,
                2,
                runtime.state.inspector.as_ref(),
            )
            .unwrap();
            assert!(json.contains("\"complete\":true"));
        }
    }
}
