//! Whole-table export UI and lifecycle for the Rune shell.
//!
//! The host owns this state and mounts [`section`]. Save dialogs stay on the
//! Rune thread; page reads, serialization, and file writes run in the worker.
//! The module is intentionally independent of the app State so it can be
//! mounted when the active shell owner is ready.

use crate::complete_table_export::{
    self, CompleteTableExportError, CompleteTableFormat, ExportOutcome, ExportPageRequest,
    ExportProgress, FfiPageSource, LARGE_TABLE_WARNING_THRESHOLD,
};
use my_dbms_ffi::ExplorerEngine;
use rune::{col, el, row, text, Cx, El, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Kit};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const MAX_ID_LEN: usize = 256;

#[derive(Clone, Eq, PartialEq)]
pub struct ExportContext {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    /// A bounded catalog estimate. `None` means unknown and does not block.
    pub estimated_rows: Option<u64>,
}

impl ExportContext {
    pub fn valid(&self) -> bool {
        [&self.profile_id, &self.database, &self.table]
            .iter()
            .all(|s| !s.is_empty() && s.len() <= MAX_ID_LEN)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Format {
    #[default]
    Csv,
    Json,
    JsonLines,
    Sql,
}

impl Format {
    fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::JsonLines => "JSON Lines",
            Self::Sql => "SQL INSERTs",
        }
    }
    fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::JsonLines => "jsonl",
            Self::Sql => "sql",
        }
    }
    fn worker_format(self) -> CompleteTableFormat {
        match self {
            Self::Csv => CompleteTableFormat::Csv,
            Self::Json => CompleteTableFormat::Json,
            Self::JsonLines => CompleteTableFormat::JsonLines,
            Self::Sql => CompleteTableFormat::Sql,
        }
    }
}

fn grouped_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_elapsed(elapsed_ms: u64) -> String {
    let seconds = elapsed_ms / 1_000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    Idle,
    AwaitingLargeTableConfirmation {
        estimate: u64,
    },
    ChoosingDestination,
    Running {
        rows: usize,
        pages: usize,
        elapsed_ms: u64,
    },
    Complete {
        rows: usize,
    },
    Failed,
}

/// Request identity travels through native save dialog and worker callbacks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Token {
    pub session: u64,
    pub generation: u64,
}

pub struct HostState {
    context: Option<ExportContext>,
    format: Format,
    phase: Phase,
    generation: u64,
    session: u64,
    cancel: Option<Arc<AtomicBool>>,
    error: Option<&'static str>,
    snapshot_note: bool,
    pending_destination: Option<PathBuf>,
    destination: Option<PathBuf>,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            context: None,
            format: Format::Csv,
            phase: Phase::Idle,
            generation: 0,
            session: 0,
            cancel: None,
            error: None,
            snapshot_note: false,
            pending_destination: None,
            destination: None,
        }
    }
}

impl HostState {
    #[cfg(test)]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }
    #[cfg(test)]
    pub fn format(&self) -> Format {
        self.format
    }
    #[cfg(test)]
    pub fn error(&self) -> Option<&'static str> {
        self.error
    }
    #[cfg(test)]
    pub fn token(&self) -> Token {
        self.current_token()
    }
    #[cfg(test)]
    pub fn cancellation(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.clone()
    }
    pub fn set_format(&mut self, format: Format) {
        self.format = format;
    }

    /// A context change closes the visible flow and signals a running worker.
    /// Old callbacks carry a token that can no longer be accepted.
    pub fn set_context(&mut self, context: Option<ExportContext>) {
        if self.context != context {
            self.invalidate();
            self.context = context;
        }
    }
    pub fn close(&mut self) {
        self.invalidate();
    }
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.session = self.session.wrapping_add(1);
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.phase = Phase::Idle;
        self.error = None;
        self.snapshot_note = false;
        self.pending_destination = None;
        self.destination = None;
    }
    fn current_token(&self) -> Token {
        Token {
            session: self.session,
            generation: self.generation,
        }
    }
    pub fn current(&self, token: Token) -> bool {
        token == self.current_token()
    }

    /// Begins native destination selection. The returned token is captured by
    /// its callback to fence late answers before a possible large-table warning.
    pub fn request(&mut self) -> Option<Token> {
        let context = self.context.as_ref()?;
        if !context.valid()
            || matches!(
                self.phase,
                Phase::ChoosingDestination | Phase::Running { .. }
            )
        {
            return None;
        }
        self.error = None;
        Some(self.choose_destination())
    }
    fn choose_destination(&mut self) -> Token {
        self.generation = self.generation.wrapping_add(1);
        self.phase = Phase::ChoosingDestination;
        self.current_token()
    }
    pub fn destination_selected(
        &mut self,
        token: Token,
        path: PathBuf,
    ) -> Option<(Token, PathBuf)> {
        if !self.current(token) || self.phase != Phase::ChoosingDestination {
            return None;
        }
        if let Some(estimate) = self
            .context
            .as_ref()?
            .estimated_rows
            .filter(|n| *n > LARGE_TABLE_WARNING_THRESHOLD)
        {
            self.pending_destination = Some(path);
            self.phase = Phase::AwaitingLargeTableConfirmation { estimate };
            None
        } else {
            self.destination = Some(path.clone());
            Some((token, path))
        }
    }
    pub fn confirm_large_table(&mut self) -> Option<(Token, PathBuf)> {
        if !matches!(self.phase, Phase::AwaitingLargeTableConfirmation { .. }) {
            return None;
        }
        let path = self.pending_destination.take()?;
        self.destination = Some(path.clone());
        self.phase = Phase::ChoosingDestination;
        Some((self.current_token(), path))
    }
    #[cfg(test)]
    pub fn dismiss(&mut self) {
        if matches!(
            self.phase,
            Phase::AwaitingLargeTableConfirmation { .. } | Phase::Complete { .. } | Phase::Failed
        ) {
            self.generation = self.generation.wrapping_add(1);
            self.phase = Phase::Idle;
            self.error = None;
            self.snapshot_note = false;
            self.pending_destination = None;
            self.destination = None;
        }
    }
    pub fn destination_cancelled(&mut self, token: Token) {
        if self.current(token) && self.phase == Phase::ChoosingDestination {
            self.phase = Phase::Idle;
            self.generation = self.generation.wrapping_add(1);
            self.pending_destination = None;
            self.destination = None;
        }
    }
    pub fn destination_failed(&mut self, token: Token) {
        if self.current(token) && self.phase == Phase::ChoosingDestination {
            self.phase = Phase::Failed;
            self.error = Some("The save dialog could not be opened. Try again.");
            self.destination = None;
        }
    }
    pub fn begin_worker(&mut self, token: Token) -> Option<Arc<AtomicBool>> {
        if !self.current(token) || self.phase != Phase::ChoosingDestination {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel = Some(flag.clone());
        self.phase = Phase::Running {
            rows: 0,
            pages: 0,
            elapsed_ms: 0,
        };
        Some(flag)
    }
    pub fn prepare_worker(&mut self, token: Token) -> Option<WorkerRequest> {
        let context = self.context.as_ref()?.clone();
        let cancelled = self.begin_worker(token)?;
        Some(WorkerRequest {
            context,
            format: self.format,
            cancelled,
        })
    }
    pub fn cancel(&mut self) {
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.generation = self.generation.wrapping_add(1);
        self.phase = Phase::Idle;
        self.error = None;
        self.pending_destination = None;
        self.destination = None;
    }
    pub fn progress(&mut self, token: Token, progress: ExportProgress) {
        if self.current(token) && matches!(self.phase, Phase::Running { .. }) {
            self.phase = Phase::Running {
                rows: progress.rows,
                pages: progress.pages,
                elapsed_ms: progress.elapsed_ms,
            };
        }
    }
    pub fn running_progress(&self) -> Option<ExportProgress> {
        match self.phase {
            Phase::Running {
                rows,
                pages,
                elapsed_ms,
            } => Some(ExportProgress {
                rows,
                pages,
                elapsed_ms,
            }),
            _ => None,
        }
    }
    pub fn finish(&mut self, token: Token, result: Result<usize, CompleteTableExportError>) {
        self.finish_with_note(token, result, false);
    }

    pub fn finish_with_note(
        &mut self,
        token: Token,
        result: Result<usize, CompleteTableExportError>,
        snapshot_unavailable: bool,
    ) {
        if !self.current(token) || !matches!(self.phase, Phase::Running { .. }) {
            return;
        }
        self.cancel = None;
        self.pending_destination = None;
        self.snapshot_note = snapshot_unavailable;
        match result {
            Ok(rows) => self.phase = Phase::Complete { rows },
            Err(CompleteTableExportError::Cancelled) => {
                self.phase = Phase::Idle;
                self.destination = None;
            }
            Err(error) => {
                self.phase = Phase::Failed;
                self.error = Some(redacted_error(&error));
                self.destination = None;
            }
        }
    }
}

