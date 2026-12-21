//! Persistent Rune full-value cell editor and host worker contract.
//!
//! Embed [`CellEditorModel`] in the app state and mount [`view`]. Host methods
//! only enqueue requests; FFI must run on a worker. Completion functions return
//! to the Rune thread and reject stale controller results. The modal shows a
//! single editable text view: JSON values are pretty-printed and highlighted on
//! open, while ordinary values keep their original text.

#[cfg(test)]
use super::cell_editor::CellUpdateResult;
use super::{
    cell_editor::{
        CellEditorController, CellEditorError, CellPreviewRequest, CellPreviewResult,
        CellReadRequest, CellReadResult, CellTarget, CellUpdateRequest, CellValue,
        PendingCellUpdate,
    },
    grid::GridState,
};
use my_dbms_ffi::{
    CellUpdateInput, GuardedCellWriteOutcome, PrimaryKeyValueInput, ProfileAccessMode,
};
use rune::{
    col, row, text, Color, Cx, El, LiveRegion, ScrollSpec, Span, TextEdit, TextHighlight, TextStyle,
};
#[allow(unused_imports)]
use rune_kit::syntax::{self, Highlighter, SyntaxTheme};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};
use std::cell::RefCell;
use std::rc::Rc;

/// Short enough to stay on one line in the narrowest find field.
const FIND_PLACEHOLDER: &str = "Find value";
/// The full meaning for assistive tech; too long for the field itself.
const FIND_ACCESSIBLE_LABEL: &str = "Find in this value";
/// The find input's type, shared by the view and its width regression test.
const FIND_TEXT_STYLE: TextStyle = TextStyle::new(12.0, 430.0);

/// Optional renderer for an interpreted-local preview line. Absent for
/// non-datetime cells, or when the value cannot be converted to local time.
pub type TimestampPreview = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Stable shared-element id pairing the edited grid cell with the full-value editor.
/// `None` without a captured target or under Reduce Motion, so a morph only ever
/// comes from a user open of one specific, addressable cell — never a data install.
pub fn cell_morph_key(target: Option<&CellTarget>, reduced_motion: bool) -> Option<String> {
    if reduced_motion {
        return None;
    }
    let target = target?;
    Some(format!(
        "cell-morph:{}:{}",
        target.row_identity, target.target_column
    ))
}

/// Apply the shared-element id to the arriving editor element. The critically
/// damped spring gives a plain position/radius move with no scale bounce.
pub fn with_cell_morph(el: El, target: Option<&CellTarget>, reduced_motion: bool) -> El {
    match cell_morph_key(target, reduced_motion) {
        Some(key) => el.matched(key).motion(crate::tabs_view::PANEL_SPRING),
        None => el,
    }
}

/// Apply the same id to the departing grid cell. Only the cell matching the open
/// editor gets it, so grid scrolling, filtering and page installs stay static.
#[allow(dead_code)]
pub fn with_source_cell_morph(
    el: El,
    row_identity: &str,
    column: &str,
    target: Option<&CellTarget>,
    reduced_motion: bool,
) -> El {
    if target
        .is_some_and(|target| target.row_identity == row_identity && target.target_column == column)
    {
        with_cell_morph(el, target, reduced_motion)
    } else {
        el
    }
}

/// Read-only three-way comparison shown when a guarded save detects that the
/// server value changed since this page was loaded. `None` means SQL NULL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellConflict {
    pub loaded: Option<String>,
    pub server: Option<String>,
    pub mine: Option<String>,
}

fn conflict_display(value: &Option<String>) -> String {
    value
        .as_deref()
        .map_or_else(|| "(NULL)".to_owned(), ToOwned::to_owned)
}

fn automatic_copy_payload(text: &str, incomplete: bool, is_null: bool) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;
    (!incomplete && !is_null && !text.is_empty() && text.graphemes(true).take(51).count() <= 50)
        .then(|| text.to_owned())
}

/// Advisory warning for the write-confirmation sheet. Pure, side-effect free,
/// and only ever displayed: it never blocks a save or alters access policy.
pub fn where_clause_warning(sql: &str) -> Option<&'static str> {
    const MESSAGE: &str =
        "Advisory: this UPDATE/DELETE has no WHERE clause and may affect many rows.";
    let keywords = sql_keywords(sql);
    if !matches!(
        keywords.first().map(String::as_str),
        Some("UPDATE" | "DELETE")
    ) {
        return None;
    }
    if keywords.iter().any(|keyword| keyword == "WHERE") {
        return None;
    }
    Some(MESSAGE)
}

/// Uppercase word tokens of the first statement, ignoring quoted text and
/// SQL line/block comments so words inside them cannot suppress the warning.
fn sql_keywords(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut keywords = Vec::new();
    let mut token = String::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if (byte == b'-' && bytes.get(index + 1) == Some(&b'-')) || byte == b'#' {
            index += 1;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            let quote = byte;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' && index + 1 < bytes.len() {
                    index += 2;
                } else if bytes[index] == quote {
                    if bytes.get(index + 1) == Some(&quote) {
                        index += 2;
                    } else {
                        index += 1;
                        break;
                    }
                } else {
                    index += 1;
                }
            }
            continue;
        }
        if byte.is_ascii_alphanumeric() || byte == b'_' {
            token.push((byte as char).to_ascii_uppercase());
            index += 1;
            continue;
        }
        if !token.is_empty() {
            keywords.push(std::mem::take(&mut token));
        }
        if byte == b';' {
            break;
        }
        index += 1;
    }
    if !token.is_empty() {
        keywords.push(token);
    }
    keywords
}

thread_local! {
    // Rune's `Highlighter` caches highlights by source; the derived `Vec<Span>` is
    // rebuilt on each call, so keep the last (source, theme) result as well.
    static JSON_HIGHLIGHTER: Highlighter = Highlighter::builtin();
    static JSON_SPANS: RefCell<Option<(String, SyntaxTheme, Rc<Vec<Span>>)>> = const { RefCell::new(None) };
}

fn editor_spans(source: &str, kit: &Kit) -> Vec<Span> {
    if source.len() > 16 * 1024 * 1024 || serde_json::from_str::<serde_json::Value>(source).is_err()
    {
        return Vec::new();
    }
    let theme = SyntaxTheme::from_kit(kit);
    let cached = JSON_SPANS.with(|cell| {
        let cache = cell.borrow();
        cache.as_ref().and_then(|(text, cached_theme, spans)| {
            (text == source && *cached_theme == theme).then(|| spans.clone())
        })
    });
    if let Some(spans) = cached {
        return (*spans).clone();
    }
    let highlights = JSON_HIGHLIGHTER.with(|h| h.highlight(Some("json"), source));
    let spans = theme.spans(&highlights, 0);
    JSON_SPANS.with(|cell| {
        *cell.borrow_mut() = Some((source.to_owned(), theme, Rc::new(spans.clone())));
    });
    spans
}

fn pretty_json(input: &str) -> Option<String> {
    if input.len() > 16 * 1024 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(input).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

/// The format toggle is offered only for values that genuinely parse as a JSON
/// object or array; scalars and ordinary text have no alternate view.
fn is_json_container(input: &str) -> bool {
    if input.len() > 16 * 1024 * 1024 {
        return false;
    }
    matches!(
        serde_json::from_str::<serde_json::Value>(input),
        Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_))
    )
}

/// The two views of one cell value: the exact stored text, or its formatted JSON.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellValueMode {
    Text,
    Json,
}

fn compact_json(input: &str) -> String {
    if input.len() > 16 * 1024 * 1024 {
        return input.to_owned();
    }
    serde_json::from_str::<serde_json::Value>(input)
        .ok()
        .and_then(|v| serde_json::to_string(&v).ok())
        .unwrap_or_else(|| input.to_owned())
}

/// Case-insensitive, UTF-8 safe match ranges shared by navigation and the
/// live count. Lowercasing can change a character's byte length, so each
/// lowered byte maps back to its source range.
fn find_matches(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut haystack = String::new();
    let mut source_offsets = vec![0; 1];
    for (source_start, character) in text.char_indices() {
        let source_end = source_start + character.len_utf8();
        let lowered = character.to_lowercase().to_string();
        if let Some(last) = source_offsets.last_mut() {
            *last = source_start;
        }
        haystack.push_str(&lowered);
        for _ in lowered.bytes() {
            source_offsets.push(source_start);
        }
        if let Some(last) = source_offsets.last_mut() {
            *last = source_end;
        }
    }
    let mut matches = Vec::new();
    let mut cursor = 0;
    while cursor <= haystack.len() {
        let Some(offset) = haystack[cursor..].find(&query) else {
            break;
        };
        let start = cursor + offset;
        let end = start + query.len();
        if let (Some(&source_start), Some(&source_end)) =
            (source_offsets.get(start), source_offsets.get(end))
        {
            matches.push(source_start..source_end);
        }
        cursor = start + query.len().max(1);
    }
    matches
}

/// The softer wash marks every hit; the stronger one marks the current hit.
/// Find hits sit on top of syntax colours, so they need their own opaque ink
/// instead of a translucent wash over pink/green JSON tokens.
fn find_match_colors(kit: &Kit) -> ((Color, Color), (Color, Color)) {
    (
        (kit.c.text_muted, kit.c.bg_base),
        (kit.c.text_base, kit.c.bg_base),
    )
}

fn editor_find_spans(matches: &[std::ops::Range<usize>], current: usize, kit: &Kit) -> Vec<Span> {
    let ((soft_bg, soft_fg), (strong_bg, strong_fg)) = find_match_colors(kit);
    matches
        .iter()
        .enumerate()
        .map(|(index, range)| {
            let span = Span::new(range.start, range.end)
                .bg(soft_bg, 1.0)
                .color(soft_fg);
            if index == current {
                span.bg(strong_bg, 1.5).color(strong_fg).bold()
            } else {
                span
            }
        })
        .collect()
}

/// Keyed paint-only highlights give every text-mode hit a visible background and give
/// `Tx::scroll_into_view_in` a precise target for the current one.
fn editor_find_highlights(
    matches: &[std::ops::Range<usize>],
    current: usize,
    kit: &Kit,
) -> Vec<TextHighlight> {
    let ((soft_bg, soft_fg), (strong_bg, strong_fg)) = find_match_colors(kit);
    matches
        .iter()
        .enumerate()
        .map(|(index, range)| {
            let (bg, fg) = if index == current {
                (strong_bg, strong_fg)
            } else {
                (soft_bg, soft_fg)
            };
            let mut highlight = TextHighlight::new(range.clone(), bg)
                .color(fg)
                .key(format!("cell-editor-find-match-{index}"));
            if index == current {
                highlight = highlight.ring(kit.c.border_focus, 1.0);
            }
            highlight
        })
        .collect()
}

fn reveal_current_find(model: &CellEditorModel, tx: &mut rune::Tx) -> bool {
    if model.find.text.is_empty() || model.match_count == 0 {
        return false;
    }
    tx.scroll_into_view_in(
        "cell-editor-value-scroll",
        format!("cell-editor-find-match-{}", model.find_current),
    );
    true
}

fn navigate_match(model: &mut CellEditorModel, forward: bool, tx: &mut rune::Tx) {
    let matches = find_matches(&model.editor.text, &model.find.text);
    model.match_count = matches.len();
    if matches.is_empty() {
        model.find_current = 0;
        return;
    }
    let current = model.editor.anchor.min(model.editor.focus);
    let mut index = if forward {
        matches
            .iter()
            .position(|range| range.start > current)
            .unwrap_or(0)
    } else {
        matches
            .iter()
            .rposition(|range| range.start < current)
            .unwrap_or(matches.len() - 1)
    };
    // A freshly typed query leaves the caret before the first hit, which would make
    // the first Next a no-op. Step once more when the selection hasn't moved past
    // the already-current hit so the viewport visibly advances on every press.
    if index == model.find_current && matches.len() > 1 {
        index = if forward {
            (index + 1) % matches.len()
        } else {
            (index + matches.len() - 1) % matches.len()
        };
    }
    let range = &matches[index];
    model.editor.set_selection(range.start, range.end);
    model.find_current = index;
    if reveal_current_find(model, tx) {
        model.find_reveal_seq += 1;
    }
}

/// Captures a safe immutable cell target from one displayed page. Primary-key
/// columns are emitted in their page metadata order with their exact raw text.
/// A no-primary-key row remains inspectable, but cannot be targeted for a full
/// read or write. Truncated key cells and SQL NULL keys are always rejected.
#[allow(clippy::too_many_arguments)]
pub fn target_from_grid(
    grid: &GridState,
    row: usize,
    column: usize,
    session_id: String,
    profile_id: String,
    database: String,
    table: String,
    context_generation: u64,
    access_mode: ProfileAccessMode,
) -> Result<CellTarget, CellEditorError> {
    let columns = grid.column_metadata();
    let metadata = columns.get(column).ok_or(CellEditorError::InvalidTarget)?;
    let row_identity = grid
        .row_identity_at(row)
        .ok_or(CellEditorError::InvalidTarget)?
        .to_owned();
    let mut keys = Vec::new();
    for (index, item) in columns.iter().enumerate() {
        if item.column_key == "PRI" {
            let value = grid
                .raw_cell_value(row, index)
                .filter(|_| !grid.cell_is_truncated(row, index))
                .ok_or(CellEditorError::InvalidTarget)?;
            keys.push(PrimaryKeyValueInput {
                column: item.name.clone(),
                value: value.to_owned(),
            });
        }
    }
    CellTarget::new(
        session_id,
        profile_id,
        database,
        table,
        metadata.name.clone(),
        row_identity,
        context_generation,
        access_mode,
        keys,
    )
}

/// Placeholder for the value field. SQL NULL, the empty string and an ordinary
/// draft must never read the same: the empty string is quoted, NULL is named.
fn value_placeholder(is_null: bool, empty: bool) -> &'static str {
    if is_null {
        "NULL"
    } else if empty {
        "\"\""
    } else {
        "Cell value"
    }
}

/// Build an inspectable model from the current bounded page. Invalid or absent
/// primary-key targeting does not hide the page value; it simply disables full
/// reads and writes. The captured `GridState` must represent the immutable page
/// that opened this editor and must not be reused for a later page.
#[allow(clippy::too_many_arguments)]
pub fn model_from_grid(
    grid: &GridState,
    row: usize,
    column: usize,
    session_id: String,
    profile_id: String,
    database: String,
    table: String,
    context_generation: u64,
    access_mode: ProfileAccessMode,
) -> Result<CellEditorModel, CellEditorError> {
    let columns = grid.column_metadata();
    let raw = grid.raw_cell_value(row, column);
    if column >= columns.len() || row >= grid.row_count() {
        return Err(CellEditorError::InvalidTarget);
    }
    let truncated = grid.cell_is_truncated(row, column);
    let initial = raw.map_or(CellValue::Null, |value| CellValue::Text(value.to_owned()));
    let target = target_from_grid(
        grid,
        row,
        column,
        session_id,
        profile_id,
        database,
        table,
        context_generation,
        access_mode,
    )
    .ok();
    Ok(CellEditorModel::new(
        target,
        initial,
        truncated,
        access_mode == ProfileAccessMode::ReadOnly,
    ))
}

/// Persistent state. Host retains this while the inspector is mounted; the
/// draft survives ordinary rerenders without cloning the complete value.
pub struct CellEditorModel {
    pub editor: TextEdit,
    pub find: TextEdit,
    /// Active view of the value. Only `Text` and `Json` exist.
    pub display_mode: CellValueMode,
    raw_text: String,
    pub is_null: bool,
    pub target: Option<CellTarget>,
    pub controller: Option<CellEditorController>,
    pub read_only: bool,
    pub truncated: bool,
    pub loading: bool,
    pub saving: bool,
    pub closed: bool,
    pub message: String,
    pub error: Option<String>,
    pub confirmation: Option<PendingCellUpdate>,
    /// Value observed when the cell was loaded; the guard compares against it.
    pub loaded_value: Option<String>,
    /// Present only while the user is resolving a detected write conflict.
    pub conflict: Option<CellConflict>,
    pub match_count: usize,
    /// Ordinal of the current Find hit in the case-insensitive match list.
    pub find_current: usize,
    /// Incremented only when navigation actually requests a viewport reveal.
    pub find_reveal_seq: u64,
    pub timestamp_preview: Option<TimestampPreview>,
    pending_auto_copy: Option<String>,
    has_automatically_copied: bool,
    /// True only for the placeholder mounted before value formatting completes.
    awaiting_open_value: bool,
}

