//! Bounded cell edit controller for the Rune migration.
//!
//! This module is deliberately view-free. The host builds a [`CellTarget`] from
//! the immutable page that opened the inspector, then runs the returned worker
//! requests on a background thread. Calls through [`CellEditorApi`] are
//! synchronous because the existing FFI is synchronous; never call the worker
//! methods from a Rune event/UI callback. FFI errors are collapsed to a stable,
//! redacted controller error and values/SQL are never logged or formatted into
//! errors.

use my_dbms_ffi::{
    CellReadInput, CellUpdateInput, ExplorerEngine, PrimaryKeyValueInput, ProfileAccessMode,
};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// The value model preserves SQL NULL as distinct from every text value,
/// including the literal string `"NULL"`.
#[derive(Clone, Eq, PartialEq)]
pub enum CellValue {
    Null,
    Text(String),
}

impl fmt::Debug for CellValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("Null"),
            Self::Text(_) => formatter.write_str("Text(<redacted>)"),
        }
    }
}

impl CellValue {
    fn update_value(&self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Text(value) => Some(value.clone()),
        }
    }
}

/// Immutable target captured from the selected page and active connection.
/// `row_identity` is only a local freshness key; database targeting always
/// uses the complete, ordered primary-key values below.
#[derive(Clone, Eq, PartialEq)]
pub struct CellTarget {
    pub session_id: String,
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub target_column: String,
    pub row_identity: String,
    pub context_generation: u64,
    pub access_mode: ProfileAccessMode,
    pub primary_key_values: Vec<PrimaryKeyValueInput>,
}

impl CellTarget {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        target_column: String,
        row_identity: String,
        context_generation: u64,
        access_mode: ProfileAccessMode,
        primary_key_values: Vec<PrimaryKeyValueInput>,
    ) -> Result<Self, CellEditorError> {
        let required = [
            session_id.as_str(),
            profile_id.as_str(),
            database.as_str(),
            table.as_str(),
            target_column.as_str(),
            row_identity.as_str(),
        ];
        if required.iter().any(|value| value.is_empty())
            || primary_key_values.is_empty()
            || primary_key_values.iter().any(|key| key.column.is_empty())
            || primary_key_values.iter().enumerate().any(|(i, key)| {
                primary_key_values[..i]
                    .iter()
                    .any(|prior| prior.column == key.column)
            })
        {
            return Err(CellEditorError::InvalidTarget);
        }
        Ok(Self {
            session_id,
            profile_id,
            database,
            table,
            target_column,
            row_identity,
            context_generation,
            access_mode,
            primary_key_values,
        })
    }

    fn update_input(&self, value: &CellValue) -> CellUpdateInput {
        CellUpdateInput {
            target_column: self.target_column.clone(),
            primary_key_values: self.primary_key_values.clone(),
            new_value: value.update_value(),
        }
    }

    fn read_input(&self) -> CellReadInput {
        CellReadInput {
            target_column: self.target_column.clone(),
            primary_key_values: self.primary_key_values.clone(),
        }
    }
}

/// Safe errors suitable for displaying to the user. Underlying FFI text is
/// intentionally discarded because it may contain a value, SQL, or endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellEditorError {
    InvalidTarget,
    ReadOnly,
    TruncatedPreview,
    IncompleteValue,
    Unchanged,
    StaleRequest,
    Cancelled,
    InvalidConfirmation,
    ApiFailure,
}

impl CellEditorError {
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidTarget => "This cell cannot be safely targeted by primary key.",
            Self::ReadOnly => "Editing is disabled for this read-only connection.",
            Self::TruncatedPreview => "Load the complete cell value before editing or saving.",
            Self::IncompleteValue => "The complete cell value has not loaded yet.",
            Self::Unchanged => "The cell value is unchanged.",
            Self::StaleRequest => "The cell changed while the request was running. Try again.",
            Self::Cancelled => "The cell operation was cancelled.",
            Self::InvalidConfirmation => {
                "This confirmation is no longer current. Nothing was written."
            }
            Self::ApiFailure => "The cell could not be saved. Refresh the table and try again.",
        }
    }
}