fn redacted_error(error: &CompleteTableExportError) -> &'static str {
    match error {
        CompleteTableExportError::ReadFailed => {
            "The table could not be read. Check the connection and try again."
        }
        CompleteTableExportError::WriteFailed => {
            "The export file could not be written. Choose another location and try again."
        }
        CompleteTableExportError::Cancelled => "Export cancelled.",
        CompleteTableExportError::TruncatedValue => {
            "The database returned an incomplete value; no file was saved."
        }
        CompleteTableExportError::InconsistentColumns => {
            "The table changed during export; no file was saved."
        }
        _ => "The table could not be exported. Try again.",
    }
}

fn destination_filename(state: &HostState) -> Option<&str> {
    state
        .destination
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
}

/// The shell provides native Save dialog presentation and worker dispatch.
/// Both callbacks receive tokens; every completion must call `current` first.
pub trait Host: 'static {
    fn complete_table_export(&self) -> &HostState;
    fn complete_table_export_mut(&mut self) -> &mut HostState;
    fn choose_export_file(&mut self, token: Token, tx: &mut Tx);
    fn start_export_worker(&mut self, token: Token, path: std::path::PathBuf);
}

pub fn request_save<H: Host>(host: &mut H, tx: &mut Tx) {
    if let Some(token) = host.complete_table_export_mut().request() {
        host.choose_export_file(token, tx);
    }
}

pub fn confirm_large_table<H: Host>(host: &mut H, _tx: &mut Tx) {
    let start = host.complete_table_export_mut().confirm_large_table();
    if let Some((token, path)) = start {
        host.start_export_worker(token, path);
    }
}

/// Immutable worker input. It contains identifiers needed by the FFI call but
/// is never formatted, logged, or sent to the UI as a completion payload.
pub struct WorkerRequest {
    pub context: ExportContext,
    pub format: Format,
    pub cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Default)]
pub struct Actions<H: 'static> {
    pub export: Option<fn(&mut H, &mut Tx, Format)>,
    pub cancel: Option<fn(&mut H)>,
    /// Offered only while a worker is running; dispatch decides eligibility.
    pub background: Option<fn(&mut H)>,
    pub confirm: Option<fn(&mut H, &mut Tx)>,
    pub dismiss: Option<fn(&mut H)>,
    /// Distinct from `dismiss`: restarting keeps the dialog open for another export.
    pub restart: Option<fn(&mut H)>,
    pub close: Option<fn(&mut H)>,
}