/// Formatted page value installed after the editor placeholder is mounted.
/// Formatting is kept separate from mounting so a double click never blocks
/// the UI thread on JSON parsing or clipboard grapheme counting.
#[derive(Clone, Debug)]
pub struct OpenValue {
    pub is_null: bool,
    pub raw: String,
    pub formatted: String,
}

/// Runs off the UI thread once the editor placeholder is mounted.
pub fn format_open_value(raw: Option<String>) -> OpenValue {
    match raw {
        Some(raw) => {
            let formatted = pretty_json(&raw).unwrap_or_else(|| raw.clone());
            OpenValue {
                is_null: false,
                raw,
                formatted,
            }
        }
        None => OpenValue {
            is_null: true,
            raw: String::new(),
            formatted: String::new(),
        },
    }
}

/// Focus the Find field for Cmd+F. The host calls this from its global key
/// handler before the modal guard, because the editor is mounted as an overlay
/// and would otherwise never see the chord.
pub fn focus_find(model: &mut CellEditorModel) {
    model.editor.focused = false;
    model.find.focused = true;
}

/// Copy the complete cell value when the focused editor field has no selected
/// text, matching Swift's `onCopyAll`. Returns true when the clipboard was
/// written so the caller can consume Cmd+C and avoid Rune's copy of the empty
/// selection on the same key. Rune exposes field selection through
/// `TextEdit::anchor`/`focus`; `Tx::text_selection` only covers `El::selectable`
/// text, not a focused text field.
pub fn copy_all_if_unselected(model: &CellEditorModel, tx: &mut rune::Tx) -> bool {
    let focused = if model.find.focused {
        &model.find
    } else {
        &model.editor
    };
    if focused.anchor != focused.focus
        || model.truncated
        || model.loading
        || model.is_null
        || model.editor.text.is_empty()
    {
        return false;
    }
    tx.copy(&model.editor.text);
    tx.announce("Copied to clipboard.", LiveRegion::Polite);
    true
}

/// Rune delivers keys to a focused text field before the app's global handler;
/// claim the two Swift editor chords at that boundary too.
fn cell_editor_input_key<H: CellEditorHost>(
    host: &mut H,
    event: &rune::KeyEvent,
    tx: &mut rune::Tx,
) -> bool {
    // A focused text field takes its own keys, so the primary chord is handled
    // here as well as on the dialog body (for non-field controls).
    if cell_editor_primary_chord(host, event, tx) {
        return true;
    }
    if event.is_command('f') {
        focus_find(host.cell_editor_mut());
        return true;
    }
    if event.is_command('c') {
        return copy_all_if_unselected(host.cell_editor(), tx);
    }
    false
}

impl CellEditorModel {
    /// Opens a page cell. `target == None` intentionally supports safe
    /// inspection of no-PK rows while disabling full reads and writes.
    pub fn new(
        target: Option<CellTarget>,
        initial: CellValue,
        truncated: bool,
        read_only: bool,
    ) -> Self {
        let read_only = read_only
            || target
                .as_ref()
                .is_some_and(|target| target.access_mode == ProfileAccessMode::ReadOnly);
        let raw_editor_text = match &initial {
            CellValue::Null => String::new(),
            CellValue::Text(value) => value.clone(),
        };
        let loaded_value = match &initial {
            CellValue::Null => None,
            CellValue::Text(value) => Some(value.clone()),
        };
        let display_mode = if is_json_container(&raw_editor_text) {
            CellValueMode::Json
        } else {
            CellValueMode::Text
        };
        let editor_text = if display_mode == CellValueMode::Json {
            pretty_json(&raw_editor_text).unwrap_or_else(|| raw_editor_text.clone())
        } else {
            raw_editor_text.clone()
        };
        let controller = target
            .clone()
            .map(|target| CellEditorController::new(target, initial.clone(), truncated));
        let mut model = Self {
            has_automatically_copied: false,
            pending_auto_copy: automatic_copy_payload(
                &editor_text,
                truncated,
                matches!(initial, CellValue::Null),
            ),
            editor: TextEdit::new(editor_text),
            find: TextEdit::new(""),
            display_mode,
            raw_text: raw_editor_text,
            is_null: matches!(initial, CellValue::Null),
            target,
            controller,
            read_only,
            truncated,
            loading: false,
            saving: false,
            closed: false,
            message: if truncated {
                "Complete value required before editing.".into()
            } else if read_only {
                String::new()
            } else {
                "Edit the value, then preview the SQL update.".into()
            },
            error: None,
            confirmation: None,
            loaded_value,
            conflict: None,
            match_count: 0,
            find_current: 0,
            find_reveal_seq: 0,
            timestamp_preview: None,
            awaiting_open_value: false,
        };
        model.focus_primary();
        model
    }

    /// Mounts the editor immediately with no FFI call and no value formatting.
    /// The real page value is installed by `install_open_value` when the
    /// deferred formatting result arrives, or by `read_completed` for a
    /// truncated cell's full-value read.
    pub fn pending(target: Option<CellTarget>, read_only: bool) -> Self {
        let read_only = read_only
            || target
                .as_ref()
                .is_some_and(|target| target.access_mode == ProfileAccessMode::ReadOnly);
        let controller = target
            .clone()
            .map(|target| CellEditorController::new(target, CellValue::Text(String::new()), false));
        let mut model = Self {
            has_automatically_copied: false,
            pending_auto_copy: None,
            editor: TextEdit::new(""),
            find: TextEdit::new(""),
            is_null: false,
            target,
            controller,
            read_only,
            truncated: false,
            loading: true,
            saving: false,
            closed: false,
            message: "Loading cell value…".into(),
            display_mode: CellValueMode::Text,
            raw_text: String::new(),
            error: None,
            confirmation: None,
            loaded_value: None,
            conflict: None,
            match_count: 0,
            find_current: 0,
            find_reveal_seq: 0,
            timestamp_preview: None,
            awaiting_open_value: true,
        };
        model.focus_primary();
        model
    }

    /// The modal's primary field: the cell value editor.
    pub fn focus_primary(&mut self) {
        self.editor.focused = true;
    }

    pub fn is_awaiting_open_value(&self) -> bool {
        self.awaiting_open_value
    }

    /// Populates a pending placeholder with the formatted page value. Safe to
    /// call only once; a superseded open (new session) never reaches here.
    pub fn install_open_value(&mut self, value: OpenValue, truncated: bool) {
        if !self.awaiting_open_value {
            return;
        }
        self.awaiting_open_value = false;
        let OpenValue {
            is_null,
            raw,
            formatted,
        } = value;
        let initial = if is_null {
            CellValue::Null
        } else {
            CellValue::Text(raw.clone())
        };
        self.controller = self
            .target
            .clone()
            .map(|target| CellEditorController::new(target, initial, truncated));
        self.editor = TextEdit::new(formatted.clone());
        self.is_null = is_null;
        self.loaded_value = (!is_null).then_some(raw);
        self.truncated = truncated;
        self.pending_auto_copy = automatic_copy_payload(&formatted, truncated, is_null);
        self.error = None;
        self.update_match_count();
        self.loading = false;
        self.message = if truncated {
            "Complete value required before editing.".into()
        } else if self.read_only {
            String::new()
        } else {
            "Edit the value, then preview the SQL update.".into()
        };
    }

    /// Consumed only when opening or after an accepted complete-value read.
    pub fn take_automatic_copy(&mut self) -> Option<String> {
        let payload = self.pending_auto_copy.take();
        self.has_automatically_copied |= payload.is_some();
        payload
    }

    pub fn editable(&self) -> bool {
        !self.read_only && !self.truncated && self.target.is_some() && !self.loading && !self.saving
    }

    /// Only JSON objects and arrays have an alternate view; plain text never does.
    pub fn has_format_toggle(&self) -> bool {
        is_json_container(&self.raw_text)
    }

    /// Switch the view without changing the value. An untouched draft restores
    /// the exact stored bytes; an edited draft keeps its edits but drops only
    /// the formatting that the other view added.
    pub fn set_display_mode(&mut self, mode: CellValueMode) {
        if mode == self.display_mode || !self.has_format_toggle() {
            return;
        }
        let untouched = self.editor.text
            == pretty_json(&self.raw_text).unwrap_or_else(|| self.raw_text.clone());
        let text = match mode {
            CellValueMode::Text if untouched => self.raw_text.clone(),
            CellValueMode::Text => compact_json(&self.editor.text),
            CellValueMode::Json => {
                pretty_json(&self.editor.text).unwrap_or_else(|| self.editor.text.clone())
            }
        };
        self.editor.replace_text(text);
        self.display_mode = mode;
        self.update_match_count();
    }

    fn install_display_text(&mut self, raw: &str) {
        self.raw_text = raw.to_owned();
        self.display_mode = if is_json_container(raw) {
            CellValueMode::Json
        } else {
            CellValueMode::Text
        };
        let text = if self.display_mode == CellValueMode::Json {
            pretty_json(raw).unwrap_or_else(|| raw.to_owned())
        } else {
            raw.to_owned()
        };
        self.editor = TextEdit::new(text);
    }

    pub fn draft_changed(&mut self) {
        self.pending_auto_copy = None;
        self.confirmation = None;
        self.conflict = None;
        self.error = None;
        self.update_match_count();
        if let Some(controller) = self.controller.as_mut() {
            controller.invalidate_draft();
        }
    }

    /// Recompute the live find count from the current query and editor text.
    pub fn update_match_count(&mut self) {
        self.match_count = find_matches(&self.editor.text, &self.find.text).len();
        if self.match_count == 0 {
            self.find_current = 0;
        } else if self.find_current >= self.match_count {
            self.find_current = self.match_count - 1;
        }
    }

    pub fn begin_full_value_read(&mut self) -> Result<CellReadRequest, CellEditorError> {
        if self.read_only && self.target.is_none() {
            return Err(CellEditorError::InvalidTarget);
        }
        let controller = self
            .controller
            .as_mut()
            .ok_or(CellEditorError::InvalidTarget)?;
        self.pending_auto_copy = None;
        self.loading = true;
        self.error = None;
        Ok(controller.begin_read())
    }

    pub fn begin_preview(&mut self) -> Result<CellPreviewRequest, CellEditorError> {
        if !self.editable() {
            return Err(if self.read_only {
                CellEditorError::ReadOnly
            } else if self.truncated {
                CellEditorError::TruncatedPreview
            } else {
                CellEditorError::InvalidTarget
            });
        }
        let value = if self.is_null {
            CellValue::Null
        } else {
            CellValue::Text(compact_json(&self.editor.text))
        };
        let controller = self
            .controller
            .as_mut()
            .ok_or(CellEditorError::InvalidTarget)?;
        controller.edit(value)?;
        controller.begin_preview()
    }

    pub fn begin_confirm(&mut self) -> Result<CellUpdateRequest, CellEditorError> {
        if self.read_only {
            return Err(CellEditorError::ReadOnly);
        }
        let current_value = if self.is_null {
            CellValue::Null
        } else {
            CellValue::Text(compact_json(&self.editor.text))
        };
        let Some(controller) = self.controller.as_ref() else {
            return Err(CellEditorError::InvalidTarget);
        };
        if controller.value() != &current_value {
            self.draft_changed();
            return Err(CellEditorError::InvalidConfirmation);
        }
        let confirmation = self
            .confirmation
            .take()
            .ok_or(CellEditorError::InvalidConfirmation)?;
        let controller = self
            .controller
            .as_mut()
            .ok_or(CellEditorError::InvalidTarget)?;
        let request = controller.begin_confirm(&confirmation)?;
        self.saving = true;
        Ok(request)
    }

    pub fn cancel(&mut self) {
        if let Some(controller) = self.controller.as_mut() {
            controller.cancel();
        }
        self.confirmation = None;
        self.closed = true;
    }
}

/// Host callbacks enqueue these synchronous controller operations on workers.
/// Completion functions below are called on the app thread.
pub trait CellEditorHost: 'static {
    fn cell_editor(&self) -> &CellEditorModel;
    fn cell_editor_mut(&mut self) -> &mut CellEditorModel;
    fn dispatch_cell_read(&mut self, request: CellReadRequest);
    fn dispatch_cell_preview(&mut self, request: CellPreviewRequest);
    fn dispatch_cell_update(&mut self, request: CellUpdateRequest);
    /// Explicit "Overwrite" choice on the conflict sheet. Hosts without a
    /// worker keep the no-op default (used by view-only tests).
    fn dispatch_conflict_overwrite(&mut self) {}
    /// "Keep mine + reload" refreshes the table snapshot, keeping the draft.
    fn reload_cell_editor_table(&mut self) {}
    fn close_cell_editor(&mut self);
}

/// Accept a completed read on the UI thread and install its complete value.
pub fn read_completed<H: CellEditorHost>(host: &mut H, result: CellReadResult) {
    let model = host.cell_editor_mut();
    // A full-value read installs the real value; a late placeholder hydration
    // must never overwrite it.
    model.awaiting_open_value = false;
    let Some(controller) = model.controller.as_mut() else {
        return;
    };
    let accepted = match controller.accept_read(result) {
        Ok(()) => Ok(match controller.value() {
            CellValue::Null => None,
            CellValue::Text(value) => Some(value.clone()),
        }),
        Err(CellEditorError::StaleRequest | CellEditorError::Cancelled) => return,
        Err(error) => Err(error),
    };
    match accepted {
        Ok(loaded) => {
            let is_null = loaded.is_none();
            model.is_null = is_null;
            model.install_display_text(loaded.as_deref().unwrap_or(""));
            model.loaded_value = loaded;
            model.conflict = None;
            model.pending_auto_copy = if model.has_automatically_copied {
                None
            } else {
                automatic_copy_payload(&model.editor.text, false, model.is_null)
            };
            model.truncated = false;
            model.loading = false;
            model.error = None;
            model.update_match_count();
            model.message = "Complete value loaded".into();
        }
        Err(error) => {
            model.loading = false;
            set_error(model, error);
        }
    }
}

pub fn preview_completed<H: CellEditorHost>(host: &mut H, result: CellPreviewResult) {
    let model = host.cell_editor_mut();
    let Some(controller) = model.controller.as_mut() else {
        return;
    };
    match controller.accept_preview(result) {
        Ok(confirmation) => {
            model.message = "Review the SQL, then confirm the update.".into();
            model.error = None;
            model.confirmation = Some(confirmation);
        }
        Err(CellEditorError::StaleRequest | CellEditorError::Cancelled) => {}
        Err(error) => set_error(model, error),
    }
}

#[cfg(test)]
pub fn update_completed<H: CellEditorHost>(host: &mut H, result: CellUpdateResult) {
    let model = host.cell_editor_mut();
    let Some(controller) = model.controller.as_mut() else {
        return;
    };
    match controller.accept_update(result) {
        Ok(()) => {
            let column = model
                .target
                .as_ref()
                .map_or("column", |target| target.target_column.as_str());
            model.confirmation = None;
            model.saving = false;
            model.message = format!("Updated {column}.");
            model.error = None;
            model.closed = true;
        }
        Err(CellEditorError::StaleRequest | CellEditorError::Cancelled) => {}
        Err(error) => {
            model.saving = false;
            set_error(model, error)
        }
    }
}

fn set_error(model: &mut CellEditorModel, error: CellEditorError) {
    model.message = error.message().into();
    model.error = Some(error.message().into());
}

/// Immutable worker input for the optimistic-concurrency guard. The proposed
/// value is compacted exactly as `begin_confirm` compacts it, so the guard
/// compares and writes the same value the SQL preview described.
pub fn guard_input_from_model(
    model: &CellEditorModel,
) -> Option<(CellTarget, CellUpdateInput, Option<String>)> {
    let target = model.target.clone()?;
    let input = CellUpdateInput {
        target_column: target.target_column.clone(),
        primary_key_values: target.primary_key_values.clone(),
        new_value: (!model.is_null).then(|| compact_json(&model.editor.text)),
    };
    Some((target, input, model.loaded_value.clone()))
}

/// Redacted, action-specific failure of a guarded cell write. The underlying
/// `ExplorerError` is collapsed here so no SQL, identifier, endpoint,
/// credential, or server text can reach the user-facing message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardedWriteError {
    Permission,
    Connection,
    Timeout,
    Persistence,
    Other,
}

impl GuardedWriteError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Permission => {
                "Editing is blocked by this connection's access mode. Check the connection and retry."
            }
            Self::Connection => "The database connection is unavailable. Reconnect and retry.",
            Self::Timeout => {
                "The write timed out. Refresh the table to check whether it saved, then retry."
            }
            Self::Persistence => "Local application state could not be read. Retry the write.",
            Self::Other => "The cell could not be saved. Refresh the table and try again.",
        }
    }
}