/// Minimal injectable boundary around the synchronous existing Rust FFI.
pub trait CellEditorApi: Send + Sync + 'static {
    fn read_cell(&self, target: &CellTarget) -> Result<Option<String>, CellEditorError>;
    fn preview_cell_update(
        &self,
        target: &CellTarget,
        input: CellUpdateInput,
    ) -> Result<String, CellEditorError>;
    /// Superseded in production by the guarded engine entry point, which
    /// performs the conflict check and write in one transaction. Retained for
    /// controller tests that exercise the old confirmation plumbing.
    #[cfg(test)]
    fn update_cell(
        &self,
        target: &CellTarget,
        input: CellUpdateInput,
    ) -> Result<(), CellEditorError>;
}

/// Production adapter. The engine still enforces read-only mode, the live
/// PRIMARY definition, target-column validity, value bounds, and its existing
/// connector-specific affected-row semantics.
pub struct FfiCellEditorApi {
    engine: Arc<ExplorerEngine>,
}

impl FfiCellEditorApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }
}

impl CellEditorApi for FfiCellEditorApi {
    fn read_cell(&self, target: &CellTarget) -> Result<Option<String>, CellEditorError> {
        self.engine
            .read_cell(
                target.session_id.clone(),
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
                target.read_input(),
            )
            .map_err(|_| CellEditorError::ApiFailure)
    }

    fn preview_cell_update(
        &self,
        target: &CellTarget,
        input: CellUpdateInput,
    ) -> Result<String, CellEditorError> {
        self.engine
            .preview_cell_update(
                target.session_id.clone(),
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
                input,
            )
            .map_err(|_| CellEditorError::ApiFailure)
    }

    #[cfg(test)]
    fn update_cell(
        &self,
        target: &CellTarget,
        input: CellUpdateInput,
    ) -> Result<(), CellEditorError> {
        self.engine
            .update_cell(
                target.session_id.clone(),
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
                input,
            )
            .map_err(|_| CellEditorError::ApiFailure)
    }
}

#[derive(Clone)]
struct CancellationGate {
    current: Arc<AtomicU64>,
}

impl CancellationGate {
    fn issue(&self) -> u64 {
        self.current.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    #[cfg(test)]
    fn invalidate(&self) {
        self.current.fetch_add(1, Ordering::AcqRel);
    }

    fn is_current(&self, generation: u64) -> bool {
        self.current.load(Ordering::Acquire) == generation
    }
}

/// Controller state for a single inspector session. `complete_value == false`
/// means the supplied grid text is only a preview and cannot become edit input.
pub struct CellEditorController {
    target: CellTarget,
    original: Option<CellValue>,
    value: CellValue,
    complete_value: bool,
    generation: u64,
    gate: CancellationGate,
    pending: Option<PendingConfirmation>,
}

struct PendingConfirmation {
    token: u64,
    value: CellValue,
    sql: String,
}

impl CellEditorController {
    pub fn new(target: CellTarget, initial: CellValue, truncated: bool) -> Self {
        let complete_value = !truncated;
        Self {
            target,
            original: complete_value.then(|| initial.clone()),
            value: initial,
            complete_value,
            generation: 0,
            gate: CancellationGate {
                current: Arc::new(AtomicU64::new(0)),
            },
            pending: None,
        }
    }

    pub fn value(&self) -> &CellValue {
        &self.value
    }

    /// Begin a targeted full-value load. Repeated requests supersede earlier
    /// reads; an FFI `None` follows existing Swift behavior and means SQL NULL.
    pub fn begin_read(&mut self) -> CellReadRequest {
        self.pending = None;
        self.generation = self.gate.issue();
        CellReadRequest {
            target: self.target.clone(),
            generation: self.generation,
            gate: self.gate.clone(),
        }
    }

    pub fn run_read(api: &dyn CellEditorApi, request: CellReadRequest) -> CellReadResult {
        let result = if request.gate.is_current(request.generation) {
            api.read_cell(&request.target)
                .map(|value| value.map_or(CellValue::Null, CellValue::Text))
        } else {
            Err(CellEditorError::Cancelled)
        };
        CellReadResult { request, result }
    }

    /// Returns false for stale, cancelled, or superseded completions.
    pub fn accept_read(&mut self, result: CellReadResult) -> Result<(), CellEditorError> {
        if !self.matches(&result.request.target, result.request.generation) {
            return Err(CellEditorError::StaleRequest);
        }
        let value = result.result?;
        self.value = value.clone();
        self.original = Some(value);
        self.complete_value = true;
        Ok(())
    }