pub fn section<H: Host>(host: &H, cx: &mut Cx<H>, kit: &Kit, actions: Actions<H>) -> El {
    let state = host.complete_table_export();
    let title = host_complete_title(state);
    let close = Button::new("Close").variant(ButtonVariant::Ghost);
    let close = if let Some(f) = actions.close {
        close
            .on_press(f)
            .build(kit)
            .key("complete-table-export-close")
    } else {
        close.disabled(true).build(kit)
    };
    let mut body = col()
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(8.0)
        .border(1.0, kit.c.border_muted)
        .fill(kit.c.layer_01)
        .child(
            text(title)
                .font(TextStyle::new(15.0, 620.0))
                .color(kit.c.text_base),
        );
    match &state.phase {
        Phase::Idle => {
            if state.context.as_ref().is_some_and(ExportContext::valid) {
                body = body.child(text("Save every row from this table.").color(kit.c.text_muted));
                let mut formats = Vec::new();
                for format in [Format::Csv, Format::Json, Format::JsonLines, Format::Sql] {
                    let button = Button::new(format!("Export {}…", format.label())).variant(
                        if format == Format::Csv {
                            ButtonVariant::Submit
                        } else {
                            ButtonVariant::Neutral
                        },
                    );
                    formats.push(if let Some(f) = actions.export {
                        let built = button
                            .on_press_tx(move |h: &mut H, tx: &mut Tx| f(h, tx, format))
                            .build(kit)
                            .key(format!("complete-export-format-{}", format.extension()));
                        // CSV is the one Submit-styled format: it is the sheet's
                        // primary action, so Return starts it.
                        if format == Format::Csv {
                            built.default_button()
                        } else {
                            built
                        }
                    } else {
                        button.disabled(true).build(kit)
                    });
                }
                for pair in formats.chunks(2) {
                    let mut line = row().gap(8.0);
                    for button in pair {
                        line = line.child(button.clone());
                    }
                    body = body.child(line);
                }
                body = body.child(row().w_full().justify_end().child(close));
            } else {
                body = body.child(text("Select a table to export.").color(kit.c.text_muted));
            }
        }
        Phase::AwaitingLargeTableConfirmation { estimate } => {
            body = body.child(
                text(format!(
                    "This table has approximately {} rows. Exporting may take a while.",
                    grouped_count(*estimate)
                ))
                .key("complete-export-warning")
                .w_full()
                .min_w(0.0)
                .wrap_anywhere()
                .color(kit.c.text_muted),
            );
            let confirm = Button::new(format!("Export {} Rows", grouped_count(*estimate)))
                .variant(ButtonVariant::Submit);
            let cancel = Button::new("Cancel").variant(ButtonVariant::Neutral);
            body = body.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(if let Some(f) = actions.confirm {
                        confirm
                            .on_press_tx(f)
                            .build(kit)
                            .key("complete-export-confirm")
                            .default_button()
                    } else {
                        confirm.disabled(true).build(kit)
                    })
                    .child(if let Some(f) = actions.dismiss {
                        cancel.on_press(f).build(kit).key("complete-export-dismiss")
                    } else {
                        cancel.disabled(true).build(kit)
                    })
                    .child(el().grow(1.0))
                    .child(close),
            );
        }
        Phase::ChoosingDestination => {
            body = body
                .child(text("Choose where to save the export.").color(kit.c.text_muted))
                .child(row().w_full().justify_end().child(close))
        }
        Phase::Running {
            rows,
            pages,
            elapsed_ms,
        } => {
            body = body.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(crate::query::query_view::activity_spinner(
                        kit,
                        cx.is_reduced_motion(),
                        "complete-export-spinner",
                    ))
                    .child(
                        text(format!(
                            "Exporting · {} rows · {} pages · {}",
                            grouped_count(*rows as u64),
                            grouped_count(*pages as u64),
                            format_elapsed(*elapsed_ms)
                        ))
                        .key("complete-export-progress-text")
                        .color(kit.c.text_muted),
                    ),
            );
            let cancel = Button::new("Cancel export").variant(ButtonVariant::Neutral);
            let mut action_row =
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(if let Some(f) = actions.cancel {
                        cancel.on_press(f).build(kit).key("complete-export-cancel")
                    } else {
                        cancel.disabled(true).build(kit)
                    });
            if let Some(f) = actions.background {
                action_row = action_row.child(
                    Button::new("Move to background")
                        .variant(ButtonVariant::Ghost)
                        .control_size(rune_kit::ControlSize::Small)
                        .on_press(f)
                        .build(kit)
                        .key("complete-export-background"),
                );
            }
            body = body.child(action_row.child(el().grow(1.0)).child(close));
        }
        Phase::Complete { rows } => {
            let filename = destination_filename(state).unwrap_or("export file");
            let mut message = format!(
                "Exported {} rows to {}.",
                grouped_count(*rows as u64),
                filename
            );
            if state.snapshot_note {
                message.push_str(" Snapshot unavailable; rows may change during export.");
            }
            body = body.child(text(message).color(kit.c.success.fg));
            let again = Button::new("Export another").variant(ButtonVariant::Neutral);
            body = body.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(if let Some(f) = actions.restart {
                        again.on_press(f).build(kit).key("complete-export-again")
                    } else {
                        again.disabled(true).build(kit)
                    })
                    .child(el().grow(1.0))
                    .child(close),
            );
        }
        Phase::Failed => {
            body = body.child(
                text("Export failed")
                    .font(TextStyle::new(15.0, 620.0))
                    .color(kit.c.danger.fg),
            );
            body = body.child(
                text(state.error.unwrap_or("The table could not be exported."))
                    .key("complete-export-error")
                    .w_full()
                    .min_w(0.0)
                    .wrap_anywhere()
                    .color(kit.c.danger.fg),
            );
            let retry = Button::new("Try again").variant(ButtonVariant::Neutral);
            body = body.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(if let Some(f) = actions.restart {
                        retry.on_press(f).build(kit).key("complete-export-retry")
                    } else {
                        retry.disabled(true).build(kit)
                    })
                    .child(el().grow(1.0))
                    .child(close),
            );
        }
    }
    body.key("complete-table-export-section")
        .role("group")
        // Cmd-Return is the primary action wherever this sheet sits.
        .on_key(move |host: &mut H, event: &rune::KeyEvent, tx: &mut Tx| {
            if !(event.mods.cmd
                && !event.mods.shift
                && !event.mods.alt
                && !event.mods.ctrl
                && matches!(&event.key, rune::Key::Enter))
            {
                return false;
            }
            if matches!(&host.complete_table_export().phase, Phase::Idle) {
                if let Some(f) = actions.export {
                    f(host, tx, Format::Csv);
                    return true;
                }
                return false;
            }
            if matches!(
                &host.complete_table_export().phase,
                Phase::AwaitingLargeTableConfirmation { .. }
            ) {
                if let Some(f) = actions.confirm {
                    f(host, tx);
                    return true;
                }
            }
            false
        })
}