/// Maps one stable engine error to its redacted write-failure copy. The match
/// is exhaustive so a new `ExplorerError` variant cannot silently fall back to
/// the misleading generic "refresh the table" text.
pub fn map_guarded_write_error(error: my_dbms_ffi::ExplorerError) -> GuardedWriteError {
    use my_dbms_ffi::ExplorerError;
    match error {
        ExplorerError::ReadOnly
        | ExplorerError::InvalidQuery
        | ExplorerError::InvalidCellUpdate
        | ExplorerError::InvalidRowDelete => GuardedWriteError::Permission,
        ExplorerError::Connection
        | ExplorerError::ProfileNotFound
        | ExplorerError::Initialization
        | ExplorerError::InvalidProfile => GuardedWriteError::Connection,
        ExplorerError::OperationTimedOut | ExplorerError::InvalidConnectionTimeout => {
            GuardedWriteError::Timeout
        }
        ExplorerError::Persistence => GuardedWriteError::Persistence,
        ExplorerError::Explorer | ExplorerError::QueryDecode | ExplorerError::RowCountMismatch => {
            GuardedWriteError::Other
        }
    }
}

/// Accept a completed guarded write on the Rune thread. Nothing is written
/// until this outcome is known, and a conflict only presents the comparison.
pub fn guarded_update_completed<H: CellEditorHost>(
    host: &mut H,
    outcome: Result<GuardedCellWriteOutcome, GuardedWriteError>,
) {
    let model = host.cell_editor_mut();
    match outcome {
        Ok(GuardedCellWriteOutcome::Written) => {
            let column = model
                .target
                .as_ref()
                .map_or("column", |target| target.target_column.as_str());
            model.confirmation = None;
            model.conflict = None;
            model.saving = false;
            model.error = None;
            model.message = format!("Updated {column}.");
            model.closed = true;
        }
        Ok(GuardedCellWriteOutcome::Conflict {
            loaded,
            server,
            mine,
        }) => {
            model.saving = false;
            model.confirmation = None;
            model.error = None;
            model.loaded_value = server.clone();
            model.conflict = Some(CellConflict {
                loaded,
                server,
                mine,
            });
            model.message =
                "This cell changed since it was loaded. Nothing was written.".to_owned();
        }
        Ok(GuardedCellWriteOutcome::GuardUnsupported) => {
            model.saving = false;
            model.confirmation = None;
            model.error = None;
            model.message =
                "Optimistic checking is unavailable for this connection; nothing was written."
                    .to_owned();
        }
        Err(error) => {
            model.saving = false;
            model.message = error.message().into();
            model.error = Some(error.message().into());
        }
    }
}

/// Install a server value into the read-only comparison resolution without
/// writing anything. The controller is kept in sync so a later preview still
/// compares against the captured original.
fn install_conflict_value(model: &mut CellEditorModel, value: &CellValue) {
    model.is_null = matches!(value, CellValue::Null);
    match value {
        CellValue::Null => model.install_display_text(""),
        CellValue::Text(value) => model.install_display_text(value),
    }
    model.loaded_value = match value {
        CellValue::Null => None,
        CellValue::Text(value) => Some(value.clone()),
    };
    if let Some(controller) = model.controller.as_mut() {
        let _ = controller.edit(value.clone());
    }
    model.update_match_count();
}

fn insert_newline(model: &mut CellEditorModel) {
    model.editor.insert("\n");
    model.draft_changed();
}

fn request_cell_preview<H: CellEditorHost>(host: &mut H) {
    let request = {
        let model = host.cell_editor_mut();
        match model.begin_preview() {
            Ok(request) => {
                model.error = None;
                model.message = "Preparing SQL preview…".into();
                Some(request)
            }
            Err(error) => {
                set_error(model, error);
                None
            }
        }
    };
    if let Some(request) = request {
        host.dispatch_cell_preview(request);
    }
}

fn request_cell_save<H: CellEditorHost>(host: &mut H) {
    let request = {
        let model = host.cell_editor_mut();
        match model.begin_confirm() {
            Ok(request) => {
                model.message = "Saving cell…".into();
                model.error = None;
                Some(request)
            }
            Err(error) => {
                set_error(model, error);
                None
            }
        }
    };
    if let Some(request) = request {
        host.dispatch_cell_update(request);
    }
}

/// Cmd-Return presses the editor's primary action: Save while a write
/// confirmation is shown, otherwise Preview update.
fn cell_editor_primary_chord<H: CellEditorHost>(
    host: &mut H,
    event: &rune::KeyEvent,
    _: &mut rune::Tx,
) -> bool {
    let chord = event.mods.cmd
        && !event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && matches!(&event.key, rune::Key::Enter);
    if !chord {
        return false;
    }
    if host.cell_editor().confirmation.is_some() {
        request_cell_save(host);
        true
    } else if host.cell_editor().editable() && host.cell_editor().conflict.is_none() {
        request_cell_preview(host);
        true
    } else {
        false
    }
}