    pub fn edit(&mut self, value: CellValue) -> Result<(), CellEditorError> {
        self.ensure_editable()?;
        if !self.complete_value {
            return Err(CellEditorError::TruncatedPreview);
        }
        self.invalidate_pending();
        self.value = value;
        Ok(())
    }

    /// Invalidate a queued read, preview, update acceptance, or confirmation
    /// when the view draft changes. The large draft itself is synchronized by
    /// the host only when the user requests a preview, not on every keystroke.
    pub fn invalidate_draft(&mut self) {
        self.invalidate_pending();
    }

    /// Preview exact engine-rendered SQL for the current, changed value.
    pub fn begin_preview(&mut self) -> Result<CellPreviewRequest, CellEditorError> {
        self.ensure_editable()?;
        if !self.complete_value {
            return Err(CellEditorError::TruncatedPreview);
        }
        let original = self
            .original
            .as_ref()
            .ok_or(CellEditorError::IncompleteValue)?;
        if *original == self.value {
            return Err(CellEditorError::Unchanged);
        }
        self.pending = None;
        self.generation = self.gate.issue();
        Ok(CellPreviewRequest {
            target: self.target.clone(),
            value: self.value.clone(),
            generation: self.generation,
            gate: self.gate.clone(),
        })
    }

    pub fn run_preview(api: &dyn CellEditorApi, request: CellPreviewRequest) -> CellPreviewResult {
        let result = if request.gate.is_current(request.generation) {
            api.preview_cell_update(&request.target, request.target.update_input(&request.value))
        } else {
            Err(CellEditorError::Cancelled)
        };
        CellPreviewResult { request, result }
    }

    /// Install a preview only if its exact value and captured target are still
    /// current. The returned SQL is suitable for the confirmation UI.
    pub fn accept_preview(
        &mut self,
        result: CellPreviewResult,
    ) -> Result<PendingCellUpdate, CellEditorError> {
        if !self.matches(&result.request.target, result.request.generation)
            || self.value != result.request.value
            || !self.complete_value
        {
            return Err(CellEditorError::StaleRequest);
        }
        let sql = result.result?;
        let pending = PendingConfirmation {
            token: result.request.generation,
            value: result.request.value,
            sql,
        };
        let public = PendingCellUpdate {
            token: pending.token,
            sql: pending.sql.clone(),
        };
        self.pending = Some(pending);
        Ok(public)
    }

    /// A confirmation token can be consumed once. It is tied to the exact
    /// pending value and target produced by `accept_preview`.
    pub fn begin_confirm(
        &mut self,
        confirmation: &PendingCellUpdate,
    ) -> Result<CellUpdateRequest, CellEditorError> {
        self.ensure_editable()?;
        let Some(pending) = self.pending.take() else {
            return Err(CellEditorError::InvalidConfirmation);
        };
        if pending.token != confirmation.token
            || pending.sql != confirmation.sql
            || pending.value != self.value
            || !self.complete_value
        {
            return Err(CellEditorError::InvalidConfirmation);
        }
        self.generation = self.gate.issue();
        Ok(CellUpdateRequest {
            #[cfg(test)]
            target: self.target.clone(),
            #[cfg(test)]
            value: pending.value,
            #[cfg(test)]
            generation: self.generation,
            #[cfg(test)]
            gate: self.gate.clone(),
        })
    }

    #[cfg(test)]
    pub fn run_confirmed_update(
        api: &dyn CellEditorApi,
        request: CellUpdateRequest,
    ) -> CellUpdateResult {
        let result = if request.gate.is_current(request.generation) {
            api.update_cell(&request.target, request.target.update_input(&request.value))
        } else {
            Err(CellEditorError::Cancelled)
        };
        CellUpdateResult { request, result }
    }

    /// Successful updates are accepted only for the still active inspector
    /// context. Connector-specific write result checks remain in the engine.
    #[cfg(test)]
    pub fn accept_update(&mut self, result: CellUpdateResult) -> Result<(), CellEditorError> {
        if !self.matches(&result.request.target, result.request.generation)
            || self.value != result.request.value
        {
            return Err(CellEditorError::StaleRequest);
        }
        result.result?;
        self.original = Some(self.value.clone());
        Ok(())
    }

    /// Context changes, Escape, or closing the inspector invalidate queued
    /// work and confirmation. An already-running synchronous FFI call cannot
    /// be interrupted; its late result is rejected.
    pub fn cancel(&mut self) {
        self.pending = None;
        self.generation = self.gate.issue();
    }