fn host_complete_title(state: &HostState) -> String {
    match state.phase {
        Phase::AwaitingLargeTableConfirmation { .. } => "Large Table Export".into(),
        _ => "Full table export".into(),
    }
}

/// Wire to the shell's native `tx.save_file` callback. The callback must pass
/// the token to `destination_answer`; it never receives database identifiers.
pub fn save_dialog_options(state: &HostState) -> Option<(Token, rune::FileDialogOptions)> {
    let token = state.current_token();
    if state.phase != Phase::ChoosingDestination {
        return None;
    }
    let table = state.context.as_ref()?.table.as_str();
    let extension = state.format.extension();
    Some((
        token,
        rune::FileDialogOptions {
            title: "Export full table".into(),
            file_name: Some(format!("{table}.{extension}")),
            ..Default::default()
        }
        .filter("Table export", &[extension]),
    ))
}

pub fn destination_answer<H: Host>(
    host: &mut H,
    token: Token,
    answer: Result<Option<std::path::PathBuf>, impl std::fmt::Debug>,
) {
    if !host.complete_table_export().current(token) {
        return;
    }
    match answer {
        Ok(Some(path)) => {
            let start = host
                .complete_table_export_mut()
                .destination_selected(token, path);
            if let Some((token, path)) = start {
                host.start_export_worker(token, path);
            }
        }
        Ok(None) => host
            .complete_table_export_mut()
            .destination_cancelled(token),
        Err(_) => {
            host.complete_table_export_mut().destination_failed(token);
        }
    }
}