pub fn view<H: CellEditorHost>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    let value_viewport_height = cx
        .layout_size("cell-editor-value-scroll")
        .map_or(100.0, |size| size[1])
        .max(100.0);
    let model = host.cell_editor();
    let t = &kit.c;
    let can_preview = model.editable() && model.confirmation.is_none() && model.conflict.is_none();
    let has_confirmation = model.confirmation.is_some();
    let has_conflict = model.conflict.is_some();
    let find_disabled = model.find.text.is_empty() || model.match_count == 0;
    let match_count_label = if model.find.text.is_empty() {
        String::new()
    } else if model.match_count == 1 {
        "1 match".to_owned()
    } else {
        format!("{} matches", model.match_count)
    };
    let find_matches_now = find_matches(&model.editor.text, &model.find.text);
    let copy = Button::new("Copy all")
        .variant(ButtonVariant::Neutral)
        .on_press_tx(|host: &mut H, tx: &mut rune::Tx| {
            let model = host.cell_editor();
            if !model.truncated && !model.loading && !model.is_null && !model.editor.text.is_empty()
            {
                tx.copy(&model.editor.text);
                tx.announce("Copied to clipboard.", LiveRegion::Polite);
            }
        })
        .build(kit);
    let preview = Button::new("Preview update")
        .variant(ButtonVariant::Submit)
        .disabled(!can_preview)
        .on_press(request_cell_preview::<H>)
        .build(kit);
    let preview = if can_preview && !has_confirmation {
        preview.default_button()
    } else {
        preview
    };
    let confirm = Button::new("Save")
        .variant(ButtonVariant::Submit)
        .disabled(!has_confirmation)
        .on_press(request_cell_save::<H>)
        .build(kit);
    let confirm = if has_confirmation {
        confirm.default_button()
    } else {
        confirm
    };
    let null_toggle = Button::new(if model.is_null {
        "Use text value"
    } else {
        "Set NULL"
    })
    .variant(ButtonVariant::Neutral)
    .disabled(!model.editable() || has_conflict)
    .on_press(|host: &mut H| {
        let model = host.cell_editor_mut();
        if model.editable() && model.conflict.is_none() {
            model.is_null = !model.is_null;
            model.draft_changed();
        }
    })
    .build(kit);
    let cancel = Button::new("Cancel")
        .variant(ButtonVariant::Neutral)
        .on_press(|host: &mut H| {
            {
                let model = host.cell_editor_mut();
                model.cancel();
            }
            host.close_cell_editor();
        })
        .build(kit);

    let mode_segment = model.has_format_toggle().then(|| {
        let selected = if model.display_mode == CellValueMode::Json {
            1
        } else {
            0
        };
        SegmentedControl::new(&["Text", "JSON"], Some(selected))
            .label("Value format")
            .fit()
            .on_pick(|host: &mut H, index: usize, _: &mut rune::Tx| {
                host.cell_editor_mut().set_display_mode(if index == 0 {
                    CellValueMode::Text
                } else {
                    CellValueMode::Json
                });
            })
            .build(kit)
            .key("cell-editor-mode-segmented")
    });

    let mut toolbar = row()
        .key("cell-editor-toolbar")
        .w_full()
        .h(28.0)
        .center_y()
        .gap(6.0)
        .child(
            text(
                model
                    .target
                    .as_ref()
                    .map_or("Cell value", |target| target.target_column.as_str()),
            )
            .key("cell-editor-title")
            .font(TextStyle::new(15.0, 620.0))
            .color(t.text_base)
            .max_w(110.0)
            .shrink()
            .truncate(),
        );
    if let Some(segment) = mode_segment {
        toolbar = toolbar.child(segment);
    }
    toolbar = toolbar
        .child(copy)
        .child(
            text("Find")
                .key("cell-editor-find-label")
                .font(TextStyle::new(12.0, 500.0))
                .color(t.text_muted),
        )
        .child(
            row()
                .key("cell-editor-find-field")
                .grow(1.0)
                .min_w(72.0)
                .h(28.0)
                .center_y()
                .padding(5.0)
                .radius(6.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    rune::text_input(&model.find, FIND_TEXT_STYLE)
                        .key("cell-editor-find")
                        .single_line()
                        .grow(1.0)
                        .shrink()
                        .color(t.text_base)
                        .placeholder(FIND_PLACEHOLDER, t.text_faint)
                        .label(FIND_ACCESSIBLE_LABEL)
                        .on_edit(|host: &mut H| &mut host.cell_editor_mut().find)
                        .on_input_key(cell_editor_input_key::<H>)
                        .on_input_change(|host: &mut H, tx| {
                            let model = host.cell_editor_mut();
                            model.find_current = 0;
                            model.update_match_count();
                            reveal_current_find(model, tx);
                        }),
                ),
        )
        .child(
            text(match_count_label)
                .key("cell-editor-find-match-count")
                .font(TextStyle::new(12.0, 430.0).mono())
                .color(t.text_muted)
                .w(60.0)
                .shrink(),
        )
        .child(
            Button::new("Previous")
                .control_size(ControlSize::Large)
                .variant(ButtonVariant::Neutral)
                .disabled(find_disabled)
                .on_press_tx(|host: &mut H, tx: &mut rune::Tx| {
                    navigate_match(host.cell_editor_mut(), false, tx);
                })
                .build(kit),
        )
        .child(
            Button::new("Next")
                .control_size(ControlSize::Large)
                .variant(ButtonVariant::Neutral)
                .disabled(find_disabled)
                .on_press_tx(|host: &mut H, tx: &mut rune::Tx| {
                    navigate_match(host.cell_editor_mut(), true, tx);
                })
                .build(kit),
        );
    if model.loading {
        toolbar = toolbar.child(
            text("Loading complete value…")
                .key("cell-editor-loading")
                .color(t.text_muted),
        );
    }

    let mut body = col()
        .key("cell-editor")
        .on_key(cell_editor_primary_chord::<H>)
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .padding(14.0)
        .fill(t.bg_base)
        .child(toolbar)
        .child(
            col()
                .key("cell-editor-input-frame")
                .w_full()
                .grow(1.0)
                .min_h(if has_confirmation { 60.0 } else { 100.0 })
                .padding(2.0)
                .radius(8.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    col()
                        .key("cell-editor-value-scroll")
                        .w_full()
                        .h_full()
                        .min_h(0.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            rune::text_input(
                                &model.editor,
                                TextStyle::new(13.0, 450.0).mono().lh(20.0),
                            )
                            .spans({
                                let mut spans = editor_spans(&model.editor.text, kit);
                                spans.extend(editor_find_spans(
                                    &find_matches_now,
                                    model.find_current,
                                    kit,
                                ));
                                spans
                            })
                            .text_highlights(editor_find_highlights(
                                &find_matches_now,
                                model.find_current,
                                kit,
                            ))
                            .key("cell-editor-text")
                            .w_full()
                            // A single unbroken JSON line would otherwise be clipped at the
                            // right edge with no way to reach its tail. Soft wrap only breaks
                            // at whitespace, so long tokens need wrap_anywhere.
                            .wrap_anywhere()
                            .min_h(value_viewport_height)
                            .color(t.text_base)
                            .caret(t.text_base, crate::theme::selection(kit))
                            .placeholder(
                                value_placeholder(model.is_null, model.editor.text.is_empty()),
                                t.text_faint,
                            )
                            .disabled(!model.editable() || has_conflict || model.is_null)
                            .on_edit(|host: &mut H| &mut host.cell_editor_mut().editor)
                            .on_input_key(cell_editor_input_key::<H>)
                            .on_input_change(|host: &mut H, _| {
                                host.cell_editor_mut().draft_changed();
                            })
                            .on_submit(|host: &mut H, _| {
                                insert_newline(host.cell_editor_mut());
                            }),
                        ),
                ),
        );

    if let Some(preview) = model
        .timestamp_preview
        .as_ref()
        .and_then(|render| render(&model.editor.text))
        .filter(|preview| !preview.is_empty())
    {
        body = body.child(
            text(preview)
                .key("cell-editor-timestamp-preview")
                .font(TextStyle::new(12.0, 430.0))
                .color(t.text_muted)
                .w_full(),
        );
    }

    body = body.child(
        row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(null_toggle)
            .child(rune::spacer().grow(1.0))
            .child(preview)
            .child(confirm)
            .child(cancel),
    );

    let status = model.error.as_deref().unwrap_or(&model.message).to_owned();
    if !status.is_empty() {
        body = body.child(
            text(status)
                .key("cell-editor-status")
                .font(TextStyle::new(12.0, 430.0))
                .color(if model.error.is_some() {
                    t.danger.fg
                } else {
                    t.text_muted
                })
                .w_full(),
        );
    }

    if let Some(confirmation) = &model.confirmation {
        if let Some(warning) = where_clause_warning(&confirmation.sql) {
            body = body.child(
                text(warning)
                    .key("cell-editor-where-warning")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.warning.fg)
                    .w_full(),
            );
        }
        body = body.child(
            col()
                .key("cell-editor-confirmation")
                .w_full()
                .h(140.0)
                .min_h(140.0)
                .padding(10.0)
                .radius(6.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text("SQL preview")
                                .grow(1.0)
                                .font(TextStyle::new(12.0, 600.0))
                                .color(t.text_base),
                        )
                        .child(
                            Button::new("Copy SQL")
                                .variant(ButtonVariant::Ghost)
                                .on_press_tx(|host: &mut H, tx: &mut rune::Tx| {
                                    if let Some(confirmation) = &host.cell_editor().confirmation {
                                        tx.copy(&confirmation.sql);
                                    }
                                })
                                .build(kit)
                                .key("cell-editor-copy-sql"),
                        ),
                )
                .child(
                    col()
                        .key("cell-editor-sql-scroll")
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            text(confirmation.sql.as_str())
                                .key("cell-editor-sql-text")
                                .font(TextStyle::new(11.0, 430.0).mono())
                                .color(t.text_muted)
                                .w_full()
                                .wrap()
                                .wrap_anywhere(),
                        ),
                ),
        );
    }

    if let Some(conflict) = &model.conflict {
        let mut sheet = col()
            .key("cell-editor-conflict")
            .w_full()
            .padding(10.0)
            .radius(6.0)
            .fill(t.layer_01)
            .border(1.0, t.border_muted)
            .child(
                text("The server value changed since this page was loaded. Nothing was written.")
                    .key("cell-editor-conflict-title")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.warning.fg)
                    .w_full()
                    .wrap(),
            );
        for (label, key, value) in [
            ("Loaded", "cell-editor-conflict-loaded", &conflict.loaded),
            (
                "Server now",
                "cell-editor-conflict-server",
                &conflict.server,
            ),
            ("Mine", "cell-editor-conflict-mine", &conflict.mine),
        ] {
            sheet = sheet.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(
                        text(label)
                            .font(TextStyle::new(12.0, 600.0))
                            .color(t.text_muted)
                            .w(80.0),
                    )
                    .child(
                        text(conflict_display(value))
                            .key(key)
                            .font(TextStyle::new(11.0, 430.0).mono())
                            .color(t.text_base)
                            .w_full()
                            .wrap()
                            .wrap_anywhere(),
                    ),
            );
        }
        sheet = sheet.child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    Button::new("Keep mine + reload")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|host: &mut H| {
                            {
                                let model = host.cell_editor_mut();
                                if let Some(conflict) = model.conflict.take() {
                                    model.loaded_value = conflict.server;
                                    model.message =
                                        "Kept your value. Review the updated table, then save again."
                                            .into();
                                }
                            }
                            host.reload_cell_editor_table();
                        })
                        .build(kit),
                )
                .child(
                    Button::new("Use server")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|host: &mut H| {
                            let server = host.cell_editor_mut().conflict.take().map(|conflict| {
                                conflict.server.map_or(CellValue::Null, CellValue::Text)
                            });
                            if let Some(server) = server {
                                let model = host.cell_editor_mut();
                                install_conflict_value(model, &server);
                                model.message = "Server value loaded. Nothing was written.".into();
                            }
                        })
                        .build(kit),
                )
                .child(
                    Button::new("Overwrite")
                        .variant(ButtonVariant::Submit)
                        .on_press(|host: &mut H| {
                            {
                                let model = host.cell_editor_mut();
                                model.conflict = None;
                                model.saving = true;
                                model.error = None;
                                model.message = "Saving cell…".into();
                            }
                            host.dispatch_conflict_overwrite();
                        })
                        .build(kit),
                ),
        );
        body = body.child(sheet);
    }
    with_cell_morph(body, model.target.as_ref(), cx.is_reduced_motion())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_editor::CellEditorApi;
    use my_dbms_ffi::CellUpdateInput;

    #[test]
    fn find_match_ink_has_high_contrast_on_both_fills() {
        let kit = Kit::neutral(true);
        let ((soft_bg, soft_fg), (strong_bg, strong_fg)) = find_match_colors(&kit);
        let luminance = |color: Color| {
            0.2126 * f64::from(color.r) + 0.7152 * f64::from(color.g) + 0.0722 * f64::from(color.b)
        };
        let contrast = |a: Color, b: Color| {
            let (lighter, darker) = if luminance(a) >= luminance(b) {
                (luminance(a), luminance(b))
            } else {
                (luminance(b), luminance(a))
            };
            (lighter + 0.05) / (darker + 0.05)
        };
        assert!(
            contrast(soft_bg, soft_fg) >= 4.5,
            "other find matches must be readable, got {:.2}:1",
            contrast(soft_bg, soft_fg)
        );
        assert!(
            contrast(strong_bg, strong_fg) >= 4.5,
            "the current find match must be readable, got {:.2}:1",
            contrast(strong_bg, strong_fg)
        );
    }

    #[test]
    fn loading_complete_value_has_no_manual_load_button() {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("prefix".into()),
            true,
            false,
        );
        model.loading = true;
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(!elements.iter().any(|e| e.role == "button"
            && matches!(e.label.as_deref(), Some("Load complete value" | "Loading…"))));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-loading")));
    }

    #[test]
    fn json_editor_highlights_types_and_unicode_without_changing_text_style() {
        use rune_kit::syntax::{Paint, Syntax};
        let source = r#"{"名前":"é😀", "n": 12.5, "ok": true, "x": null}"#;
        let highlights = syntax::highlight(Some("json"), source);
        for (token, kind) in [
            ("\"名前\"", Syntax::Property),
            ("\"é😀\"", Syntax::String),
            ("12.5", Syntax::Number),
            ("true", Syntax::Number),
            ("null", Syntax::Number),
        ] {
            assert!(highlights.iter().any(
                |(range, paint)| &source[range.clone()] == token && *paint == Paint::Kind(kind)
            ));
        }
        let kit = Kit::neutral(true);
        let spans = editor_spans(source, &kit);
        assert!(!spans.is_empty());
        assert!(spans
            .iter()
            .all(|span| source.is_char_boundary(span.start as usize)
                && source.is_char_boundary(span.end as usize)
                && span.color.is_some()
                && span.weight.is_none()
                && !span.mono
                && span.bg.is_none()
                && span.underline.is_none()));
        assert!(editor_spans("ordinary text", &kit).is_empty());
        assert_eq!(
            source,
            r#"{"名前":"é😀", "n": 12.5, "ok": true, "x": null}"#
        );
    }

    #[test]
    fn short_cell_value_keeps_blank_editor_area_focusable() {
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("short".into()),
            false,
            false,
        );
        let mut rt = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (700.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let viewport = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-value-scroll"))
            .unwrap()
            .rect;
        let input = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-text"))
            .unwrap()
            .rect;
        assert!(
            input[1] + input[3] >= viewport[1] + viewport[3] - 1.0,
            "short input must fill the clickable viewport: {input:?} vs {viewport:?}"
        );
        rt.pointer_down(viewport[0] + 20.0, viewport[1] + viewport[3] - 10.0);
        rt.pointer_up(viewport[0] + 20.0, viewport[1] + viewport[3] - 10.0);
        rt.paste(" appended");
        rt.frame(0.1);
        assert!(rt.state.model.editor.text.contains(" appended"));
    }

    #[test]
    fn large_cell_value_scrolls_without_painting_over_confirmation_controls() {
        let value = format!("{}\nVALUE_END", "synthetic JSON line\n".repeat(180));
        let model = CellEditorModel::new(None, CellValue::Text(value.clone()), false, true);
        let mut rt = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (700.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let find = |rt: &rune::Runtime<Host>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap()
        };
        let viewport = find(&rt, "cell-editor-value-scroll").rect;
        let before = find(&rt, "cell-editor-text");
        assert!(before.rect[3] > viewport[3] * 2.0);
        assert!(before.visible[1] + before.visible[3] <= viewport[1] + viewport[3] + 1.0);
        rt.wheel(viewport[0] + 20.0, viewport[1] + 20.0, -100000.0);
        for n in 1..12 {
            rt.frame(n as f64 / 60.0);
        }
        let after = find(&rt, "cell-editor-text");
        assert!(after.rect[1] < before.rect[1]);
        assert!(after.rect[1] + after.rect[3] <= viewport[1] + viewport[3] + 2.0);
        assert_eq!(rt.state.model.editor.text, value);
    }

    #[test]
    fn long_sql_preview_scrolls_to_end_and_copies_complete_sql() {
        for size in [(700.0, 500.0), (900.0, 620.0), (1280.0, 800.0)] {
            let sql = format!(
                "UPDATE `records` SET `body` = '{}'\n{}\nWHERE `id` = 17; -- SQL_END",
                "x".repeat(1800),
                (0..150)
                    .map(|n| format!("-- synthetic line {n}\n"))
                    .collect::<String>()
            );
            let mut model =
                CellEditorModel::new(None, CellValue::Text("draft".into()), false, true);
            model.confirmation = Some(PendingCellUpdate {
                token: 1,
                sql: sql.clone(),
            });
            let mut rt = rune::Runtime::new(
                Host { model },
                editor_test_view,
                size,
                rune::Env::new(true, 1.0),
            );
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            rt.frame(0.0);
            let find = |rt: &rune::Runtime<Host>, key: &str| {
                rt.elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .expect(key)
            };
            let scroll = find(&rt, "cell-editor-sql-scroll").rect;
            let before = find(&rt, "cell-editor-sql-text").rect;
            assert!(before[3] > scroll[3] * 2.0);
            rt.wheel(
                scroll[0] + scroll[2] / 2.0,
                scroll[1] + scroll[3] / 2.0,
                -100000.0,
            );
            for frame in 1..12 {
                rt.frame(frame as f64 / 60.0);
            }
            let after = find(&rt, "cell-editor-sql-text").rect;
            assert!(after[1] < before[1], "SQL preview must scroll");
            assert!(
                after[1] + after[3] <= scroll[1] + scroll[3] + 2.0,
                "final SQL line must be reachable: {after:?} in {scroll:?}"
            );
            let copy = find(&rt, "cell-editor-copy-sql");
            assert!(copy.visible[2] > 0.0 && copy.visible[3] > 0.0);
            rt.pointer_down(
                copy.rect[0] + copy.rect[2] / 2.0,
                copy.rect[1] + copy.rect[3] / 2.0,
            );
            rt.pointer_up(
                copy.rect[0] + copy.rect[2] / 2.0,
                copy.rect[1] + copy.rect[3] / 2.0,
            );
            rt.frame(1.0);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some(sql.as_str())
            );
            for label in ["Save", "Cancel"] {
                let button = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.role == "button" && e.label.as_deref() == Some(label))
                    .expect(label);
                assert!(button.visible[2] > 0.0 && button.visible[3] > 0.0);
                assert!(button.rect[1] + button.rect[3] <= size.1);
            }
        }
    }

    #[test]
    fn long_sql_confirmation_buttons_dispatch_or_cancel_through_runtime() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut cancel_runtime = rune::Runtime::new(
                confirmed_click_host(),
                click_test_view,
                size,
                rune::Env::new(true, 1.0),
            );
            cancel_runtime.frame(0.0);
            for label in ["Save", "Cancel"] {
                let button = cancel_runtime
                    .elements()
                    .into_iter()
                    .find(|element| {
                        element.role == "button" && element.label.as_deref() == Some(label)
                    })
                    .expect(label);
                assert!(button.visible[2] + 1.0 >= button.rect[2]);
                assert!(button.visible[3] + 1.0 >= button.rect[3]);
                assert!(button.rect[1] + button.rect[3] <= size.1 + 1.0);
            }
            click_button(&mut cancel_runtime, "Cancel");
            assert!(cancel_runtime.state.model.closed);
            assert!(cancel_runtime.state.close_requested);
            assert!(cancel_runtime.state.model.confirmation.is_none());
            assert!(cancel_runtime.state.updates.is_empty());

            let mut confirm_runtime = rune::Runtime::new(
                confirmed_click_host(),
                click_test_view,
                size,
                rune::Env::new(true, 1.0),
            );
            confirm_runtime.frame(0.0);
            let pending_token = confirm_runtime
                .state
                .model
                .confirmation
                .as_ref()
                .expect("preview confirmation")
                .token;
            assert!(pending_token > 0);
            click_button(&mut confirm_runtime, "Save");
            assert!(confirm_runtime.state.model.saving);
            assert!(confirm_runtime.state.model.confirmation.is_none());
            assert!(!confirm_runtime.state.model.closed);
            assert!(!confirm_runtime.state.close_requested);
            assert_eq!(confirm_runtime.state.updates.len(), 1);

            let result = confirm_runtime.state.updates.pop().unwrap();
            update_completed(&mut confirm_runtime.state, result);
            assert!(confirm_runtime.state.model.closed);
            assert!(!confirm_runtime.state.model.saving);
            assert!(!confirm_runtime.state.close_requested);
        }
    }

    #[test]
    fn rich_value_helpers_pretty_and_compact_preserve_text() {
        let pretty = pretty_json(r#"{"a":[1,true]}"#).unwrap();
        assert!(pretty.contains('\n'));
        assert_eq!(compact_json(&pretty), r#"{"a":[1,true]}"#);
        assert_eq!(compact_json("ordinary  text"), "ordinary  text");
        assert_eq!(pretty_json("ordinary  text"), None);
    }

    #[test]
    fn json_container_toggles_between_text_and_json_without_changing_the_value() {
        let raw = r#"{"items":[{"name":"synthetic"}],"n":2}"#;
        let mut model = CellEditorModel::new(None, CellValue::Text(raw.into()), false, true);
        assert!(model.has_format_toggle());
        assert_eq!(model.display_mode, CellValueMode::Json);
        let pretty = model.editor.text.clone();
        assert!(pretty.contains('\n'));

        model.set_display_mode(CellValueMode::Text);
        assert_eq!(model.display_mode, CellValueMode::Text);
        assert_eq!(model.editor.text, compact_json(raw));
        assert_eq!(model.raw_text, raw);

        model.set_display_mode(CellValueMode::Json);
        assert_eq!(model.editor.text, pretty);
        assert_eq!(model.raw_text, raw);

        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-mode-segmented")));
    }

    #[test]
    fn scalar_value_has_no_format_toggle() {
        let model = CellEditorModel::new(
            None,
            CellValue::Text("3384364471276985052".into()),
            false,
            false,
        );
        assert!(!model.has_format_toggle());
        assert_eq!(model.display_mode, CellValueMode::Text);
    }

    #[test]
    fn read_only_modal_has_no_status_line_but_errors_are_still_visible() {
        let model = CellEditorModel::new(None, CellValue::Text("value".into()), false, true);
        assert!(model.message.is_empty());
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-status")));

        let mut errored = CellEditorModel::new(None, CellValue::Text("value".into()), false, true);
        errored.error = Some("Read failed".into());
        let mut error_runtime = rune::Runtime::new(
            Host { model: errored },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        error_runtime.frame(0.0);
        let elements = error_runtime.elements();
        let status = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-status"))
            .expect("error status is still shown");
        assert_eq!(status.text.as_deref(), Some("Read failed"));
    }

    #[test]
    fn no_tree_paths_or_expand_controls_exist_for_nested_json() {
        let raw = r#"{"items":[{"name":"synthetic"},null],"empty":{}}"#;
        let model = CellEditorModel::new(None, CellValue::Text(raw.into()), false, true);
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        for label in ["JSON", "Text", "Expand All", "Collapse All", "▸", "▾"] {
            assert!(
                !elements
                    .iter()
                    .any(|e| e.role == "button" && e.label.as_deref() == Some(label)),
                "removed control {label:?} is still mounted"
            );
        }
        assert!(!elements.iter().any(|e| {
            e.key
                .as_deref()
                .is_some_and(|key| key.starts_with("cell-editor-json-"))
        }));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-text")));
        assert_eq!(runtime.state.model.editor.text, pretty_json(raw).unwrap());
    }

    #[test]
    fn json_opens_pretty_while_controller_keeps_original_value() {
        let raw = r#"{"x":[1]}"#;
        let model = CellEditorModel::new(None, CellValue::Text(raw.into()), false, true);
        assert!(model.editor.text.contains('\n'));
        assert_eq!(model.editor.text, pretty_json(raw).unwrap());
    }

    #[test]
    fn no_json_tree_controls_exist_for_any_value() {
        for raw in [
            "3384364471276985052",
            "null",
            "\"text\"",
            "{invalid",
            r#"{"a":1}"#,
            "[1,2]",
        ] {
            let model = CellEditorModel::new(None, CellValue::Text(raw.into()), false, true);
            let mut runtime = rune::Runtime::new(
                Host { model },
                editor_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(!elements.iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("cell-editor-json-"))
            }));
            assert!(!elements.iter().any(|e| {
                e.role == "button"
                    && e.label.as_deref().is_some_and(|label| {
                        matches!(label, "JSON" | "Text" | "Expand All" | "Collapse All")
                    })
            }));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("cell-editor-text")));
            let expected = pretty_json(raw).unwrap_or_else(|| raw.to_owned());
            assert_eq!(runtime.state.model.editor.text, expected);
        }
    }

    #[test]
    fn plain_number_keeps_the_minimal_toolbar() {
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("3384364471276985052".into()),
            false,
            false,
        );
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let buttons: Vec<&str> = elements
            .iter()
            .filter(|e| e.role == "button")
            .filter_map(|e| e.label.as_deref())
            .collect();
        assert!(buttons.contains(&"Copy all"));
        for removed in ["JSON", "Text", "Expand All", "Collapse All"] {
            assert!(
                !buttons.contains(&removed),
                "removed control {removed} is still mounted"
            );
        }
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-text")));
    }

    #[test]
    fn structured_json_renders_one_formatted_highlighted_text_view() {
        let raw = r#"{"name":"value","items":[1,2]}"#;
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(raw.into()),
            false,
            false,
        );
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let toolbar: Vec<&str> = elements
            .iter()
            .filter(|e| e.role == "button")
            .take(1)
            .filter_map(|e| e.label.as_deref())
            .collect();
        assert_eq!(toolbar, ["Copy all"]);
        for removed in ["JSON", "Text", "Expand All", "Collapse All"] {
            assert!(
                !elements
                    .iter()
                    .any(|e| e.role == "button" && e.label.as_deref() == Some(removed)),
                "removed control {removed} is still mounted"
            );
        }
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-text")));
        assert_eq!(runtime.state.model.editor.text, pretty_json(raw).unwrap());
        assert!(
            editor_spans(&runtime.state.model.editor.text, &Kit::neutral(true))
                .iter()
                .any(|span| span.color.is_some())
        );
    }

    #[test]
    fn long_single_line_json_wraps_and_keeps_every_control_working() {
        use rune::{Key, KeyEvent};

        let raw = format!(r#"{{"payload":"{}"}}"#, "synthetic".repeat(130));
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(raw.clone()),
            false,
            false,
        );
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (700.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let element = |rt: &rune::Runtime<Host>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|item| item.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("element {key} is mounted"))
        };
        let button = |rt: &rune::Runtime<Host>, label: &str| {
            rt.elements()
                .into_iter()
                .find(|item| item.role == "button" && item.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("button {label} is mounted"))
        };
        let find_keys = [
            "cell-editor-find",
            "cell-editor-find-label",
            "cell-editor-find-match-count",
        ];
        assert_eq!(
            button(&runtime, "Copy all").label.as_deref(),
            Some("Copy all")
        );
        for removed in ["JSON", "Text", "Expand All", "Collapse All"] {
            assert!(
                !runtime
                    .elements()
                    .iter()
                    .any(|e| { e.role == "button" && e.label.as_deref() == Some(removed) }),
                "removed control {removed} is still mounted"
            );
        }
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        for key in find_keys {
            let _ = element(&runtime, key);
        }
        assert!(!editor_spans(&runtime.state.model.editor.text, &Kit::neutral(true)).is_empty());

        let viewport = element(&runtime, "cell-editor-value-scroll").rect;
        let input = element(&runtime, "cell-editor-text");
        assert!(
            input.rect[2] <= viewport[2] + 1.0,
            "wrapped value must fit the viewport width: {:?} in {:?}",
            input.rect,
            viewport
        );
        assert!(
            input.rect[3] > 20.0 * 6.0,
            "one long unbroken line must wrap into many lines: {:?}",
            input.rect
        );
        runtime.wheel(viewport[0] + 20.0, viewport[1] + 20.0, -100000.0);
        for frame in 1..12 {
            runtime.frame(frame as f64 / 60.0);
        }
        let input = element(&runtime, "cell-editor-text");
        assert!(
            input.rect[1] + input.rect[3] <= viewport[1] + viewport[3] + 2.0,
            "end of the long value must be scrolled into view: {:?} in {:?}",
            input.rect,
            viewport
        );
        let text_len = runtime.state.model.editor.text.len();
        runtime.update(|host, _| {
            host.model.editor.focused = true;
            host.model.editor.set_caret(text_len);
        });
        runtime.frame(1.0 / 60.0);
        let caret = element(&runtime, "cell-editor-text")
            .caret
            .expect("caret at the end of the wrapped value");
        assert!(
            caret[1] >= viewport[1] - 1.0 && caret[1] + caret[3] <= viewport[1] + viewport[3] + 1.0,
            "caret at the value end must be on screen: {caret:?} in {viewport:?}"
        );
        runtime.pointer_down(caret[0] + caret[2] / 2.0, caret[1] + caret[3] / 2.0);
        runtime.pointer_up(caret[0] + caret[2] / 2.0, caret[1] + caret[3] / 2.0);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.model.editor.focus, text_len);

        let find = element(&runtime, "cell-editor-find");
        runtime.pointer_down(find.rect[0] + 5.0, find.rect[1] + 5.0);
        runtime.pointer_up(find.rect[0] + 5.0, find.rect[1] + 5.0);
        for character in "synthetic".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(1.0 / 60.0);
        click_host_button(&mut runtime, "Next");
        assert_eq!(runtime.state.model.editor.selected(), "synthetic");

        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        click_host_button(&mut runtime, "Copy all");
        runtime.frame(1.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(runtime.state.model.editor.text.as_str())
        );

        assert!(button(&runtime, "Preview update").focusable);
        assert!(!button(&runtime, "Save").focusable);
        runtime.update(|host, _| {
            host.model.editor.insert(" ");
            host.model.draft_changed();
        });
        runtime.frame(1.0 / 60.0);
        click_host_button(&mut runtime, "Preview update");
        assert_eq!(runtime.state.model.message, "Preparing SQL preview…");
    }

    #[test]
    fn oversized_or_invalid_json_is_never_rewritten() {
        assert!(pretty_json(&"{".repeat(16 * 1024 * 1024 + 1)).is_none());
        assert_eq!(compact_json("{invalid"), "{invalid");
    }

    #[test]
    fn find_navigation_selects_case_insensitive_utf8_byte_ranges() {
        let mut model = CellEditorModel::new(None, CellValue::Text("éCHO!".into()), false, true);
        model.find.replace_text("cho");
        navigate_match(&mut model, true, &mut rune::Tx::default());
        assert_eq!(model.editor.selected(), "CHO");
    }

    #[test]
    fn find_previous_advances_and_wraps_across_selected_matches() {
        let mut model =
            CellEditorModel::new(None, CellValue::Text("one one one".into()), false, true);
        model.find.replace_text("one");
        model.editor.set_selection(8, 11);
        navigate_match(&mut model, false, &mut rune::Tx::default());
        assert_eq!(model.editor.anchor, 4);
        navigate_match(&mut model, false, &mut rune::Tx::default());
        assert_eq!(model.editor.anchor, 0);
        navigate_match(&mut model, false, &mut rune::Tx::default());
        assert_eq!(model.editor.anchor, 8);
        navigate_match(&mut model, true, &mut rune::Tx::default());
        assert_eq!(model.editor.anchor, 0);
    }

    #[test]
    fn find_match_count_tracks_current_query_including_zero() {
        let mut model =
            CellEditorModel::new(None, CellValue::Text("one ONE one".into()), false, true);
        model.update_match_count();
        assert_eq!(model.match_count, 0);

        model.find.replace_text("one");
        model.update_match_count();
        assert_eq!(model.match_count, 3);

        model.find.replace_text("ONE");
        model.update_match_count();
        assert_eq!(model.match_count, 3, "find stays case-insensitive");

        model.find.replace_text("missing");
        model.update_match_count();
        assert_eq!(model.match_count, 0);

        model.find.replace_text("");
        model.update_match_count();
        assert_eq!(model.match_count, 0);

        model.find.replace_text("one");
        navigate_match(&mut model, true, &mut rune::Tx::default());
        assert_eq!(model.match_count, 3, "navigation keeps the count fresh");
    }

    const THREE_HITS_JSON: &str =
        r#"{"a":"candidate one","b":"candidate two","c":"candidate three"}"#;

    #[test]
    fn find_navigation_moves_current_with_reveal_in_single_view() {
        let mut model =
            CellEditorModel::new(None, CellValue::Text(THREE_HITS_JSON.into()), false, true);
        model.find.replace_text("candidate");
        model.update_match_count();
        assert_eq!(model.match_count, 3);

        let mut tx = rune::Tx::default();
        for expected_current in [1, 2, 0] {
            let before = model.find_reveal_seq;
            navigate_match(&mut model, true, &mut tx);
            assert_eq!(model.find_current, expected_current);
            assert_eq!(model.editor.selected(), "candidate");
            assert_eq!(
                model.find_reveal_seq,
                before + 1,
                "each Next requests a reveal"
            );
        }
        navigate_match(&mut model, false, &mut tx);
        assert_eq!(model.find_current, 2, "Previous wraps to the last hit");
        assert_eq!(model.find_reveal_seq, 4);
    }

    #[test]
    fn pretty_json_find_spans_cover_every_text_match() {
        let source = pretty_json(THREE_HITS_JSON).unwrap();
        let matches = find_matches(&source, "candidate");
        assert_eq!(matches.len(), 3);
        let kit = Kit::neutral(true);
        let spans = editor_find_spans(&matches, 1, &kit);
        assert_eq!(spans.len(), 3);
        assert!(spans.iter().all(|span| span.bg.is_some()));
        assert_eq!(spans[0].bg, spans[2].bg);
        assert_ne!(spans[1].bg, spans[0].bg);
        assert_eq!(editor_find_highlights(&matches, 1, &kit).len(), 3);
    }

    #[test]
    fn find_spans_mark_every_match_and_style_the_current_one_distinctly() {
        let kit = Kit::neutral(true);
        let text = "candidate one candidate two CANDIDATE three";
        let matches = find_matches(text, "candidate");
        assert_eq!(matches.len(), 3, "find stays case-insensitive");

        let spans = editor_find_spans(&matches, 1, &kit);
        assert_eq!(spans.len(), matches.len());
        assert!(spans.iter().all(|span| span.bg.is_some()));
        let ((soft_bg, soft_fg), (strong_bg, strong_fg)) = find_match_colors(&kit);
        assert_eq!(spans[0].bg, Some(soft_bg));
        assert_eq!(spans[2].bg, Some(soft_bg));
        assert_eq!(spans[1].bg, Some(strong_bg));
        assert_eq!(spans[0].color, Some(soft_fg));
        assert_eq!(spans[1].color, Some(strong_fg));
        assert!(spans[1].weight.is_some(), "the current hit is emphasised");

        let highlights = editor_find_highlights(&matches, 1, &kit);
        assert_eq!(highlights.len(), matches.len(), "one keyed mark per hit");
        assert!(
            editor_spans(r#"{"name":"candidate"}"#, &kit)
                .iter()
                .any(|span| span.color.is_some()),
            "syntax spans stay intact underneath the Find paint"
        );
    }

    fn find_lookup_runtime(query: &str, text: &str) -> rune::Runtime<Host> {
        let mut model = CellEditorModel::new(None, CellValue::Text(text.into()), false, true);
        model.find.replace_text(query);
        model.update_match_count();
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
    }

    #[test]
    fn find_match_count_label_and_navigation_buttons_follow_matches() {
        let label = |rt: &rune::Runtime<Host>| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("cell-editor-find-match-count"))
                .expect("match count label")
                .text
                .clone()
        };
        let previous_focusable = |rt: &rune::Runtime<Host>| {
            rt.elements()
                .into_iter()
                .find(|e| e.role == "button" && e.label.as_deref() == Some("Previous"))
                .expect("Previous button")
                .focusable
        };

        let empty = find_lookup_runtime("", "needle needle");
        assert_eq!(label(&empty).as_deref(), Some(""));
        assert!(
            !previous_focusable(&empty),
            "empty query disables Prev/Next"
        );

        let two = find_lookup_runtime("needle", "needle needle");
        assert_eq!(label(&two).as_deref(), Some("2 matches"));
        assert!(previous_focusable(&two), "two matches enable Prev/Next");

        let one = find_lookup_runtime("single", "single");
        assert_eq!(label(&one).as_deref(), Some("1 match"));

        let zero = find_lookup_runtime("absent", "needle needle");
        assert_eq!(label(&zero).as_deref(), Some("0 matches"));
        assert!(!previous_focusable(&zero), "zero matches disable Prev/Next");
    }

    #[test]
    fn typing_in_find_field_updates_match_count_live() {
        use rune::{Key, KeyEvent};

        let model =
            CellEditorModel::new(None, CellValue::Text("needle needle".into()), false, true);
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let find = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find"))
            .expect("Find input");
        let point = (
            find.rect[0] + find.rect[2] / 2.0,
            find.rect[1] + find.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        for character in "needle".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.model.find.text, "needle");
        assert_eq!(runtime.state.model.match_count, 2);
        let label = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find-match-count"))
            .expect("match count label");
        assert_eq!(label.text.as_deref(), Some("2 matches"));
    }

    #[test]
    fn typing_in_find_reveals_first_offscreen_match_without_moving_focus() {
        let value = format!(
            "{}needle\n{}needle\n",
            "zzz\n".repeat(60),
            "zzz\n".repeat(60)
        );
        let model = CellEditorModel::new(None, CellValue::Text(value.clone()), false, true);
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let element = |rt: &rune::Runtime<Host>, key| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
        };
        let text_top_before = element(&runtime, "cell-editor-text").rect[1];
        let find = element(&runtime, "cell-editor-find").rect;
        let point = (find[0] + 5.0, find[1] + 5.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        for character in "needle".chars() {
            runtime.key(rune::KeyEvent {
                key: rune::Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        for frame in 2..40 {
            runtime.frame(frame as f64 / 60.0);
        }

        assert_eq!(runtime.state.model.match_count, 2);
        assert_eq!(runtime.state.model.find_current, 0);
        assert!(element(&runtime, "cell-editor-text").rect[1] < text_top_before);
        let first = element(&runtime, "cell-editor-find-match-0");
        assert!((first.visible[3] - first.rect[3]).abs() < 1.0, "{first:?}");
        assert!(element(&runtime, "cell-editor-find").focused);
        assert_eq!(runtime.state.model.editor.text, value);
    }

    #[test]
    fn timestamp_preview_row_only_renders_when_renderer_yields_text() {
        let preview_text = |preview: Option<TimestampPreview>| {
            let mut model = CellEditorModel::new(
                None,
                CellValue::Text("2024-01-02 03:04:05".into()),
                false,
                true,
            );
            model.timestamp_preview = preview;
            let mut runtime = rune::Runtime::new(
                Host { model },
                editor_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            runtime
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("cell-editor-timestamp-preview"))
                .and_then(|e| e.text)
        };

        assert_eq!(preview_text(None), None, "no callback means no preview row");
        assert_eq!(
            preview_text(Some(Box::new(|raw| Some(format!("local: {raw}"))))).as_deref(),
            Some("local: 2024-01-02 03:04:05")
        );
        assert_eq!(
            preview_text(Some(Box::new(|_| None))),
            None,
            "None hides the preview row"
        );
        assert_eq!(
            preview_text(Some(Box::new(|_| Some(String::new())))),
            None,
            "empty preview stays hidden"
        );
    }

    fn populated_find_root() -> crate::State {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        crate::cell_host::open(&mut state, 0, 4);
        state
            .cell_editor
            .as_mut()
            .expect("fixture cell")
            .find
            .replace_text("synthetic");
        state
    }

    #[test]
    fn read_only_modal_has_one_top_row_and_no_bottom_status_row() {
        for (width, height) in [(900, 620), (1280, 800)] {
            let mut state = crate::State::default();
            crate::fixture_grid_scene(&mut state);
            crate::cell_host::open(&mut state, 0, 4);
            let editor = state.cell_editor.as_mut().expect("fixture cell editor");
            editor.read_only = true;
            editor.message.clear();

            let mut runtime = rune::Runtime::new(
                state,
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();

            assert!(
                !elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("cell-editor-find-row")),
                "the second top row is still mounted"
            );
            assert!(
                !elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("cell-editor-status")),
                "the bottom status row is still mounted"
            );
            assert!(
                !elements.iter().any(|e| {
                    e.text.as_deref() == Some("Read-only inspection")
                        || e.label.as_deref() == Some("Read-only inspection")
                }),
                "\"Read-only inspection\" is still rendered"
            );

            let keyed = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} in the merged toolbar"))
            };
            let row = keyed("cell-editor-toolbar");
            let center = |e: &rune::ElementInfo| e.rect[1] + e.rect[3] / 2.0;
            let mut top_controls = vec![
                keyed("cell-editor-title"),
                keyed("cell-editor-find-label"),
                keyed("cell-editor-find-field"),
                keyed("cell-editor-find"),
                keyed("cell-editor-find-match-count"),
            ];
            for name in ["Copy all", "Previous", "Next"] {
                top_controls.push(
                    elements
                        .iter()
                        .find(|e| e.role == "button" && e.label.as_deref() == Some(name))
                        .unwrap_or_else(|| panic!("missing {name} in the merged toolbar")),
                );
            }
            for control in top_controls {
                assert!(
                    (center(control) - center(row)).abs() <= 2.0,
                    "{:?} is not on the first toolbar row",
                    control.key
                );
            }
        }
    }

    #[test]
    fn populated_find_has_compact_aligned_geometry_in_full_modal() {
        for (width, height) in [(700, 520), (900, 620), (1280, 800)] {
            let mut runtime = rune::Runtime::new(
                populated_find_root(),
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let keyed = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
            };
            let row = keyed("cell-editor-toolbar");
            let label = keyed("cell-editor-find-label");
            let field = keyed("cell-editor-find-field");
            let input = keyed("cell-editor-find");
            let button = |name: &str| {
                elements
                    .iter()
                    .find(|e| {
                        e.role == "button"
                            && e.label.as_deref() == Some(name)
                            && (e.rect[1] - row.rect[1]).abs() <= 2.0
                    })
                    .unwrap()
            };
            let previous = button("Previous");
            let next = button("Next");
            let center = |e: &rune::ElementInfo| e.rect[1] + e.rect[3] / 2.0;
            assert!(row.rect[3] <= 29.0, "row: {:?}", row.rect);
            for e in [label, field, input, previous, next] {
                assert!(
                    (center(e) - center(row)).abs() <= 2.0,
                    "misaligned: {:?} vs {:?}",
                    e.rect,
                    row.rect
                );
            }
            assert!((field.rect[3] - previous.rect[3]).abs() <= 1.0);
            assert!(label.rect[0] + label.rect[2] <= field.rect[0]);
            assert!(field.rect[0] + field.rect[2] <= previous.rect[0]);
            assert!(previous.rect[0] + previous.rect[2] <= next.rect[0]);
            assert!(
                field.rect[2] >= 72.0,
                "find field shrank below its placeholder width: {:?}",
                field.rect
            );
            assert!(
                input.rect[2] >= 60.0,
                "find input shrank below its placeholder width: {:?}",
                input.rect
            );
            for e in elements.iter().filter(|e| {
                e.path.contains("cell-editor-toolbar")
                    && (center(e) - center(row)).abs() <= 2.0
                    && e.rect[2] > 0.0
            }) {
                assert!(
                    e.rect[0] >= row.rect[0] - 0.5
                        && e.rect[0] + e.rect[2] <= row.rect[0] + row.rect[2] + 0.5,
                    "toolbar child {:?} overflows the row: {:?} vs {:?}",
                    e.key,
                    e.rect,
                    row.rect
                );
            }

            let output = std::env::temp_dir().join("mydbms-cell-find-layout");
            std::fs::create_dir_all(&output).unwrap();
            let png = output.join(format!("find-{width}x{height}.png"));
            let tree = output.join(format!("find-{width}x{height}.tree.json"));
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
                "Find layout",
                (width as f32, height as f32),
                populated_find_root,
                crate::view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(png).unwrap().len() > 1_000);
            assert!(std::fs::read_to_string(tree).unwrap().contains("synthetic"));
        }
    }

    #[test]
    fn find_toolbar_keeps_every_control_visible_and_ordered_at_narrow_widths() {
        for (width, height) in [(900, 620), (1280, 800)] {
            let mut runtime = rune::Runtime::new(
                populated_find_root(),
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let keyed = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {width}x{height}"))
            };
            let row = keyed("cell-editor-toolbar");
            assert!(
                row.rect[0] >= 0.0 && row.rect[0] + row.rect[2] <= width as f32,
                "toolbar leaves the {width}pt window: {:?}",
                row.rect
            );
            assert_eq!(
                keyed("cell-editor-find").label.as_deref(),
                Some(FIND_ACCESSIBLE_LABEL),
                "the find field keeps its descriptive accessible name"
            );
            let (placeholder_width, _) =
                rune::text::measure(FIND_PLACEHOLDER, &[], FIND_TEXT_STYLE, None);
            assert!(
                placeholder_width <= keyed("cell-editor-find").rect[2],
                "the placeholder needs {placeholder_width}pt but the field is {:?} at {width}x{height}",
                keyed("cell-editor-find").rect
            );
            let button = |name: &str| {
                elements
                    .iter()
                    .find(|e| {
                        e.role == "button"
                            && e.label.as_deref() == Some(name)
                            && (e.rect[1] - row.rect[1]).abs() <= 2.0
                    })
                    .unwrap_or_else(|| panic!("missing {name} at {width}x{height}"))
            };
            let controls = [
                ("title", keyed("cell-editor-title")),
                ("mode", keyed("cell-editor-mode-segmented")),
                ("copy", button("Copy all")),
                ("find label", keyed("cell-editor-find-label")),
                ("find field", keyed("cell-editor-find-field")),
                ("match count", keyed("cell-editor-find-match-count")),
                ("previous", button("Previous")),
                ("next", button("Next")),
            ];
            let field = keyed("cell-editor-find-field");
            let input = keyed("cell-editor-find");
            assert!(
                input.rect[0] >= field.rect[0] - 0.5
                    && input.rect[0] + input.rect[2] <= field.rect[0] + field.rect[2] + 0.5,
                "find input escaped its field at {width}x{height}: {:?} in {:?}",
                input.rect,
                field.rect
            );
            let mut right = row.rect[0];
            for (name, control) in controls {
                assert!(
                    control.rect[2] > 0.0,
                    "{name} vanished at {width}x{height}: {:?}",
                    control.rect
                );
                assert!(
                    control.rect[0] >= right - 0.5,
                    "{name} moved left of the previous control at {width}x{height}: {:?} after {right}",
                    control.rect
                );
                right = control.rect[0] + control.rect[2];
                assert!(
                    right <= row.rect[0] + row.rect[2] + 0.5,
                    "{name} overflows the toolbar at {width}x{height}: {:?} vs {:?}",
                    control.rect,
                    row.rect
                );
            }
        }
    }

    #[test]
    fn find_field_focus_types_query_and_runtime_buttons_navigate_matches() {
        use rune::{Key, KeyEvent};

        let model = CellEditorModel::new(
            None,
            CellValue::Text("alpha needle beta needle".into()),
            false,
            true,
        );
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let find = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("cell-editor-find"))
            .expect("Find input");
        let wrapper = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("cell-editor-find-field"))
            .expect("Find input wrapper");
        assert!(find.rect[0] >= wrapper.rect[0] - 1.0);
        assert!(find.rect[1] >= wrapper.rect[1] - 1.0);
        assert!(find.rect[0] + find.rect[2] <= wrapper.rect[0] + wrapper.rect[2] + 1.0);
        assert!(find.rect[1] + find.rect[3] <= wrapper.rect[1] + wrapper.rect[3] + 1.0);
        let point = (
            find.rect[0] + find.rect[2] / 2.0,
            find.rect[1] + find.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.state.model.find.focused,
            "Find receives pointer focus"
        );

        for character in "needle".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.model.find.text, "needle");

        // A fresh query highlights hit 0, so the first Next must advance to hit 1
        // rather than selecting the already-current hit again.
        click_host_button(&mut runtime, "Next");
        assert_eq!(runtime.state.model.editor.selected(), "needle");
        assert_eq!(runtime.state.model.editor.anchor, 18);
        assert_eq!(runtime.state.model.find_current, 1);
        click_host_button(&mut runtime, "Next");
        assert_eq!(runtime.state.model.editor.anchor, 6);
        click_host_button(&mut runtime, "Previous");
        assert_eq!(runtime.state.model.editor.anchor, 18);
    }

    #[test]
    fn mounted_find_highlights_every_match_and_steps_in_single_text_view() {
        use rune::{Key, KeyEvent};

        let fields = (0..30)
            .map(|index| {
                let value = if index % 4 == 0 {
                    format!("candidate {index}")
                } else {
                    format!("filler {index}")
                };
                format!("\"k{index:02}\":\"{value}\"")
            })
            .collect::<Vec<_>>()
            .join(",");
        let raw = format!("{{{fields}}}");
        let expected = pretty_json(&raw).unwrap();
        let model = CellEditorModel::new(None, CellValue::Text(raw), false, true);
        let original = model.editor.text.clone();
        assert_eq!(original, expected);
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let elements = runtime.elements();
        for label in ["JSON", "Text", "Expand All", "Collapse All"] {
            assert!(
                !elements
                    .iter()
                    .any(|e| e.role == "button" && e.label.as_deref() == Some(label)),
                "removed control {label} is mounted"
            );
        }
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-text")));

        let find_rect = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find"))
            .expect("Find input")
            .rect;
        runtime.pointer_down(find_rect[0] + 5.0, find_rect[1] + 5.0);
        runtime.pointer_up(find_rect[0] + 5.0, find_rect[1] + 5.0);
        runtime.frame(1.0 / 60.0);
        for character in "candidate".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.model.find.text, "candidate");
        assert_eq!(runtime.state.model.match_count, 8);
        assert!(runtime.elements().iter().any(|e| {
            e.key.as_deref() == Some("cell-editor-find-match-count")
                && e.text.as_deref() == Some("8 matches")
        }));

        let kit = Kit::neutral(true);
        assert!(editor_spans(&runtime.state.model.editor.text, &kit)
            .iter()
            .any(|span| span.color.is_some()));
        let ((soft, _), (strong, _)) = find_match_colors(&kit);
        let distance = |a: Color, b: Color| -> f64 {
            (((a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2) + (a.a - b.a).powi(2))
                as f64)
                .sqrt()
        };
        let is_strong = |fill: Color| distance(fill, strong) < distance(fill, soft);
        let luminance = |color: Color| {
            0.2126 * f64::from(color.r) + 0.7152 * f64::from(color.g) + 0.0722 * f64::from(color.b)
        };
        let assert_contrast = |marks: &[rune::ElementInfo]| {
            for mark in marks {
                let ink = mark.text_color.expect("find hit paints its own ink");
                let (lighter, darker) = if luminance(mark.fill) >= luminance(ink) {
                    (luminance(mark.fill), luminance(ink))
                } else {
                    (luminance(ink), luminance(mark.fill))
                };
                let ratio = (lighter + 0.05) / (darker + 0.05);
                assert!(
                    ratio >= 4.5,
                    "rendered find hit has {ratio:.2}:1 contrast: {:?} on {:?}",
                    mark.text_color,
                    mark.fill
                );
            }
        };
        let settle = |rt: &mut rune::Runtime<Host>| {
            for frame in 1..40 {
                rt.frame(frame as f64 / 60.0);
            }
        };
        let marks = |rt: &rune::Runtime<Host>| -> Vec<rune::ElementInfo> {
            rt.elements()
                .into_iter()
                .filter(|e| {
                    e.role == "mark"
                        && e.key
                            .as_deref()
                            .is_some_and(|key| key.starts_with("cell-editor-find-match-"))
                })
                .collect()
        };

        settle(&mut runtime);
        assert_eq!(runtime.state.model.find_current, 0);
        let marked = marks(&runtime);
        assert_eq!(marked.len(), 8, "every text hit is highlighted");
        assert!(marked
            .iter()
            .all(|mark| mark.label.as_deref() == Some("candidate")));
        assert!(is_strong(marked[0].fill), "the current hit is emphasised");
        assert!(marked.iter().skip(1).all(|mark| !is_strong(mark.fill)));
        assert_contrast(&marked);
        let visible_before = marked[7].visible[3];
        assert!(
            visible_before <= 0.0,
            "far hit starts off-screen: {visible_before}"
        );

        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Next");
        assert_eq!(runtime.state.model.find_current, 1);
        assert_eq!(runtime.state.model.find_reveal_seq, before + 1);
        assert_eq!(runtime.state.model.editor.selected(), "candidate");
        settle(&mut runtime);
        let marked = marks(&runtime);
        assert!(is_strong(marked[1].fill));
        assert!(!is_strong(marked[0].fill));
        assert_contrast(&marked);

        click_host_button(&mut runtime, "Previous");
        assert_eq!(runtime.state.model.find_current, 0);
        click_host_button(&mut runtime, "Previous");
        assert_eq!(runtime.state.model.find_current, 7, "Previous wraps");
        settle(&mut runtime);
        let marked = marks(&runtime);
        assert!(is_strong(marked[7].fill));
        assert_contrast(&marked);
        assert!(
            marked[7].visible[3] >= 20.0,
            "the viewport followed the wrapped hit: {}",
            marked[7].visible[3]
        );
        assert_eq!(
            runtime.state.model.editor.text, original,
            "Find never rewrites the formatted value"
        );
    }

    #[test]
    fn cmd_f_focuses_find_through_public_helper() {
        use rune::{Key, KeyEvent};

        let model = CellEditorModel::new(None, CellValue::Text("alpha beta".into()), false, true);
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("cell-editor-find"))
                .expect("Find input")
                .focused
        );

        // This is the call the host's global key handler makes before its modal guard.
        runtime.update(|state: &mut Host, _| focus_find(&mut state.model));
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.model.find.focused);
        assert!(!runtime.state.model.editor.focused);
        assert!(
            runtime
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("cell-editor-find"))
                .expect("Find input")
                .focused
        );

        for character in "beta".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.model.find.text, "beta");
        assert_eq!(runtime.state.model.editor.text, "alpha beta");
    }

    #[test]
    fn cmd_c_copies_whole_value_only_with_an_empty_selection() {
        use rune::{Key, KeyEvent, Mods};

        let value = "alpha beta";
        let clipboard = rune::clipboard::memory();
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(value.into()),
            false,
            false,
        );
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let field = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-text"))
            .expect("value field");
        let point = (field.rect[0] + 10.0, field.rect[1] + 10.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.model.editor.focused);

        // Direct helper call (the host's global-handler path), caret-only selection.
        let mut copied = false;
        runtime.update(|state: &mut Host, tx| {
            copied = copy_all_if_unselected(&state.model, tx);
        });
        runtime.frame(1.0 / 60.0);
        assert!(copied);
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(value));

        // A non-empty selection belongs to native copy, including on the direct path.
        runtime.update(|state: &mut Host, _| {
            state.model.editor.anchor = 0;
            state.model.editor.focus = 5;
        });
        let mut copied = true;
        runtime.update(|state: &mut Host, tx| {
            copied = copy_all_if_unselected(&state.model, tx);
        });
        runtime.frame(1.0 / 60.0);
        assert!(!copied);
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(value));

        let cmd_c = || KeyEvent {
            key: Key::Command('c'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        };
        runtime.update(|_, tx| tx.copy("sentinel"));
        runtime.frame(1.0 / 60.0);
        runtime.key(cmd_c());
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("alpha")
        );

        // Caret-only selection: the input-level handler claims Cmd+C before
        // Rune can copy the empty selection over the complete value.
        runtime.update(|state: &mut Host, _| {
            state.model.editor.anchor = state.model.editor.focus;
        });
        runtime.update(|_, tx| tx.copy("sentinel"));
        runtime.frame(1.0 / 60.0);
        runtime.key(cmd_c());
        runtime.frame(1.0 / 60.0);
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(value));
    }

    #[test]
    fn finding_in_single_view_shows_json_without_changing_value() {
        let model = CellEditorModel::new(
            None,
            CellValue::Text(r#"{"name":"needle"}"#.into()),
            false,
            true,
        );
        let original = model.editor.text.clone();
        assert!(original.contains('\n'), "JSON opens pretty-printed");
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        for label in ["JSON", "Text", "Expand All", "Collapse All"] {
            assert!(!runtime
                .elements()
                .iter()
                .any(|e| { e.role == "button" && e.label.as_deref() == Some(label) }));
        }
        click_host_button(&mut runtime, "Next");
        let find = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find"))
            .unwrap();
        runtime.pointer_down(find.rect[0] + 5.0, find.rect[1] + 5.0);
        runtime.pointer_up(find.rect[0] + 5.0, find.rect[1] + 5.0);
        for c in "needle".chars() {
            runtime.key(rune::KeyEvent {
                key: rune::Key::Text(c.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.model.match_count > 0);
        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Next");
        assert!(
            runtime.state.model.find_reveal_seq > before,
            "Next requests a reveal"
        );
        assert_eq!(runtime.state.model.editor.selected(), "needle");
        assert_eq!(runtime.state.model.editor.text, original);
        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Previous");
        assert!(
            runtime.state.model.find_reveal_seq > before,
            "Previous requests a reveal"
        );
        assert_eq!(runtime.state.model.editor.selected(), "needle");
        assert_eq!(runtime.state.model.editor.text, original);
    }

    #[test]
    fn save_compacts_valid_json_and_preserves_invalid_json() {
        for (draft, expected) in [("{ \"x\": 1 }", "{\"x\":1}"), ("{invalid", "{invalid")] {
            let mut model = CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            );
            model.editor.replace_text(draft);
            model.begin_preview().unwrap();
            assert_eq!(
                model.controller.as_ref().unwrap().value(),
                &CellValue::Text(expected.into())
            );
        }
    }

    #[test]
    fn automatic_copy_is_one_shot_complete_nonempty_and_grapheme_bounded() {
        let mut model = CellEditorModel::new(None, CellValue::Text("👩‍💻".repeat(50)), false, true);
        assert!(model.take_automatic_copy().is_some());
        assert!(model.take_automatic_copy().is_none());
        assert!(automatic_copy_payload(&"a".repeat(51), false, false).is_none());
        assert!(automatic_copy_payload("prefix", true, false).is_none());
        assert!(automatic_copy_payload("", false, false).is_none());
        assert!(automatic_copy_payload("NULL", false, true).is_none());
        let mut edited = CellEditorModel::new(None, CellValue::Text("short".into()), false, true);
        edited.draft_changed();
        assert!(edited.take_automatic_copy().is_none());
    }

    struct Host {
        model: CellEditorModel,
    }

    impl CellEditorHost for Host {
        fn cell_editor(&self) -> &CellEditorModel {
            &self.model
        }

        fn cell_editor_mut(&mut self) -> &mut CellEditorModel {
            &mut self.model
        }

        fn dispatch_cell_read(&mut self, _request: CellReadRequest) {}

        fn dispatch_cell_preview(&mut self, _request: CellPreviewRequest) {}

        fn dispatch_cell_update(&mut self, _request: CellUpdateRequest) {}

        fn close_cell_editor(&mut self) {}
    }

    struct ClickHost {
        model: CellEditorModel,
        updates: Vec<CellUpdateResult>,
        close_requested: bool,
    }

    impl CellEditorHost for ClickHost {
        fn cell_editor(&self) -> &CellEditorModel {
            &self.model
        }

        fn cell_editor_mut(&mut self) -> &mut CellEditorModel {
            &mut self.model
        }

        fn dispatch_cell_read(&mut self, _request: CellReadRequest) {}

        fn dispatch_cell_preview(&mut self, _request: CellPreviewRequest) {}

        fn dispatch_cell_update(&mut self, request: CellUpdateRequest) {
            self.updates
                .push(CellEditorController::run_confirmed_update(
                    &LongSqlApi,
                    request,
                ));
        }

        fn close_cell_editor(&mut self) {
            self.close_requested = true;
        }
    }

    struct ReadValueApi(Option<String>);

    impl CellEditorApi for ReadValueApi {
        fn read_cell(&self, _: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Ok(self.0.clone())
        }
        fn preview_cell_update(
            &self,
            target: &CellTarget,
            input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            SuccessApi.preview_cell_update(target, input)
        }
        fn update_cell(
            &self,
            target: &CellTarget,
            input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            SuccessApi.update_cell(target, input)
        }
    }

    #[test]
    fn accepted_full_reads_pretty_print_json_in_the_single_text_view() {
        for (value, expected) in [
            (
                Some(r#"{"nested":[1]}"#),
                pretty_json(r#"{"nested":[1]}"#).unwrap(),
            ),
            (Some("ordinary text"), "ordinary text".into()),
            (None, String::new()),
        ] {
            let mut host = Host {
                model: CellEditorModel::new(
                    Some(target(ProfileAccessMode::ReadWrite)),
                    CellValue::Text("prefix".into()),
                    true,
                    false,
                ),
            };
            let request = host.model.begin_full_value_read().unwrap();
            let result =
                CellEditorController::run_read(&ReadValueApi(value.map(str::to_owned)), request);
            read_completed(&mut host, result);
            let mut runtime = rune::Runtime::new(
                host,
                editor_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            assert_eq!(runtime.state.model.editor.text, expected);
            assert!(!runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
            assert!(runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("cell-editor-text")));
        }
    }

    struct SuccessApi;

    impl CellEditorApi for SuccessApi {
        fn read_cell(&self, _target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Ok(Some("complete value".into()))
        }

        fn preview_cell_update(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            Ok("UPDATE `records` SET `body` = 'new' WHERE `id` = '17'".into())
        }

        fn update_cell(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            Ok(())
        }
    }

    fn editor_test_view(host: &Host, cx: &mut Cx<Host>) -> El {
        view(host, cx, &Kit::neutral(true))
    }

    #[test]
    fn json_containers_render_as_formatted_text_without_tree_rows() {
        for source in ["{}", r#"{"a":1}"#, r#"{"a":1,"b":2}"#, "[]", "[1]", "[1,2]"] {
            let model = CellEditorModel::new(None, CellValue::Text(source.into()), false, true);
            let mut runtime = rune::Runtime::new(
                Host { model },
                editor_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            assert_eq!(
                runtime.state.model.editor.text,
                pretty_json(source).unwrap()
            );
            assert!(!runtime.elements().iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("cell-editor-json-"))
            }));
            assert!(runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("cell-editor-text")));
        }
    }

    #[test]
    fn mounted_cmd_enter_previews_then_saves_the_cell() {
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        struct ChordHost {
            model: CellEditorModel,
            previews: usize,
            saves: usize,
        }
        impl CellEditorHost for ChordHost {
            fn cell_editor(&self) -> &CellEditorModel {
                &self.model
            }
            fn cell_editor_mut(&mut self) -> &mut CellEditorModel {
                &mut self.model
            }
            fn dispatch_cell_read(&mut self, _: CellReadRequest) {}
            fn dispatch_cell_preview(&mut self, request: CellPreviewRequest) {
                self.previews += 1;
                let result = CellEditorController::run_preview(&SuccessApi, request);
                preview_completed(self, result);
            }
            fn dispatch_cell_update(&mut self, request: CellUpdateRequest) {
                self.saves += 1;
                let result = CellEditorController::run_confirmed_update(&SuccessApi, request);
                update_completed(self, result);
            }
            fn close_cell_editor(&mut self) {}
        }
        fn chord_view(host: &ChordHost, cx: &mut Cx<ChordHost>) -> El {
            view(host, cx, &Kit::neutral(true))
        }

        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("draft".into()),
            false,
            false,
        );
        let mut runtime = Runtime::new(
            ChordHost {
                model,
                previews: 0,
                saves: 0,
            },
            chord_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("cell-editor-text"))
            .expect("mounted cell value editor")
            .rect;
        let point = (rect[0] + 5.0, rect[1] + 5.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        for character in " changed".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
        }
        let command_enter = |runtime: &mut Runtime<ChordHost>| {
            runtime.key(KeyEvent {
                key: Key::Enter,
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            });
            runtime.frame(1.0 / 60.0);
        };
        command_enter(&mut runtime);
        assert_eq!(runtime.state.previews, 1, "Cmd-Return previews the draft");
        assert!(runtime.state.model.confirmation.is_some());
        command_enter(&mut runtime);
        assert_eq!(
            runtime.state.saves, 1,
            "Cmd-Return saves the confirmed update"
        );
    }

    fn click_test_view(host: &ClickHost, cx: &mut Cx<ClickHost>) -> El {
        view(host, cx, &Kit::neutral(true))
    }

    struct LongSqlApi;

    impl CellEditorApi for LongSqlApi {
        fn read_cell(&self, _target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Ok(Some("complete value".into()))
        }

        fn preview_cell_update(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            Ok(format!(
                "UPDATE `records` SET `body` = '{}';\n{}\nWHERE `id` = 17; -- SQL_END",
                "synthetic value ".repeat(80),
                (0..100)
                    .map(|index| format!("-- synthetic confirmation line {index}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ))
        }

        fn update_cell(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            Ok(())
        }
    }

    fn confirmed_click_host() -> ClickHost {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("old value".into()),
            false,
            false,
        );
        model.editor.replace_text("new value");
        let request = model.begin_preview().unwrap();
        let preview = CellEditorController::run_preview(&LongSqlApi, request);
        let mut host = ClickHost {
            model,
            updates: Vec::new(),
            close_requested: false,
        };
        preview_completed(&mut host, preview);
        assert!(host.model.confirmation.is_some());
        host
    }

    fn click_button(runtime: &mut rune::Runtime<ClickHost>, label: &str) {
        let button = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
            .expect(label);
        let point = (
            button.rect[0] + button.rect[2] / 2.0,
            button.rect[1] + button.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn click_host_button(runtime: &mut rune::Runtime<Host>, label: &str) {
        let button = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("button {label:?} is present"));
        let point = (
            button.rect[0] + button.rect[2] / 2.0,
            button.rect[1] + button.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn populated_json_root() -> crate::State {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        crate::cell_host::open(&mut state, 0, 4);
        state.cell_editor = Some(CellEditorModel::new(
            None,
            CellValue::Text(
                r#"{"account":{"name":"synthetic","enabled":true},"items":[3,{"id":17}]}"#.into(),
            ),
            false,
            true,
        ));
        state
    }

    #[test]
    fn full_modal_json_text_has_no_tree_and_captures() {
        for (width, height) in [(900, 620), (1280, 800)] {
            let mut runtime = rune::Runtime::new(
                populated_json_root(),
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let keyed = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
            };
            let viewport = keyed("cell-editor-value-scroll");
            let value = keyed("cell-editor-text");
            assert!(value.rect[2] <= viewport.rect[2] + 1.0);
            assert!(
                value.rect[1] + value.rect[3] <= viewport.rect[1] + viewport.rect[3] + 2.0,
                "formatted JSON must not be clipped"
            );
            assert!(!elements.iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("cell-editor-json-"))
            }));
            for label in ["JSON", "Text", "Expand All", "Collapse All"] {
                assert!(!elements
                    .iter()
                    .any(|e| e.role == "button" && e.label.as_deref() == Some(label)));
            }
            let output = std::env::temp_dir().join("mydbms-formatted-json-layout");
            std::fs::create_dir_all(&output).unwrap();
            let png = output.join(format!("json-{width}x{height}.png"));
            let tree = output.join(format!("json-{width}x{height}.tree.json"));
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
                "Formatted JSON layout",
                (width as f32, height as f32),
                populated_json_root,
                crate::view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(png).unwrap().len() > 1_000);
            assert!(std::fs::read_to_string(tree).unwrap().contains("synthetic"));
        }
    }

    #[test]
    fn text_selection_copies_without_mutating_source() {
        let source = r#"{"alpha":"one","beta":42}"#;
        let model = CellEditorModel::new(None, CellValue::Text(source.into()), false, true);
        let original = model.editor.text.clone();
        let mut runtime = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let field = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-text"))
            .expect("text view");
        runtime.pointer_down(field.rect[0] + 10.0, field.rect[1] + 10.0);
        runtime.pointer_up(field.rect[0] + 10.0, field.rect[1] + 10.0);
        runtime.frame(1.0 / 60.0);
        runtime.update(|host, _| {
            host.model.editor.focused = true;
            host.model.editor.set_selection(1, 6);
        });
        runtime.frame(1.0 / 60.0);
        let selected = runtime.state.model.editor.selected().to_owned();
        runtime.key(rune::KeyEvent {
            key: rune::Key::Command('c'),
            mods: rune::Mods {
                cmd: true,
                ..rune::Mods::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(selected.as_str())
        );
        assert_eq!(runtime.state.model.editor.text, original);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
    }

    #[test]
    fn rune_json_text_view_renders_formatted_json_at_narrow_and_wide_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let source = r#"{"account":{"name":"synthetic","enabled":true},"items":[3]}"#;
            let model = CellEditorModel::new(None, CellValue::Text(source.into()), false, true);
            let expected = pretty_json(source).unwrap();
            let mut runtime = rune::Runtime::new(
                Host { model },
                editor_test_view,
                size,
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let text = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("cell-editor-text"))
                .expect("single text view");
            assert!(text.rect[2] > 0.0 && text.rect[3] > 0.0);
            assert!(text.visible[2] > 0.0 && text.visible[3] > 0.0);
            assert_eq!(runtime.state.model.editor.text, expected);
            assert!(editor_spans(&expected, &Kit::neutral(true))
                .iter()
                .any(|span| span.color.is_some()));
            assert!(!elements.iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("cell-editor-json-"))
            }));
            assert!(!elements.iter().any(|e| {
                e.role == "button"
                    && e.label
                        .as_deref()
                        .is_some_and(|label| matches!(label, "▸" | "▾"))
            }));
        }
    }

    struct FailureApi;

    impl CellEditorApi for FailureApi {
        fn read_cell(&self, _target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Err(CellEditorError::ApiFailure)
        }

        fn preview_cell_update(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            Err(CellEditorError::ApiFailure)
        }

        fn update_cell(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            Err(CellEditorError::ApiFailure)
        }
    }

    fn target(mode: ProfileAccessMode) -> CellTarget {
        CellTarget::new(
            "tab".into(),
            "profile".into(),
            "tenant".into(),
            "records".into(),
            "body".into(),
            "row".into(),
            1,
            mode,
            vec![PrimaryKeyValueInput {
                column: "id".into(),
                value: "17".into(),
            }],
        )
        .unwrap()
    }

    #[test]
    fn cell_morph_key_is_stable_and_absent_under_reduced_motion() {
        let opened = target(ProfileAccessMode::ReadWrite);
        let key = cell_morph_key(Some(&opened), false).expect("an open cell has a morph key");
        assert_eq!(key, "cell-morph:row:body");
        assert_eq!(cell_morph_key(Some(&opened), false), Some(key.clone()));
        assert_eq!(
            cell_morph_key(Some(&opened), true),
            None,
            "Reduce Motion has no morph key"
        );
        assert_eq!(cell_morph_key(None, false), None, "no target, no morph");
        let mut other_column = target(ProfileAccessMode::ReadWrite);
        other_column.target_column = "other".into();
        assert_ne!(cell_morph_key(Some(&other_column), false), Some(key));
        assert_eq!(crate::tabs_view::PANEL_SPRING.bounce, 0.0);
    }

    #[test]
    fn read_only_and_no_key_values_remain_inspectable_but_not_editable() {
        let readonly = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadOnly)),
            CellValue::Text("inspect".into()),
            false,
            true,
        );
        assert_eq!(readonly.editor.text, "inspect");
        assert!(!readonly.editable());

        let mut no_key =
            CellEditorModel::new(None, CellValue::Text("page snapshot".into()), false, false);
        assert_eq!(no_key.editor.text, "page snapshot");
        assert!(!no_key.editable());
        assert!(matches!(
            no_key.begin_preview(),
            Err(CellEditorError::InvalidTarget)
        ));
    }

    #[test]
    fn truncated_snapshot_requires_a_targeted_full_read_before_editing() {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("prefix".into()),
            true,
            false,
        );
        assert!(!model.editable());
        assert!(matches!(
            model.begin_preview(),
            Err(CellEditorError::TruncatedPreview)
        ));
        assert!(model.begin_full_value_read().is_ok());
        assert!(model.loading);
    }

    #[test]
    fn null_toggle_and_empty_text_are_distinct() {
        let null = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Null,
            false,
            false,
        );
        let text = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(String::new()),
            false,
            false,
        );
        assert!(null.is_null);
        assert!(!text.is_null);
        assert_eq!(null.editor.text, text.editor.text);
    }

    #[test]
    fn runtime_null_toggle_preserves_empty_text_as_a_distinct_value() {
        let null_model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Null,
            false,
            false,
        );
        let text_model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(String::new()),
            false,
            false,
        );
        assert!(null_model.is_null);
        assert!(!text_model.is_null);
        assert_eq!(null_model.editor.text, text_model.editor.text);

        let mut null_runtime = rune::Runtime::new(
            Host { model: null_model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        null_runtime.frame(0.0);
        click_host_button(&mut null_runtime, "Use text value");
        assert!(!null_runtime.state.model.is_null);
        assert_eq!(null_runtime.state.model.editor.text, "");
        let _preview = null_runtime.state.model.begin_preview().unwrap();
        assert_eq!(
            null_runtime
                .state
                .model
                .controller
                .as_ref()
                .unwrap()
                .value(),
            &CellValue::Text(String::new())
        );

        let mut text_runtime = rune::Runtime::new(
            Host { model: text_model },
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        text_runtime.frame(0.0);
        click_host_button(&mut text_runtime, "Set NULL");
        assert!(text_runtime.state.model.is_null);
        assert_eq!(text_runtime.state.model.editor.text, "");
        let _preview = text_runtime.state.model.begin_preview().unwrap();
        assert_eq!(
            text_runtime
                .state
                .model
                .controller
                .as_ref()
                .unwrap()
                .value(),
            &CellValue::Null
        );
    }

    #[test]
    fn typing_in_the_cell_value_and_enter_keeps_it_multiline() {
        use rune::{Key, KeyEvent};

        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("a".into()),
            false,
            false,
        );
        let mut rt = rune::Runtime::new(
            Host { model },
            editor_test_view,
            (700.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let input = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-text"))
            .expect("mounted cell value editor");
        let point = (input.rect[0] + 20.0, input.rect[1] + 10.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent {
            key: Key::Text("b".into()),
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.model.editor.text, "ab");

        // Enter is a newline in the multiline value editor, never "save".
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.model.editor.text, "ab\n",
            "Enter must insert a newline in the cell editor"
        );
        assert!(rt.state.model.confirmation.is_none());
    }

    #[test]
    fn editing_invalidates_confirmation_and_cancel_closes_session() {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("old".into()),
            false,
            false,
        );
        model.editor.text = "new".into();
        let _ = model.begin_preview().unwrap();
        // A worker-produced confirmation is attached by preview_completed;
        // controller invalidation rejects it even if a completion races here.
        model.confirmation = Some(PendingCellUpdate {
            token: 1,
            sql: "UPDATE `records` SET `body` = 'new' WHERE `id` = '17'".into(),
        });
        model.draft_changed();
        assert!(model.confirmation.is_none());
        model.cancel();
        assert!(model.closed);
    }

    #[test]
    fn confirm_rechecks_the_exact_current_text_even_if_change_callback_was_missed() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        host.model.editor.text = "new".into();
        let request = host.model.begin_preview().unwrap();
        preview_completed(
            &mut host,
            CellEditorController::run_preview(&SuccessApi, request),
        );
        assert!(host.model.confirmation.is_some());

        // Simulate a mutation path that did not invoke Rune's change callback.
        host.model.editor.text = "new\n".into();
        assert!(matches!(
            host.model.begin_confirm(),
            Err(CellEditorError::InvalidConfirmation)
        ));
        assert!(host.model.confirmation.is_none());
        assert!(matches!(
            host.model
                .controller
                .as_mut()
                .unwrap()
                .begin_confirm(&PendingCellUpdate {
                    token: 1,
                    sql: "UPDATE `records` SET `body` = 'new' WHERE `id` = '17'".into(),
                }),
            Err(CellEditorError::InvalidConfirmation)
        ));
    }

    #[test]
    fn submitted_newline_invalidates_a_preview_and_its_pending_worker_result() {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("old".into()),
            false,
            false,
        );
        model.editor.text = "new".into();
        let request = model.begin_preview().unwrap();
        let result = CellEditorController::run_preview(&SuccessApi, request);
        model.confirmation = Some(PendingCellUpdate {
            token: 1,
            sql: "preview".into(),
        });

        insert_newline(&mut model);
        assert_eq!(model.editor.text, "new\n");
        assert!(model.confirmation.is_none());
        assert!(matches!(
            model.controller.as_mut().unwrap().accept_preview(result),
            Err(CellEditorError::StaleRequest)
        ));
    }

    #[test]
    fn stale_read_completion_does_not_clear_newer_loading_state_or_status() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("prefix".into()),
                true,
                false,
            ),
        };
        let old_request = host.model.begin_full_value_read().unwrap();
        let old_result = CellEditorController::run_read(&SuccessApi, old_request);
        let _newer_request = host.model.begin_full_value_read().unwrap();
        host.model.message = "newer read is loading".into();
        host.model.error = None;

        read_completed(&mut host, old_result);
        assert!(host.model.loading);
        assert_eq!(host.model.message, "newer read is loading");
        assert!(host.model.error.is_none());
    }

    #[test]
    fn cancelled_read_completion_keeps_loading_state_until_current_request_finishes() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("prefix".into()),
                true,
                false,
            ),
        };
        let request = host.model.begin_full_value_read().unwrap();
        host.model.controller.as_mut().unwrap().cancel();
        host.model.message = "replacement read is loading".into();
        let result = CellEditorController::run_read(&SuccessApi, request);

        read_completed(&mut host, result);
        assert!(host.model.loading);
        assert_eq!(host.model.message, "replacement read is loading");
        assert!(host.model.error.is_none());
    }

    #[test]
    fn stale_preview_completion_does_not_replace_current_status_with_an_error() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        host.model.editor.text = "new".into();
        let request = host.model.begin_preview().unwrap();
        let result = CellEditorController::run_preview(&SuccessApi, request);
        host.model.draft_changed();
        host.model.message = "newer draft is being reviewed".into();
        host.model.error = None;

        preview_completed(&mut host, result);
        assert_eq!(host.model.message, "newer draft is being reviewed");
        assert!(host.model.error.is_none());
        assert!(host.model.confirmation.is_none());
    }

    #[test]
    fn cancelled_update_completion_does_not_clear_saving_state_or_show_an_error() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        host.model.editor.text = "new".into();
        let preview = host.model.begin_preview().unwrap();
        preview_completed(
            &mut host,
            CellEditorController::run_preview(&SuccessApi, preview),
        );
        let update = host.model.begin_confirm().unwrap();
        host.model.controller.as_mut().unwrap().cancel();
        host.model.message = "replacement save is in progress".into();
        host.model.error = None;
        let result = CellEditorController::run_confirmed_update(&SuccessApi, update);

        update_completed(&mut host, result);
        assert!(host.model.saving);
        assert_eq!(host.model.message, "replacement save is in progress");
        assert!(host.model.error.is_none());
        assert!(!host.model.closed);
    }

    #[test]
    fn current_worker_failures_still_finish_their_operation_and_show_redacted_errors() {
        let mut read_host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("prefix".into()),
                true,
                false,
            ),
        };
        let request = read_host.model.begin_full_value_read().unwrap();
        read_completed(
            &mut read_host,
            CellEditorController::run_read(&FailureApi, request),
        );
        assert!(!read_host.model.loading);
        assert_eq!(
            read_host.model.error.as_deref(),
            Some(CellEditorError::ApiFailure.message())
        );

        let mut preview_host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        preview_host.model.editor.text = "new".into();
        let request = preview_host.model.begin_preview().unwrap();
        preview_completed(
            &mut preview_host,
            CellEditorController::run_preview(&FailureApi, request),
        );
        assert_eq!(
            preview_host.model.error.as_deref(),
            Some(CellEditorError::ApiFailure.message())
        );

        let mut update_host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        update_host.model.editor.text = "new".into();
        let preview = update_host.model.begin_preview().unwrap();
        preview_completed(
            &mut update_host,
            CellEditorController::run_preview(&SuccessApi, preview),
        );
        let request = update_host.model.begin_confirm().unwrap();
        update_completed(
            &mut update_host,
            CellEditorController::run_confirmed_update(&FailureApi, request),
        );
        assert!(!update_host.model.saving);
        assert_eq!(
            update_host.model.error.as_deref(),
            Some(CellEditorError::ApiFailure.message())
        );
    }

    #[test]
    fn successful_update_reports_the_edited_column_in_status() {
        let mut host = Host {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            ),
        };
        host.model.editor.text = "new".into();
        let preview = host.model.begin_preview().unwrap();
        preview_completed(
            &mut host,
            CellEditorController::run_preview(&SuccessApi, preview),
        );
        let request = host.model.begin_confirm().unwrap();
        update_completed(
            &mut host,
            CellEditorController::run_confirmed_update(&SuccessApi, request),
        );
        assert_eq!(host.model.message, "Updated body.");
        assert!(host.model.closed);
    }

    #[test]
    fn where_clause_warning_detects_update_and_delete_without_where() {
        for sql in [
            "UPDATE records SET body = 'x'",
            "  delete   from records  ",
            "/* leading note */ UPDATE records SET x = 1 -- trailing",
            "/* WHERE in a comment */ DELETE FROM records",
            "update records set body = 'WHERE'",
            "DELETE FROM records WHERE_ELSE = 1",
            "DELETE FROM records; SELECT 1 WHERE id = 2",
        ] {
            assert!(
                where_clause_warning(sql).is_some(),
                "expected advisory warning for: {sql}"
            );
        }
    }

    #[test]
    fn where_clause_warning_ignores_reads_where_clauses_comments_and_strings() {
        for sql in [
            "SELECT * FROM records",
            "UPDATE records SET x = 1 WHERE id = 2",
            "delete from records where id = 2",
            "-- WHERE id = 2\nUPDATE records SET x = 1 WHERE id = 2",
            "UPDATE records SET note = 'WHERE' WHERE id = 2",
            "SELECT 1 WHERE 1; DELETE FROM records",
            "",
        ] {
            assert_eq!(where_clause_warning(sql), None, "no warning for: {sql}");
        }
    }

    struct WhereLessApi;

    impl CellEditorApi for WhereLessApi {
        fn read_cell(&self, _target: &CellTarget) -> Result<Option<String>, CellEditorError> {
            Ok(Some("complete value".into()))
        }

        fn preview_cell_update(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<String, CellEditorError> {
            Ok("DELETE FROM `records`".into())
        }

        fn update_cell(
            &self,
            _target: &CellTarget,
            _input: CellUpdateInput,
        ) -> Result<(), CellEditorError> {
            Ok(())
        }
    }

    fn warning_click_host() -> ClickHost {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("old value".into()),
            false,
            false,
        );
        model.editor.replace_text("new value");
        let request = model.begin_preview().unwrap();
        let preview = CellEditorController::run_preview(&WhereLessApi, request);
        let mut host = ClickHost {
            model,
            updates: Vec::new(),
            close_requested: false,
        };
        preview_completed(&mut host, preview);
        assert!(host.model.confirmation.is_some());
        host
    }

    struct ConflictHost {
        model: CellEditorModel,
        overwrites: usize,
        reloads: usize,
    }

    impl CellEditorHost for ConflictHost {
        fn cell_editor(&self) -> &CellEditorModel {
            &self.model
        }
        fn cell_editor_mut(&mut self) -> &mut CellEditorModel {
            &mut self.model
        }
        fn dispatch_cell_read(&mut self, _request: CellReadRequest) {}
        fn dispatch_cell_preview(&mut self, _request: CellPreviewRequest) {}
        fn dispatch_cell_update(&mut self, _request: CellUpdateRequest) {}
        fn dispatch_conflict_overwrite(&mut self) {
            self.overwrites += 1;
        }
        fn reload_cell_editor_table(&mut self) {
            self.reloads += 1;
        }
        fn close_cell_editor(&mut self) {}
    }

    fn conflict_runtime(conflict: CellConflict) -> rune::Runtime<ConflictHost> {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("loaded".into()),
            false,
            false,
        );
        model.editor.replace_text("mine");
        let mut host = ConflictHost {
            model,
            overwrites: 0,
            reloads: 0,
        };
        guarded_update_completed(
            &mut host,
            Ok(GuardedCellWriteOutcome::Conflict {
                loaded: conflict.loaded,
                server: conflict.server,
                mine: conflict.mine,
            }),
        );
        let mut runtime = rune::Runtime::new(
            host,
            |host: &ConflictHost, cx: &mut Cx<ConflictHost>| view(host, cx, &Kit::neutral(true)),
            (900.0, 720.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
    }

    fn click_conflict_button(runtime: &mut rune::Runtime<ConflictHost>, label: &str) {
        let button = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("button {label:?} is present"));
        let point = (
            button.rect[0] + button.rect[2] / 2.0,
            button.rect[1] + button.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn normal_confirmation_runtime() -> rune::Runtime<Host> {
        let mut model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("old".into()),
            false,
            false,
        );
        model.editor.replace_text("new");
        let preview = model.begin_preview().unwrap();
        let mut host = Host { model };
        preview_completed(
            &mut host,
            CellEditorController::run_preview(&SuccessApi, preview),
        );
        let mut runtime = rune::Runtime::new(
            host,
            editor_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
    }

    #[test]
    fn where_warning_renders_in_confirmation_sheet_without_blocking_save() {
        let mut runtime = rune::Runtime::new(
            warning_click_host(),
            click_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let warning = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("cell-editor-where-warning"))
            .expect("advisory warning inside the confirmation sheet");
        assert_eq!(
            warning.text.as_deref(),
            where_clause_warning("DELETE FROM t")
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("cell-editor-confirmation")));

        click_button(&mut runtime, "Save");
        assert!(runtime.state.model.saving, "warning never blocks the save");
        assert_eq!(runtime.state.updates.len(), 1);
    }

    #[test]
    fn normal_write_confirmation_has_no_where_warning() {
        let runtime = normal_confirmation_runtime();
        assert!(runtime
            .elements()
            .iter()
            .all(|element| element.key.as_deref() != Some("cell-editor-where-warning")));
    }

    #[test]
    fn conflict_sheet_shows_three_read_only_values_and_writes_nothing_until_chosen() {
        let runtime = conflict_runtime(CellConflict {
            loaded: Some("loaded".into()),
            server: Some("server now".into()),
            mine: Some("mine".into()),
        });
        let text = |key: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some(key))
                .expect(key)
                .text
                .clone()
        };
        assert_eq!(
            text("cell-editor-conflict-loaded").as_deref(),
            Some("loaded")
        );
        assert_eq!(
            text("cell-editor-conflict-server").as_deref(),
            Some("server now")
        );
        assert_eq!(text("cell-editor-conflict-mine").as_deref(), Some("mine"));
        assert_eq!(runtime.state.overwrites, 0);
        assert!(!runtime.state.model.closed);
        assert!(runtime.state.model.conflict.is_some());
    }

    #[test]
    fn overwrite_choice_writes_only_after_explicit_user_action() {
        let mut runtime = conflict_runtime(CellConflict {
            loaded: Some("loaded".into()),
            server: Some("server".into()),
            mine: Some("mine".into()),
        });
        click_conflict_button(&mut runtime, "Overwrite");
        assert_eq!(runtime.state.overwrites, 1);
        assert!(runtime.state.model.conflict.is_none());
        assert!(runtime.state.model.saving);
    }

    #[test]
    fn use_server_loads_server_value_without_writing() {
        let mut runtime = conflict_runtime(CellConflict {
            loaded: Some("loaded".into()),
            server: Some("server value".into()),
            mine: Some("mine".into()),
        });
        click_conflict_button(&mut runtime, "Use server");
        assert_eq!(runtime.state.overwrites, 0);
        assert!(runtime.state.model.conflict.is_none());
        assert_eq!(runtime.state.model.editor.text, "server value");
        assert_eq!(
            runtime.state.model.loaded_value.as_deref(),
            Some("server value")
        );
    }

    #[test]
    fn keep_mine_and_reload_preserves_draft_and_refreshes_table() {
        let mut runtime = conflict_runtime(CellConflict {
            loaded: Some("loaded".into()),
            server: Some("server".into()),
            mine: Some("mine".into()),
        });
        click_conflict_button(&mut runtime, "Keep mine + reload");
        assert_eq!(runtime.state.reloads, 1);
        assert_eq!(runtime.state.overwrites, 0);
        assert_eq!(runtime.state.model.editor.text, "mine");
        assert_eq!(runtime.state.model.loaded_value.as_deref(), Some("server"));
    }

    #[test]
    fn unchanged_guard_outcome_closes_the_editor_without_a_conflict_sheet() {
        let mut host = ConflictHost {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("loaded".into()),
                false,
                false,
            ),
            overwrites: 0,
            reloads: 0,
        };
        guarded_update_completed(&mut host, Ok(GuardedCellWriteOutcome::Written));
        assert!(host.model.closed);
        assert!(host.model.conflict.is_none());
        assert_eq!(host.overwrites, 0);
    }

    #[test]
    fn guard_unsupported_outcome_reports_no_write_and_leaves_the_editor_open() {
        let mut host = ConflictHost {
            model: CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("loaded".into()),
                false,
                false,
            ),
            overwrites: 0,
            reloads: 0,
        };
        host.model.saving = true;
        host.model.error = Some("stale".into());
        guarded_update_completed(&mut host, Ok(GuardedCellWriteOutcome::GuardUnsupported));
        assert!(!host.model.saving);
        assert!(!host.model.closed);
        assert!(host.model.confirmation.is_none());
        assert!(host.model.conflict.is_none());
        assert!(host.model.error.is_none());
        assert_eq!(
            host.model.message,
            "Optimistic checking is unavailable for this connection; nothing was written."
        );
        assert_eq!(host.overwrites, 0);
    }

    #[test]
    fn guarded_write_errors_map_to_distinct_redacted_messages() {
        use my_dbms_ffi::ExplorerError;
        let cases = [
            (ExplorerError::ReadOnly, GuardedWriteError::Permission),
            (ExplorerError::InvalidQuery, GuardedWriteError::Permission),
            (ExplorerError::Connection, GuardedWriteError::Connection),
            (
                ExplorerError::ProfileNotFound,
                GuardedWriteError::Connection,
            ),
            (ExplorerError::OperationTimedOut, GuardedWriteError::Timeout),
            (ExplorerError::Persistence, GuardedWriteError::Persistence),
            (ExplorerError::Explorer, GuardedWriteError::Other),
        ];
        let mut categories = Vec::new();
        for (error, expected) in cases {
            let mapped = map_guarded_write_error(error);
            assert_eq!(mapped, expected);
            if !categories.contains(&mapped) {
                categories.push(mapped);
            }
        }
        assert_eq!(categories.len(), 5, "every failure category is reachable");
        let mut messages = std::collections::HashSet::new();
        for category in categories {
            let message = category.message();
            assert!(
                messages.insert(message),
                "each failure category has distinct copy"
            );
            for leak in ["SELECT", "UPDATE", "password", "secret", "host="] {
                assert!(!message.contains(leak), "copy leaked {leak}: {message}");
            }
        }
        assert_eq!(
            GuardedWriteError::Other.message(),
            CellEditorError::ApiFailure.message(),
            "the generic case keeps the existing refresh-the-table copy"
        );
    }

    #[test]
    fn guarded_write_failure_sets_action_specific_message_and_keeps_editor_open() {
        for error in [
            GuardedWriteError::Permission,
            GuardedWriteError::Connection,
            GuardedWriteError::Timeout,
            GuardedWriteError::Persistence,
        ] {
            let mut host = ConflictHost {
                model: CellEditorModel::new(
                    Some(target(ProfileAccessMode::ReadWrite)),
                    CellValue::Text("loaded".into()),
                    false,
                    false,
                ),
                overwrites: 0,
                reloads: 0,
            };
            host.model.saving = true;
            guarded_update_completed(&mut host, Err(error));
            assert!(!host.model.saving);
            assert!(!host.model.closed);
            assert!(host.model.conflict.is_none());
            assert!(host.model.confirmation.is_none());
            assert_eq!(host.model.error.as_deref(), Some(error.message()));
            assert_eq!(host.model.message, error.message());
        }
    }

    #[test]
    fn value_placeholder_distinguishes_null_empty_and_text() {
        assert_eq!(value_placeholder(true, true), "NULL");
        assert_eq!(value_placeholder(false, true), "\"\"");
        assert_eq!(value_placeholder(false, false), "Cell value");
    }
}