    #[cfg(test)]
    pub fn replace_context(&mut self, target: CellTarget, initial: CellValue, truncated: bool) {
        self.gate.invalidate();
        self.target = target;
        self.complete_value = !truncated;
        self.original = self.complete_value.then(|| initial.clone());
        self.value = initial;
        self.generation = self.gate.current.load(Ordering::Acquire);
        self.pending = None;
    }

    fn ensure_editable(&self) -> Result<(), CellEditorError> {
        if self.target.access_mode == ProfileAccessMode::ReadOnly {
            Err(CellEditorError::ReadOnly)
        } else {
            Ok(())
        }
    }

    fn invalidate_pending(&mut self) {
        self.pending = None;
        self.generation = self.gate.issue();
    }

    fn matches(&self, target: &CellTarget, generation: u64) -> bool {
        self.target == *target && self.generation == generation && self.gate.is_current(generation)
    }
}

pub struct CellReadRequest {
    target: CellTarget,
    generation: u64,
    gate: CancellationGate,
}

pub struct CellReadResult {
    request: CellReadRequest,
    result: Result<CellValue, CellEditorError>,
}

pub struct CellPreviewRequest {
    target: CellTarget,
    value: CellValue,
    generation: u64,
    gate: CancellationGate,
}

pub struct CellPreviewResult {
    request: CellPreviewRequest,
    result: Result<String, CellEditorError>,
}

pub struct CellUpdateRequest {
    #[cfg(test)]
    target: CellTarget,
    #[cfg(test)]
    value: CellValue,
    #[cfg(test)]
    generation: u64,
    #[cfg(test)]
    gate: CancellationGate,
}

#[cfg(test)]
pub struct CellUpdateResult {
    request: CellUpdateRequest,
    result: Result<(), CellEditorError>,
}

/// Exact SQL and opaque one-shot token shown by the host confirmation UI.
#[derive(Clone, Eq, PartialEq)]
pub struct PendingCellUpdate {
    pub token: u64,
    pub sql: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeApi {
        reads: Mutex<Vec<Result<Option<String>, CellEditorError>>>,
        previews: Mutex<Vec<Result<String, CellEditorError>>>,
        updates: Mutex<Vec<Result<(), CellEditorError>>>,
        calls: Mutex<Vec<&'static str>>,
        update_inputs: Mutex<Vec<CellUpdateInput>>,
    }

    impl CellEditorApi for FakeApi {
        fn read_cell(&self, _target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            self.calls.lock().unwrap().push("read");
            self.reads
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(Ok(Some("complete".into())))
        }

        fn preview_cell_update(
            &self,
            _target: &CellTarget,
            input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            self.calls.lock().unwrap().push("preview");
            self.update_inputs.lock().unwrap().push(input);
            self.previews.lock().unwrap().pop().unwrap_or(Ok(
                "UPDATE `db`.`items` SET `body` = 'new' WHERE `id` = '7'".into(),
            ))
        }

        fn update_cell(
            &self,
            _target: &CellTarget,
            input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            self.calls.lock().unwrap().push("update");
            self.update_inputs.lock().unwrap().push(input);
            self.updates.lock().unwrap().pop().unwrap_or(Ok(()))
        }
    }

    fn target(mode: ProfileAccessMode) -> CellTarget {
        CellTarget::new(
            "tab-1".into(),
            "profile-1".into(),
            "db".into(),
            "items".into(),
            "body".into(),
            "pk-row-id".into(),
            4,
            mode,
            vec![PrimaryKeyValueInput {
                column: "id".into(),
                value: "7".into(),
            }],
        )
        .unwrap()
    }

    fn controller(value: CellValue) -> CellEditorController {
        CellEditorController::new(target(ProfileAccessMode::ReadWrite), value, false)
    }

    #[test]
    fn null_and_literal_null_are_distinct_and_null_writes_none() {
        assert_ne!(CellValue::Null, CellValue::Text("NULL".into()));
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("before".into()));
        editor.edit(CellValue::Null).unwrap();
        let request = editor.begin_preview().unwrap();
        let preview = CellEditorController::run_preview(&api, request);
        let confirmation = editor.accept_preview(preview).unwrap();
        let update = editor.begin_confirm(&confirmation).unwrap();
        let result = CellEditorController::run_confirmed_update(&api, update);
        editor.accept_update(result).unwrap();
        assert_eq!(api.update_inputs.lock().unwrap()[1].new_value, None);
    }