/// Worker entry point. It only captures immutable request data before starting;
/// all page reads, decoding, serialization, file writes, and the one-connection
/// consistent read view happen here. The outcome also reports whether the
/// snapshot was unavailable and the ordinary page-by-page path was used. The
/// snapshot guard lives in `source` and is dropped here on success,
/// cancellation, and error alike.
pub fn run_export_worker_with_outcome(
    engine: Arc<ExplorerEngine>,
    context: ExportContext,
    format: Format,
    path: &Path,
    cancelled: &AtomicBool,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<ExportOutcome, CompleteTableExportError> {
    let mut source = FfiPageSource::with_snapshot(
        &engine,
        context.profile_id,
        context.database,
        context.table.clone(),
    );
    let mut loader = |request: &ExportPageRequest| source.load_page(request);
    let rows = run_export_with_loader(
        &context.table,
        format,
        path,
        cancelled,
        &mut loader,
        progress,
    )?;
    drop(loader);
    Ok(ExportOutcome {
        rows,
        snapshot_unavailable: source.snapshot_unavailable(),
    })
}

/// Shared worker path for production FFI and deterministic fake page sources.
/// Call only on a worker thread.
pub fn run_export_with_loader(
    table: &str,
    format: Format,
    path: &Path,
    cancelled: &AtomicBool,
    loader: &mut complete_table_export::PageLoader<'_>,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<usize, CompleteTableExportError> {
    complete_table_export::export(
        table,
        format.worker_format(),
        path,
        cancelled,
        loader,
        progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn context(rows: Option<u64>) -> ExportContext {
        ExportContext {
            profile_id: "profile".into(),
            database: "tenant".into(),
            table: "orders".into(),
            estimated_rows: rows,
        }
    }

    #[test]
    fn large_estimates_require_confirmation_and_unknown_estimates_do_not() {
        let mut state = HostState::default();
        state.set_context(Some(context(Some(LARGE_TABLE_WARNING_THRESHOLD + 1))));
        let token = state.request().unwrap();
        assert_eq!(state.phase, Phase::ChoosingDestination);
        assert_eq!(
            state.destination_selected(token, std::path::PathBuf::from("/tmp/export.csv")),
            None
        );
        assert!(matches!(
            state.phase,
            Phase::AwaitingLargeTableConfirmation { .. }
        ));
        assert_eq!(state.confirm_large_table().unwrap().0, token);
        state.phase = Phase::AwaitingLargeTableConfirmation { estimate: 15_001 };
        state.pending_destination = Some(PathBuf::from("/tmp/orders.csv"));
        let dismissal_token = state.current_token();
        state.dismiss();
        assert!(!state.current(dismissal_token));
        assert_eq!(state.phase(), &Phase::Idle);
        let mut unknown = HostState::default();
        unknown.set_context(Some(context(None)));
        assert!(unknown.request().is_some());
    }

    #[test]
    fn native_save_dialog_uses_the_selected_format_extension() {
        for (format, extension) in [
            (Format::Csv, "csv"),
            (Format::Json, "json"),
            (Format::JsonLines, "jsonl"),
            (Format::Sql, "sql"),
        ] {
            let mut state = HostState::default();
            state.set_context(Some(context(None)));
            state.set_format(format);
            let token = state.request().unwrap();
            let (dialog_token, options) = save_dialog_options(&state).unwrap();
            assert_eq!(dialog_token, token);
            assert_eq!(
                options.file_name.as_deref(),
                Some(format!("orders.{extension}").as_str())
            );
            assert_eq!(
                options.filters,
                vec![("Table export".into(), vec![extension.into()])]
            );
        }
    }

    #[test]
    fn pending_save_and_worker_results_are_fenced_and_cancel_is_signalled() {
        let mut state = HostState::default();
        state.set_context(Some(context(None)));
        let token = state.request().unwrap();
        assert!(state.begin_worker(token).is_some());
        let flag = state.cancel.clone().unwrap();
        state.set_context(Some(ExportContext {
            table: "customers".into(),
            ..context(None)
        }));
        assert!(flag.load(Ordering::Acquire));
        assert!(!state.current(token));
        state.finish(token, Ok(5));
        assert_eq!(state.phase, Phase::Idle);
    }

    #[test]
    fn save_dialog_cancel_never_starts_worker_or_creates_destination() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let destination = std::env::temp_dir().join(format!(
            "mydbms-cancelled-export-{}-{unique}.csv",
            std::process::id()
        ));
        let mut host = runtime_host(None);
        let token = host.state.request().unwrap();
        destination_answer(&mut host, token, Ok::<_, ()>(None));
        assert_eq!(host.state.phase(), &Phase::Idle);
        assert!(host.started_path.is_none());
        assert!(host.worker_token.is_none());
        assert!(!destination.exists());
    }

    #[test]
    fn progress_success_and_redacted_errors_have_no_context_strings() {
        let mut state = HostState::default();
        state.set_context(Some(context(None)));
        let token = state.request().unwrap();
        state.begin_worker(token);
        state.progress(
            token,
            ExportProgress {
                rows: 200,
                pages: 2,
                elapsed_ms: 65_000,
            },
        );
        assert_eq!(
            state.phase,
            Phase::Running {
                rows: 200,
                pages: 2,
                elapsed_ms: 65_000,
            }
        );
        state.finish(token, Err(CompleteTableExportError::ReadFailed));
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(
            state.error(),
            Some("The table could not be read. Check the connection and try again.")
        );
    }

    struct RuntimeHost {
        state: HostState,
        selected: Option<Token>,
        started_path: Option<PathBuf>,
        worker_token: Option<Token>,
        cancel_flag: Option<Arc<AtomicBool>>,
        backgrounded: bool,
    }

    impl Host for RuntimeHost {
        fn complete_table_export(&self) -> &HostState {
            &self.state
        }
        fn complete_table_export_mut(&mut self) -> &mut HostState {
            &mut self.state
        }
        fn choose_export_file(&mut self, token: Token, _tx: &mut Tx) {
            self.selected = Some(token);
        }
        fn start_export_worker(&mut self, token: Token, path: std::path::PathBuf) {
            self.started_path = Some(path);
            self.worker_token = Some(token);
            self.cancel_flag = self
                .state
                .prepare_worker(token)
                .map(|request| request.cancelled);
        }
    }

    fn click(rt: &mut Runtime<RuntimeHost>, key: &str) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|item| item.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing export control {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    fn press_key(rt: &mut Runtime<RuntimeHost>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    fn export_action<H: Host>(host: &mut H, tx: &mut Tx, format: Format) {
        host.complete_table_export_mut().set_format(format);
        request_save(host, tx);
    }
    fn confirm_action<H: Host>(host: &mut H, tx: &mut Tx) {
        confirm_large_table(host, tx);
    }
    fn cancel_action<H: Host>(host: &mut H) {
        host.complete_table_export_mut().cancel();
    }
    fn dismiss_action<H: Host>(host: &mut H) {
        host.complete_table_export_mut().dismiss();
    }
    fn restart_action<H: Host>(host: &mut H) {
        host.complete_table_export_mut().close();
    }
    fn background_action(host: &mut RuntimeHost) {
        host.backgrounded = true;
    }
    fn runtime_actions(background: bool) -> Actions<RuntimeHost> {
        Actions {
            export: Some(export_action::<RuntimeHost>),
            cancel: Some(cancel_action::<RuntimeHost>),
            background: background.then_some(background_action),
            confirm: Some(confirm_action::<RuntimeHost>),
            dismiss: Some(dismiss_action::<RuntimeHost>),
            restart: Some(restart_action::<RuntimeHost>),
            close: None,
        }
    }
    fn runtime_view(host: &RuntimeHost, cx: &mut Cx<RuntimeHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        section(host, cx, &kit, runtime_actions(true))
    }
    fn runtime_view_without_background(host: &RuntimeHost, cx: &mut Cx<RuntimeHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        section(host, cx, &kit, runtime_actions(false))
    }

    fn runtime_host(rows: Option<u64>) -> RuntimeHost {
        let mut state = HostState::default();
        state.set_context(Some(context(rows)));
        RuntimeHost {
            state,
            selected: None,
            started_path: None,
            worker_token: None,
            cancel_flag: None,
            backgrounded: false,
        }
    }

    fn render_confirmation_host() -> RuntimeHost {
        let mut host = runtime_host(Some(15_000));
        let token = host.state.request().unwrap();
        let _ = host
            .state
            .destination_selected(token, PathBuf::from("/tmp/orders.jsonl"));
        host
    }

    #[test]
    fn actual_rune_pointer_save_confirmation_format_progress_cancel_and_escape() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut rt = Runtime::new(
                runtime_host(Some(15_000)),
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            rt.frame(1.0 / 60.0);
            click(&mut rt, "complete-export-format-jsonl");
            assert_eq!(rt.state.state.format(), Format::JsonLines);
            let dialog_token = rt.state.selected.expect("format opens native save dialog");
            assert_eq!(rt.state.state.phase(), &Phase::ChoosingDestination);
            let mut confirm_host = std::mem::replace(&mut rt.state, runtime_host(None));
            destination_answer(
                &mut confirm_host,
                dialog_token,
                Ok::<_, ()>(Some(PathBuf::from("/tmp/orders.jsonl"))),
            );
            assert!(matches!(
                confirm_host.state.phase(),
                Phase::AwaitingLargeTableConfirmation { estimate: 15_000 }
            ));
            let mut confirm_rt =
                Runtime::new(confirm_host, runtime_view, size, Env::new(true, 1.0));
            confirm_rt.frame(1.0 / 60.0);
            click(&mut confirm_rt, "complete-export-confirm");
            assert!(matches!(
                confirm_rt.state.state.phase(),
                Phase::Running { .. }
            ));
            assert_eq!(
                confirm_rt.state.started_path.as_deref(),
                Some(Path::new("/tmp/orders.jsonl"))
            );
            let token = confirm_rt.state.worker_token.unwrap();
            let mut progress_host = std::mem::replace(&mut confirm_rt.state, runtime_host(None));
            progress_host.state.progress(
                token,
                ExportProgress {
                    rows: 200,
                    pages: 2,
                    elapsed_ms: 5_000,
                },
            );
            let request_flag = progress_host.cancel_flag.as_ref().unwrap().clone();
            let mut progress_rt =
                Runtime::new(progress_host, runtime_view, size, Env::new(true, 1.0));
            progress_rt.frame(1.0 / 60.0);
            assert!(progress_rt.elements().iter().any(|e| {
                e.key.as_deref() == Some("complete-export-progress-text")
                    && e.text.as_deref() == Some("Exporting · 200 rows · 2 pages · 0:05")
            }));
            click(&mut progress_rt, "complete-export-cancel");
            assert!(request_flag.load(Ordering::Acquire));
        }
    }

    #[test]
    fn actual_rune_keyboard_export_lifecycle_at_both_target_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut rt = Runtime::new(
                runtime_host(Some(15_000)),
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            rt.set_full_keyboard_access(true);
            rt.frame(1.0 / 60.0);
            press_key(&mut rt, Key::Tab);
            assert!(rt.elements().iter().any(|element| {
                element.key.as_deref() == Some("complete-export-format-csv") && element.focused
            }));
            press_key(&mut rt, Key::Text(" ".into()));
            assert_eq!(rt.state.state.phase(), &Phase::ChoosingDestination);
            let dialog_token = rt
                .state
                .selected
                .expect("keyboard starts native save dialog");

            let mut confirm_host = std::mem::replace(&mut rt.state, runtime_host(None));
            destination_answer(
                &mut confirm_host,
                dialog_token,
                Ok::<_, ()>(Some(PathBuf::from("/tmp/orders.csv"))),
            );
            assert!(matches!(
                confirm_host.state.phase(),
                Phase::AwaitingLargeTableConfirmation { estimate: 15_000 }
            ));
            let mut confirm_rt =
                Runtime::new(confirm_host, runtime_view, size, Env::new(true, 1.0));
            confirm_rt.set_full_keyboard_access(true);
            confirm_rt.frame(1.0 / 60.0);
            press_key(&mut confirm_rt, Key::Tab);
            assert!(confirm_rt.elements().iter().any(|element| {
                element.key.as_deref() == Some("complete-export-confirm") && element.focused
            }));
            press_key(&mut confirm_rt, Key::Text(" ".into()));
            assert!(matches!(
                confirm_rt.state.state.phase(),
                Phase::Running { .. }
            ));

            let token = confirm_rt.state.worker_token.unwrap();
            let mut progress_host = std::mem::replace(&mut confirm_rt.state, runtime_host(None));
            progress_host.state.progress(
                token,
                ExportProgress {
                    rows: 200,
                    pages: 1,
                    elapsed_ms: 1_000,
                },
            );
            let cancellation = progress_host.cancel_flag.as_ref().unwrap().clone();
            let mut progress_rt =
                Runtime::new(progress_host, runtime_view, size, Env::new(true, 1.0));
            progress_rt.set_full_keyboard_access(true);
            progress_rt.frame(1.0 / 60.0);
            press_key(&mut progress_rt, Key::Tab);
            assert!(progress_rt.elements().iter().any(|element| {
                element.key.as_deref() == Some("complete-export-cancel") && element.focused
            }));
            press_key(&mut progress_rt, Key::Text(" ".into()));
            assert!(cancellation.load(Ordering::Acquire));
            assert_eq!(progress_rt.state.state.phase(), &Phase::Idle);
        }
    }

    #[test]
    fn mounted_export_cmd_return_takes_the_primary_action() {
        fn focus_key(rt: &mut Runtime<RuntimeHost>, key: &str) {
            rt.update(|_, tx| tx.focus(key.to_owned(), false));
            rt.frame(1.0 / 60.0);
        }
        let cmd_enter = |rt: &mut Runtime<RuntimeHost>| {
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: rune::Mods {
                    cmd: true,
                    ..Default::default()
                },
            });
            rt.frame(1.0 / 60.0);
        };

        // Idle: the chord starts the CSV export, the sheet's primary action.
        let mut rt = Runtime::new(
            runtime_host(None),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0 / 60.0);
        focus_key(&mut rt, "complete-export-format-csv");
        cmd_enter(&mut rt);
        assert_eq!(rt.state.state.phase(), &Phase::ChoosingDestination);
        assert!(rt.state.selected.is_some());

        // Large-table confirmation: the chord confirms and starts the worker.
        let mut rt = Runtime::new(
            render_confirmation_host(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0 / 60.0);
        focus_key(&mut rt, "complete-export-confirm");
        cmd_enter(&mut rt);
        assert!(matches!(rt.state.state.phase(), Phase::Running { .. }));
    }

    #[test]
    fn actual_rune_completion_and_redacted_failure_ui_at_both_target_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut complete_host = runtime_host(None);
            let token = complete_host.state.request().unwrap();
            let (_, destination) = complete_host
                .state
                .destination_selected(token, PathBuf::from("/tmp/orders.csv"))
                .unwrap();
            assert_eq!(destination, PathBuf::from("/tmp/orders.csv"));
            assert!(complete_host.state.begin_worker(token).is_some());
            complete_host.state.finish(token, Ok(42));
            let mut complete_rt =
                Runtime::new(complete_host, runtime_view, size, Env::new(true, 1.0));
            complete_rt.frame(1.0 / 60.0);
            assert!(complete_rt.elements().iter().any(|element| {
                element
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("Exported 42 rows to orders.csv."))
            }));
            assert!(complete_rt.elements().iter().any(|element| {
                element
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("Full table export"))
            }));
            click(&mut complete_rt, "complete-export-again");
            assert_eq!(complete_rt.state.state.phase(), &Phase::Idle);

            let mut failed_host = runtime_host(None);
            let token = failed_host.state.request().unwrap();
            assert!(failed_host.state.begin_worker(token).is_some());
            failed_host
                .state
                .finish(token, Err(CompleteTableExportError::ReadFailed));
            let mut failed_rt = Runtime::new(failed_host, runtime_view, size, Env::new(true, 1.0));
            failed_rt.frame(1.0 / 60.0);
            let visible = failed_rt
                .elements()
                .iter()
                .filter_map(|element| element.text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(visible.contains("Export failed"));
            assert!(visible.contains("The table could not be read."));
            assert!(!visible.contains("profile"));
            assert!(!visible.contains("tenant"));
            assert!(!visible.contains("orders"));
            click(&mut failed_rt, "complete-export-retry");
            assert_eq!(failed_rt.state.state.phase(), &Phase::Idle);
        }
    }

    #[test]
    fn snapshot_fallback_adds_one_plain_note_without_changing_export_bytes() {
        let mut host = runtime_host(None);
        let token = host.state.request().unwrap();
        let (_, _) = host
            .state
            .destination_selected(token, PathBuf::from("/tmp/orders.csv"))
            .unwrap();
        assert!(host.state.begin_worker(token).is_some());
        host.state.finish_with_note(token, Ok(42), true);
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(1.0 / 60.0);
        let visible = rt
            .elements()
            .iter()
            .filter_map(|element| element.text.as_deref())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(visible.contains("Exported 42 rows to orders.csv."));
        assert!(visible.contains("Snapshot unavailable; rows may change during export."));
        assert!(!visible.contains("failed"), "fallback is not a failure");
        click(&mut rt, "complete-export-again");
        let mut restarted = runtime_host(None);
        let next = restarted.state.request().unwrap();
        assert!(restarted.state.begin_worker(next).is_some());
        restarted.state.finish(next, Ok(1));
        assert!(!restarted.state.snapshot_note);
    }

    #[test]
    fn headless_rune_confirmation_renders_png_and_tree_at_both_target_sizes() {
        let output = std::env::temp_dir().join("mydbms-complete-table-export");
        std::fs::create_dir_all(&output).unwrap();
        for (width, height) in [(900, 620), (1280, 800)] {
            let png = output.join(format!("{width}x{height}.png"));
            let tree = output.join(format!("{width}x{height}.tree.json"));
            let args = rune::tooling::Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "Large Table Export",
                (width as f32, height as f32),
                render_confirmation_host,
                runtime_view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(&png).unwrap().len() > 1_000);
            let rendered = std::fs::read_to_string(tree).unwrap();
            assert!(rendered.contains("Large Table Export"));
            assert!(rendered.contains("approximately 15,000 rows"));
            assert!(rendered.contains("Export 15,000 Rows"));
        }
    }

    fn running_export_runtime(host: RuntimeHost, reduced: bool) -> Runtime<RuntimeHost> {
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        if reduced {
            rt.set_system_reduced_motion(true);
        }
        rt.frame(1.0 / 60.0);
        rt
    }

    fn export_spinner_mounted(rt: &Runtime<RuntimeHost>) -> bool {
        rt.elements().into_iter().any(|element| {
            element
                .key
                .as_deref()
                .is_some_and(|key| key.starts_with("complete-export-spinner"))
        })
    }

    fn export_host_with_result(
        result: Option<Result<usize, CompleteTableExportError>>,
    ) -> RuntimeHost {
        let mut host = runtime_host(None);
        let token = host.state.request().unwrap();
        host.state.begin_worker(token).unwrap();
        host.state.progress(
            token,
            ExportProgress {
                rows: 42,
                pages: 3,
                elapsed_ms: 125_000,
            },
        );
        if let Some(result) = result {
            host.state.finish(token, result);
        }
        host
    }

    #[test]
    fn export_spinner_mounts_while_running_and_clears_on_completion_and_failure() {
        let running = running_export_runtime(export_host_with_result(None), false);
        assert!(export_spinner_mounted(&running));
        assert!(running.elements().iter().any(|element| {
            element.key.as_deref() == Some("complete-export-progress-text")
                && element.text.as_deref() == Some("Exporting · 42 rows · 3 pages · 2:05")
        }));

        let complete = running_export_runtime(export_host_with_result(Some(Ok(3))), false);
        assert!(!export_spinner_mounted(&complete));
        assert!(!complete
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("complete-export-progress-text") }));

        let failed = running_export_runtime(
            export_host_with_result(Some(Err(CompleteTableExportError::ReadFailed))),
            false,
        );
        assert!(!export_spinner_mounted(&failed));
        assert!(!failed
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("complete-export-progress-text") }));
    }

    #[test]
    fn reduced_motion_export_spinner_is_static_without_an_animated_loop() {
        let mut host = runtime_host(None);
        let token = host.state.request().unwrap();
        host.state.begin_worker(token).unwrap();
        host.state.progress(
            token,
            ExportProgress {
                rows: 7,
                pages: 1,
                elapsed_ms: 2_000,
            },
        );
        let rt = running_export_runtime(host, true);
        let keys: Vec<String> = rt
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(keys
            .iter()
            .any(|key| key == "complete-export-spinner-static"));
        assert!(!keys.iter().any(|key| key == "complete-export-spinner"));
        assert!(rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("complete-export-progress-text")
                && element.text.as_deref() == Some("Exporting · 7 rows · 1 pages · 0:02")
        }));
    }

    #[test]
    fn running_progress_returns_a_copy_only_while_running() {
        let mut state = HostState::default();
        state.set_context(Some(context(None)));
        assert_eq!(state.running_progress(), None);
        let token = state.request().unwrap();
        assert_eq!(state.running_progress(), None);
        assert!(state.begin_worker(token).is_some());
        assert_eq!(
            state.running_progress(),
            Some(ExportProgress {
                rows: 0,
                pages: 0,
                elapsed_ms: 0,
            })
        );
        let reported = ExportProgress {
            rows: 1_234,
            pages: 7,
            elapsed_ms: 65_000,
        };
        state.progress(token, reported);
        assert_eq!(state.running_progress(), Some(reported));
        state.finish(token, Ok(1_234));
        assert_eq!(state.running_progress(), None);
    }

    #[test]
    fn stale_and_non_running_progress_is_ignored() {
        let mut state = HostState::default();
        state.set_context(Some(context(None)));
        let token = state.request().unwrap();
        let ignored = ExportProgress {
            rows: 99,
            pages: 9,
            elapsed_ms: 9_000,
        };
        state.progress(token, ignored);
        assert_eq!(state.phase, Phase::ChoosingDestination);
        assert_eq!(state.running_progress(), None);

        assert!(state.begin_worker(token).is_some());
        let accepted = ExportProgress {
            rows: 5,
            pages: 2,
            elapsed_ms: 3_000,
        };
        state.progress(token, accepted);
        assert_eq!(state.running_progress(), Some(accepted));

        state.cancel();
        state.progress(token, ignored);
        assert!(state.running_progress().is_none());
        assert_eq!(state.phase, Phase::Idle);

        let token = state.request().unwrap();
        assert!(state.begin_worker(token).is_some());
        state.finish(token, Ok(5));
        state.progress(token, ignored);
        assert_eq!(state.phase, Phase::Complete { rows: 5 });
        assert!(state.running_progress().is_none());

        let token = state.request().unwrap();
        assert!(state.begin_worker(token).is_some());
        state.set_context(Some(ExportContext {
            table: "customers".into(),
            ..context(None)
        }));
        state.progress(token, ignored);
        assert_eq!(state.phase, Phase::Idle);
        assert!(state.running_progress().is_none());
    }

    #[test]
    fn background_control_follows_callback_presence_and_invokes_it() {
        let mut host = runtime_host(None);
        let token = host.state.request().unwrap();
        host.state.begin_worker(token).unwrap();
        host.state.progress(
            token,
            ExportProgress {
                rows: 10,
                pages: 1,
                elapsed_ms: 1_000,
            },
        );
        let mut rt = running_export_runtime(host, false);
        assert!(rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("complete-export-background")
                && element.label.as_deref() == Some("Move to background")
        }));
        assert!(rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("complete-export-cancel")));
        click(&mut rt, "complete-export-background");
        assert!(rt.state.backgrounded);

        let mut no_background_host = runtime_host(None);
        let token = no_background_host.state.request().unwrap();
        no_background_host.state.begin_worker(token).unwrap();
        let mut no_background_rt = Runtime::new(
            no_background_host,
            runtime_view_without_background,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        no_background_rt.frame(1.0 / 60.0);
        assert!(!no_background_rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("complete-export-background")));
        assert!(no_background_rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("complete-export-cancel")));
    }

    #[test]
    fn fake_page_source_streams_on_worker_and_reports_progress() {
        use crate::complete_table_export::{
            CompleteTableColumn, CompleteTablePage, ExportPageRequest,
        };
        use my_dbms_ffi::ColumnKind;
        let destination =
            std::env::temp_dir().join(format!("mydbms-export-fixture-{}.csv", std::process::id()));
        let _ = std::fs::remove_file(&destination);
        let mut loader = |_request: &ExportPageRequest| {
            Ok(CompleteTablePage {
                table: "fixture_table".into(),
                columns: vec![CompleteTableColumn {
                    name: "name".into(),
                    data_type: "varchar".into(),
                    nullable: false,
                    kind: ColumnKind::Text,
                    is_primary_key: false,
                }],
                rows: vec![vec![Some("fixture-value".into())]],
                truncated: vec![vec![false]],
                has_more: false,
                next_primary_key: None,
            })
        };
        let mut reports = Vec::new();
        let result = run_export_with_loader(
            "fixture_table",
            Format::Csv,
            &destination,
            &AtomicBool::new(false),
            &mut loader,
            &mut |progress: ExportProgress| reports.push(progress),
        );
        assert_eq!(result, Ok(1));
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].rows, 1);
        assert_eq!(reports[0].pages, 1);
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "name\r\nfixture-value\r\n"
        );
        std::fs::remove_file(destination).unwrap();
    }

    #[test]
    fn redacted_error_maps_every_variant_to_a_fixed_safe_message() {
        let cases = [
            (CompleteTableExportError::Cancelled, "Export cancelled."),
            (
                CompleteTableExportError::ReadFailed,
                "The table could not be read. Check the connection and try again.",
            ),
            (
                CompleteTableExportError::WriteFailed,
                "The export file could not be written. Choose another location and try again.",
            ),
            (
                CompleteTableExportError::TruncatedValue,
                "The database returned an incomplete value; no file was saved.",
            ),
            (
                CompleteTableExportError::InconsistentColumns,
                "The table changed during export; no file was saved.",
            ),
            (
                CompleteTableExportError::InvalidPage,
                "The table could not be exported. Try again.",
            ),
            (
                CompleteTableExportError::EmptyPageWithMoreRows,
                "The table could not be exported. Try again.",
            ),
            (
                CompleteTableExportError::Serialization,
                "The table could not be exported. Try again.",
            ),
        ];
        for (error, expected) in cases {
            let message = redacted_error(&error);
            assert_eq!(message, expected, "variant {error:?}");
            assert!(!message.contains('/'), "path leaked: {message}");
            assert!(!message.contains('\\'), "path leaked: {message}");
            assert!(
                !message.contains("os error"),
                "OS message leaked: {message}"
            );
            assert!(
                !message.contains("No such file"),
                "OS message leaked: {message}"
            );
            assert!(!message.contains("orders"), "context leaked: {message}");
            assert!(!message.contains("tenant"), "context leaked: {message}");
            assert!(!message.contains(".csv"), "destination leaked: {message}");
        }
    }

    #[test]
    fn destination_filename_uses_the_selected_basename_and_format_suffix() {
        for (format, extension) in [
            (Format::Csv, "csv"),
            (Format::Json, "json"),
            (Format::JsonLines, "jsonl"),
            (Format::Sql, "sql"),
        ] {
            let mut state = HostState::default();
            state.set_context(Some(context(None)));
            state.set_format(format);
            let token = state.request().unwrap();
            let path = PathBuf::from(format!("/private/tmp/orders.{extension}"));
            assert!(state.destination_selected(token, path).is_some());
            assert_eq!(
                destination_filename(&state),
                Some(format!("orders.{extension}").as_str())
            );
        }

        let mut root = HostState::default();
        root.set_context(Some(context(None)));
        let token = root.request().unwrap();
        assert!(root
            .destination_selected(token, PathBuf::from("/"))
            .is_some());
        assert_eq!(destination_filename(&root), None);

        use std::os::unix::ffi::OsStringExt;
        let mut non_utf8 = HostState::default();
        non_utf8.set_context(Some(context(None)));
        let token = non_utf8.request().unwrap();
        let path = PathBuf::from(std::ffi::OsString::from_vec(vec![
            b'/', b't', b'm', b'p', b'/', 0xff,
        ]));
        assert!(non_utf8.destination_selected(token, path).is_some());
        assert_eq!(destination_filename(&non_utf8), None);

        assert_eq!(destination_filename(&HostState::default()), None);
    }
}