    #[test]
    fn unchanged_values_never_preview_or_write() {
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("same".into()));
        assert_eq!(
            editor.begin_preview().err(),
            Some(CellEditorError::Unchanged)
        );
        assert!(api.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn readonly_context_refuses_edit_preview_and_confirmation_before_api() {
        let api = FakeApi::default();
        let mut editor = CellEditorController::new(
            target(ProfileAccessMode::ReadOnly),
            CellValue::Text("old".into()),
            false,
        );
        assert_eq!(
            editor.edit(CellValue::Text("new".into())),
            Err(CellEditorError::ReadOnly)
        );
        assert_eq!(
            editor.begin_preview().err(),
            Some(CellEditorError::ReadOnly)
        );
        assert!(api.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn truncated_grid_preview_is_never_edit_or_preview_input() {
        let api = FakeApi::default();
        let mut editor = CellEditorController::new(
            target(ProfileAccessMode::ReadWrite),
            CellValue::Text("prefix…".into()),
            true,
        );
        assert_eq!(
            editor.edit(CellValue::Text("changed".into())),
            Err(CellEditorError::TruncatedPreview)
        );
        assert_eq!(
            editor.begin_preview().err(),
            Some(CellEditorError::TruncatedPreview)
        );
        let request = editor.begin_read();
        editor
            .accept_read(CellEditorController::run_read(&api, request))
            .unwrap();
        assert_eq!(editor.value(), &CellValue::Text("complete".into()));
        assert!(editor.edit(CellValue::Text("changed".into())).is_ok());
    }

    #[test]
    fn edits_after_preview_invalidate_exact_confirmation() {
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("old".into()));
        editor.edit(CellValue::Text("new".into())).unwrap();
        let request = editor.begin_preview().unwrap();
        let confirmation = editor
            .accept_preview(CellEditorController::run_preview(&api, request))
            .unwrap();
        editor.edit(CellValue::Text("other".into())).unwrap();
        assert_eq!(
            editor.begin_confirm(&confirmation).err(),
            Some(CellEditorError::InvalidConfirmation)
        );
        assert!(!api.calls.lock().unwrap().contains(&"update"));
    }

    #[test]
    fn view_draft_change_invalidates_in_flight_preview_and_confirmation() {
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("old".into()));
        editor.edit(CellValue::Text("new".into())).unwrap();
        let request = editor.begin_preview().unwrap();
        let result = CellEditorController::run_preview(&api, request);
        editor.invalidate_draft();
        assert!(matches!(
            editor.accept_preview(result),
            Err(CellEditorError::StaleRequest)
        ));

        editor.edit(CellValue::Text("newer".into())).unwrap();
        let request = editor.begin_preview().unwrap();
        let confirmation = editor
            .accept_preview(CellEditorController::run_preview(&api, request))
            .unwrap();
        editor.invalidate_draft();
        assert_eq!(
            editor.begin_confirm(&confirmation).err(),
            Some(CellEditorError::InvalidConfirmation)
        );
    }

    #[test]
    fn preview_confirmation_is_exact_single_use_and_no_other_write_path_exists() {
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("old".into()));
        editor.edit(CellValue::Text("new".into())).unwrap();
        let request = editor.begin_preview().unwrap();
        let confirmation = editor
            .accept_preview(CellEditorController::run_preview(&api, request))
            .unwrap();
        let write = editor.begin_confirm(&confirmation).unwrap();
        assert_eq!(
            editor.begin_confirm(&confirmation).err(),
            Some(CellEditorError::InvalidConfirmation)
        );
        let result = CellEditorController::run_confirmed_update(&api, write);
        editor.accept_update(result).unwrap();
        assert_eq!(*api.calls.lock().unwrap(), ["preview", "update"]);
    }

    #[test]
    fn superseded_read_results_are_dropped_and_cancelled_queued_work_never_calls_api() {
        let api = FakeApi::default();
        let mut editor = CellEditorController::new(
            target(ProfileAccessMode::ReadWrite),
            CellValue::Text("prefix".into()),
            true,
        );
        let old = editor.begin_read();
        let latest = editor.begin_read();
        let old_result = CellEditorController::run_read(&api, old);
        assert_eq!(
            editor.accept_read(old_result),
            Err(CellEditorError::StaleRequest)
        );
        editor.cancel();
        let latest_result = CellEditorController::run_read(&api, latest);
        assert_eq!(
            editor.accept_read(latest_result),
            Err(CellEditorError::StaleRequest)
        );
        assert!(api.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn completed_but_superseded_read_result_is_rejected() {
        let api = FakeApi::default();
        let mut editor = CellEditorController::new(
            target(ProfileAccessMode::ReadWrite),
            CellValue::Text("prefix".into()),
            true,
        );
        let old_request = editor.begin_read();
        let old_result = CellEditorController::run_read(&api, old_request);
        let current_request = editor.begin_read();
        assert_eq!(
            editor.accept_read(old_result),
            Err(CellEditorError::StaleRequest)
        );
        editor
            .accept_read(CellEditorController::run_read(&api, current_request))
            .unwrap();
        assert_eq!(*api.calls.lock().unwrap(), ["read", "read"]);
    }

    #[test]
    fn read_results_preserve_null_and_error_details_are_redacted() {
        let api = FakeApi::default();
        api.reads.lock().unwrap().push(Ok(None));
        let mut editor = CellEditorController::new(
            target(ProfileAccessMode::ReadWrite),
            CellValue::Text("prefix".into()),
            true,
        );
        let request = editor.begin_read();
        editor
            .accept_read(CellEditorController::run_read(&api, request))
            .unwrap();
        assert_eq!(editor.value(), &CellValue::Null);

        api.previews
            .lock()
            .unwrap()
            .push(Err(CellEditorError::ApiFailure));
        editor
            .edit(CellValue::Text("sensitive edited value".into()))
            .unwrap();
        let request = editor.begin_preview().unwrap();
        assert!(matches!(
            editor.accept_preview(CellEditorController::run_preview(&api, request)),
            Err(CellEditorError::ApiFailure)
        ));
        assert_eq!(
            CellEditorError::ApiFailure.message(),
            "The cell could not be saved. Refresh the table and try again."
        );
        assert!(!CellEditorError::ApiFailure.message().contains("sensitive"));
    }

    #[test]
    fn changed_context_rejects_late_results_and_confirmation() {
        let api = FakeApi::default();
        let mut editor = controller(CellValue::Text("old".into()));
        editor.edit(CellValue::Text("new".into())).unwrap();
        let preview_request = editor.begin_preview().unwrap();
        let preview_result = CellEditorController::run_preview(&api, preview_request);
        let confirmation = editor.accept_preview(preview_result).unwrap();
        let request = editor.begin_confirm(&confirmation).unwrap();
        editor.replace_context(
            target(ProfileAccessMode::ReadWrite),
            CellValue::Text("different row".into()),
            false,
        );
        let result = CellEditorController::run_confirmed_update(&api, request);
        assert_eq!(
            editor.accept_update(result),
            Err(CellEditorError::StaleRequest)
        );
        assert!(!api.calls.lock().unwrap().contains(&"update"));
    }

    #[test]
    fn composite_primary_key_order_is_copied_unchanged_into_preview_and_write() {
        let api = FakeApi::default();
        let target = CellTarget::new(
            "tab-1".into(),
            "profile-1".into(),
            "db".into(),
            "items".into(),
            "body".into(),
            "composite-row".into(),
            4,
            ProfileAccessMode::ReadWrite,
            vec![
                PrimaryKeyValueInput {
                    column: "tenant_id".into(),
                    value: "42".into(),
                },
                PrimaryKeyValueInput {
                    column: "item_id".into(),
                    value: "7".into(),
                },
            ],
        )
        .unwrap();
        let mut editor = CellEditorController::new(target, CellValue::Text("old".into()), false);
        editor.edit(CellValue::Text("new".into())).unwrap();
        let request = editor.begin_preview().unwrap();
        let confirmation = editor
            .accept_preview(CellEditorController::run_preview(&api, request))
            .unwrap();
        let update = editor.begin_confirm(&confirmation).unwrap();
        let result = CellEditorController::run_confirmed_update(&api, update);
        editor.accept_update(result).unwrap();
        let inputs = api.update_inputs.lock().unwrap();
        assert_eq!(inputs[0].primary_key_values[0].column, "tenant_id");
        assert_eq!(inputs[0].primary_key_values[1].column, "item_id");
        assert_eq!(inputs[1].primary_key_values[0].value, "42");
        assert_eq!(inputs[1].primary_key_values[1].value, "7");
    }
}
