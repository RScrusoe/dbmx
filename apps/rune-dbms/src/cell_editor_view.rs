//! Persistent Rune full-value cell editor and host worker contract.
//!
//! Embed [`CellEditorModel`] in the app state and mount [`view`]. Host methods
//! only enqueue requests; FFI must run on a worker. Completion functions return
//! to the Rune thread and reject stale controller results. This view deliberately
//! keeps the editable value in one `TextEdit`; JSON formatting happens only at
//! explicit mode/save boundaries and tree rendering stays capped.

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
    col, rich, row, text, Color, Cx, El, ScrollSpec, Span, TextEdit, TextHighlight, TextStyle,
};
#[allow(unused_imports)]
use rune_kit::syntax::{self, Highlighter, SyntaxTheme};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CellEditorMode {
    #[default]
    Text,
    Tree,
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
        .map_or_else(|| "(SQL NULL)".to_owned(), ToOwned::to_owned)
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

/// Only objects and arrays have rows to expand. Scalars such as the plain number
/// `3384364471276985052` are valid JSON but offer no tree, matching the row
/// inspector's `tree_if_eligible` detector.
fn json_tree_value(text: &str) -> Option<Rc<serde_json::Value>> {
    let value = serde_json::from_str::<serde_json::Value>(text.trim()).ok()?;
    (value.is_object() || value.is_array()).then(|| Rc::new(value))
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

fn json_tree_count(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Object(map) => map.len(),
        serde_json::Value::Array(items) => items.len(),
        _ => 0,
    }
}

fn json_path_child(parent: &str, key: &str) -> String {
    format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn json_container_paths(
    value: &serde_json::Value,
    path: &str,
    paths: &mut BTreeSet<String>,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    match value {
        serde_json::Value::Object(map) if !map.is_empty() => {
            paths.insert(path.to_owned());
            *remaining -= 1;
            for (key, child) in map {
                json_container_paths(child, &json_path_child(path, key), paths, remaining);
            }
        }
        serde_json::Value::Array(items) if !items.is_empty() => {
            paths.insert(path.to_owned());
            *remaining -= 1;
            for (index, child) in items.iter().enumerate() {
                json_container_paths(
                    child,
                    &json_path_child(path, &index.to_string()),
                    paths,
                    remaining,
                );
            }
        }
        _ => {}
    }
}

fn json_tree_node<H: CellEditorHost>(
    value: &serde_json::Value,
    label: &str,
    path: &str,
    depth: usize,
    model: &CellEditorModel,
    kit: &Kit,
    find_index: &TreeFindIndex,
    find_current: usize,
    find_colors: (Color, Color),
    nodes: &mut usize,
) -> El {
    *nodes += 1;
    let find_row = find_index.row(path);
    let is_match = find_row.is_some_and(|(_, count)| count > 0);
    let is_current = find_row
        .is_some_and(|(start, count)| find_current >= start && find_current < start + count);
    let match_fill = if is_current {
        find_colors.1
    } else {
        find_colors.0
    };
    let expandable = json_tree_count(value) > 0;
    let collapsed = model.collapsed_json_paths.contains(path);
    let display = match value {
        serde_json::Value::Object(map) => {
            let noun = if map.len() == 1 { "key" } else { "keys" };
            format!("{{{} {noun}}}", map.len())
        }
        serde_json::Value::Array(items) => {
            let noun = if items.len() == 1 { "item" } else { "items" };
            format!("[{} {noun}]", items.len())
        }
        _ => value.to_string(),
    };
    let line = if label == "$" {
        display.clone()
    } else {
        format!("{label}: {display}")
    };
    let value_color = match value {
        serde_json::Value::String(_) => kit.c.success.fg,
        serde_json::Value::Number(_) => kit.c.warning.fg,
        serde_json::Value::Bool(_) | serde_json::Value::Null => kit.c.danger.fg,
        _ => kit.c.text_base,
    };
    let spans = if label == "$" {
        vec![Span::new(0, line.len()).color(value_color)]
    } else {
        vec![
            Span::new(0, label.len()).color(kit.c.info.fg),
            Span::new(label.len() + 2, line.len()).color(value_color),
        ]
    };
    let mut row_el = row()
        .key(format!("cell-editor-json-node-{path}"))
        .w_full()
        .h(24.0)
        .center_y()
        .pl((depth as f32 * 16.0).min(256.0))
        .gap(2.0)
        .fill(if is_match {
            match_fill
        } else {
            Color::TRANSPARENT
        });
    if is_match {
        row_el = row_el.child(
            rune::el()
                .key(format!("cell-editor-find-hit-{path}"))
                .absolute(0.0, 0.0)
                .w_full()
                .h(24.0)
                .radius(4.0)
                .fill(match_fill)
                .inert()
                .a11y_hidden(),
        );
    }
    if expandable {
        let toggle_path = path.to_owned();
        let disclosure = row()
            .key(format!("cell-editor-json-toggle-{path}"))
            .role("button")
            .label(if collapsed { "▸" } else { "▾" })
            .expanded(!collapsed)
            .focusable(true)
            .w(24.0)
            .h(24.0)
            .center()
            .child(
                text(if collapsed { "▸" } else { "▾" })
                    .color(kit.c.text_base)
                    .a11y_hidden(),
            )
            .on_press(move |host: &mut H| {
                let paths = &mut host.cell_editor_mut().collapsed_json_paths;
                if !paths.insert(toggle_path.clone()) {
                    paths.remove(&toggle_path);
                }
            });
        row_el = row_el.child(disclosure);
    } else {
        row_el = row_el.child(text(" ").w(24.0));
    }
    row_el = row_el.child(
        rich(line, spans)
            .key(format!("cell-editor-json-text-{path}"))
            .font(TextStyle::new(12.0, 430.0).mono())
            .selectable(true)
            .selection_color(kit.selection())
            .w_full()
            .h(24.0),
    );
    let mut node = col().w_full().child(row_el);
    if expandable && !collapsed && depth < 200 && *nodes < 5_000 {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    if *nodes >= 5_000 {
                        break;
                    }
                    node = node.child(json_tree_node::<H>(
                        child,
                        key,
                        &json_path_child(path, key),
                        depth + 1,
                        model,
                        kit,
                        find_index,
                        find_current,
                        find_colors,
                        nodes,
                    ));
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    if *nodes >= 5_000 {
                        break;
                    }
                    let label = format!("[{index}]");
                    node = node.child(json_tree_node::<H>(
                        child,
                        &label,
                        &json_path_child(path, &index.to_string()),
                        depth + 1,
                        model,
                        kit,
                        find_index,
                        find_current,
                        find_colors,
                        nodes,
                    ));
                }
            }
            _ => {}
        }
    }
    node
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
fn find_match_colors(kit: &Kit) -> (Color, Color) {
    (kit.c.warning.bg, kit.c.warning.fg.alpha(0.55))
}

fn editor_find_spans(matches: &[std::ops::Range<usize>], current: usize, kit: &Kit) -> Vec<Span> {
    let (soft, strong) = find_match_colors(kit);
    matches
        .iter()
        .enumerate()
        .map(|(index, range)| {
            let span = Span::new(range.start, range.end).bg(soft, 1.0);
            if index == current {
                span.bg(strong, 1.5).bold()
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
    let (soft, strong) = find_match_colors(kit);
    matches
        .iter()
        .enumerate()
        .map(|(index, range)| {
            let mut highlight =
                TextHighlight::new(range.clone(), if index == current { strong } else { soft })
                    .key(format!("cell-editor-find-match-{index}"));
            if index == current {
                highlight = highlight.ring(kit.c.border_focus, 1.0);
            }
            highlight
        })
        .collect()
}

/// Pretty JSON has one rendered tree row per non-closing source line. Mapping rows back
/// to those lines lets the tree's hit ordinals line up exactly with the text-mode match
/// ordinals used by navigation, so the same `find_current` drives both views.
#[derive(Default)]
struct TreeFindIndex {
    rows: BTreeMap<String, (usize, usize)>,
}

impl TreeFindIndex {
    fn build(source: &str, value: &serde_json::Value, query: &str) -> Self {
        let mut index = Self::default();
        if query.is_empty() {
            return index;
        }
        let lines: Vec<&str> = source.lines().collect();
        let mut cursor = 0;
        let mut ordinal = 0;
        collect_tree_find_lines(
            &lines,
            &mut cursor,
            value,
            "$",
            query,
            &mut ordinal,
            &mut index.rows,
        );
        index
    }

    fn row(&self, path: &str) -> Option<(usize, usize)> {
        self.rows.get(path).copied()
    }

    fn current_path(&self, current: usize) -> Option<&str> {
        self.rows.iter().find_map(|(path, (start, count))| {
            (current >= *start && current < start + count).then_some(path.as_str())
        })
    }
}

fn collect_tree_find_lines(
    lines: &[&str],
    cursor: &mut usize,
    value: &serde_json::Value,
    path: &str,
    query: &str,
    ordinal: &mut usize,
    rows: &mut BTreeMap<String, (usize, usize)>,
) {
    while *cursor < lines.len() {
        let trimmed = lines[*cursor].trim();
        if !trimmed.starts_with('}') && !trimmed.starts_with(']') {
            break;
        }
        *cursor += 1;
    }
    let Some(line) = lines.get(*cursor).copied() else {
        return;
    };
    *cursor += 1;
    let count = find_matches(line, query).len();
    rows.insert(path.to_owned(), (*ordinal, count));
    *ordinal += count;
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                collect_tree_find_lines(
                    lines,
                    cursor,
                    child,
                    &json_path_child(path, key),
                    query,
                    ordinal,
                    rows,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                collect_tree_find_lines(
                    lines,
                    cursor,
                    child,
                    &json_path_child(path, &index.to_string()),
                    query,
                    ordinal,
                    rows,
                );
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

fn current_find_tree_path(model: &CellEditorModel) -> Option<String> {
    let value = model.parsed_json()?;
    let index = TreeFindIndex::build(&model.editor.text, value.as_ref(), &model.find.text);
    index.current_path(model.find_current).map(str::to_owned)
}

fn reveal_current_find(model: &CellEditorModel, tx: &mut rune::Tx) -> bool {
    if model.find.text.is_empty() || model.match_count == 0 {
        return false;
    }
    match model.mode {
        CellEditorMode::Tree => {
            let Some(path) = current_find_tree_path(model) else {
                return false;
            };
            tx.scroll_into_view_in(
                "cell-editor-json-tree",
                format!("cell-editor-find-hit-{path}"),
            );
        }
        CellEditorMode::Text => {
            tx.scroll_into_view_in(
                "cell-editor-value-scroll",
                format!("cell-editor-find-match-{}", model.find_current),
            );
        }
    }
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
    pub mode: CellEditorMode,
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
    pub collapsed_json_paths: BTreeSet<String>,
    parsed_json: RefCell<Option<(String, Option<Rc<serde_json::Value>>)>>,
    pending_auto_copy: Option<String>,
    has_automatically_copied: bool,
}

impl CellEditorModel {
    /// Parsed JSON for JSON mode, reused until `editor.text` changes. The
    /// interior mutability keeps the read-only `view` path allocation-free on
    /// frames where the value is unchanged.
    fn parsed_json(&self) -> Option<Rc<serde_json::Value>> {
        let text = &self.editor.text;
        let cached = self.parsed_json.borrow();
        if let Some((source, value)) = cached.as_ref() {
            if source == text {
                return value.clone();
            }
        }
        drop(cached);
        let value = json_tree_value(text);
        *self.parsed_json.borrow_mut() = Some((text.clone(), value.clone()));
        value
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
    true
}

/// Rune delivers keys to a focused text field before the app's global handler;
/// claim the two Swift editor chords at that boundary too.
fn cell_editor_input_key<H: CellEditorHost>(
    host: &mut H,
    event: &rune::KeyEvent,
    tx: &mut rune::Tx,
) -> bool {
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
        let initial_json = pretty_json(&raw_editor_text);
        let loaded_value = match &initial {
            CellValue::Null => None,
            CellValue::Text(value) => Some(value.clone()),
        };
        let editor_text = initial_json.clone().unwrap_or(raw_editor_text);
        let initial_mode = if json_tree_value(&editor_text).is_some() {
            CellEditorMode::Tree
        } else {
            CellEditorMode::Text
        };
        let controller = target
            .clone()
            .map(|target| CellEditorController::new(target, initial.clone(), truncated));
        Self {
            has_automatically_copied: false,
            pending_auto_copy: automatic_copy_payload(
                &editor_text,
                truncated,
                matches!(initial, CellValue::Null),
            ),
            editor: TextEdit::new(editor_text),
            find: TextEdit::new(""),
            mode: initial_mode,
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
                "Read-only inspection".into()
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
            collapsed_json_paths: BTreeSet::new(),
            parsed_json: RefCell::new(None),
        }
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
    let Some(controller) = model.controller.as_mut() else {
        return;
    };
    match controller.accept_read(result) {
        Ok(()) => {
            match controller.value() {
                CellValue::Null => {
                    model.is_null = true;
                    model.mode = CellEditorMode::Text;
                    model.editor = TextEdit::new("");
                }
                CellValue::Text(value) => {
                    model.is_null = false;
                    let pretty = pretty_json(value);
                    let text = pretty.clone().unwrap_or_else(|| value.clone());
                    model.mode = if json_tree_value(&text).is_some() {
                        CellEditorMode::Tree
                    } else {
                        CellEditorMode::Text
                    };
                    model.editor = TextEdit::new(text);
                }
            }
            let loaded = match controller.value() {
                CellValue::Null => None,
                CellValue::Text(value) => Some(value.clone()),
            };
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
        Err(CellEditorError::StaleRequest | CellEditorError::Cancelled) => {}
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
    let text = match value {
        CellValue::Null => String::new(),
        CellValue::Text(value) => pretty_json(value).unwrap_or_else(|| value.clone()),
    };
    model.mode = if json_tree_value(&text).is_some() {
        CellEditorMode::Tree
    } else {
        CellEditorMode::Text
    };
    model.editor = TextEdit::new(text);
    model.loaded_value = match value {
        CellValue::Null => None,
        CellValue::Text(value) => Some(value.clone()),
    };
    if let Some(controller) = model.controller.as_mut() {
        let _ = controller.edit(value.clone());
    }
    model.update_match_count();
    model.parsed_json = RefCell::new(None);
}

fn insert_newline(model: &mut CellEditorModel) {
    model.editor.insert("\n");
    model.draft_changed();
}

pub fn view<H: CellEditorHost>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    let value_viewport_height = cx
        .layout_size("cell-editor-value-scroll")
        .map_or(100.0, |size| size[1])
        .max(100.0);
    let model = host.cell_editor();
    let parsed_json = model.parsed_json();
    let t = &kit.c;
    let can_preview = model.editable()
        && model.confirmation.is_none()
        && model.conflict.is_none()
        && model.mode != CellEditorMode::Tree;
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
    let json_available = parsed_json.is_some();
    let in_json_mode = model.mode == CellEditorMode::Tree;
    let find_matches_now = find_matches(&model.editor.text, &model.find.text);
    let find_colors = find_match_colors(kit);
    let tree_find_index = if in_json_mode {
        parsed_json
            .as_ref()
            .map_or_else(TreeFindIndex::default, |value| {
                TreeFindIndex::build(&model.editor.text, value.as_ref(), &model.find.text)
            })
    } else {
        TreeFindIndex::default()
    };
    let switch_mode = Button::new(if in_json_mode { "Text" } else { "JSON" })
        .variant(ButtonVariant::Neutral)
        .help("Switch between Text and JSON views")
        .disabled(model.loading || (!in_json_mode && !json_available))
        .on_press(|host: &mut H| {
            let model = host.cell_editor_mut();
            match model.mode {
                CellEditorMode::Text => {
                    if model.parsed_json().is_some() {
                        model.mode = CellEditorMode::Tree;
                        model.error = None;
                    }
                }
                CellEditorMode::Tree => {
                    let compact = compact_json(&model.editor.text);
                    if compact != model.editor.text {
                        model.editor.replace_text(compact);
                        model.draft_changed();
                    }
                    model.mode = CellEditorMode::Text;
                }
            }
        })
        .build(kit);
    let expand_all = Button::new("Expand All")
        .variant(ButtonVariant::Neutral)
        .disabled(!in_json_mode || !json_available)
        .on_press(|host: &mut H| {
            host.cell_editor_mut().collapsed_json_paths.clear();
        })
        .build(kit);
    let collapse_all = Button::new("Collapse All")
        .variant(ButtonVariant::Neutral)
        .disabled(!in_json_mode || !json_available)
        .on_press(|host: &mut H| {
            let model = host.cell_editor_mut();
            let mut paths = BTreeSet::new();
            let mut remaining = 5_000;
            if let Some(value) = model.parsed_json() {
                json_container_paths(&value, "$", &mut paths, &mut remaining);
            }
            model.collapsed_json_paths = paths;
        })
        .build(kit);
    let copy = Button::new("Copy All")
        .variant(ButtonVariant::Neutral)
        .on_press_tx(|host: &mut H, tx: &mut rune::Tx| {
            let model = host.cell_editor();
            if !model.truncated && !model.loading && !model.is_null && !model.editor.text.is_empty()
            {
                tx.copy(&model.editor.text);
            }
        })
        .build(kit);
    let preview = Button::new("Preview update")
        .variant(ButtonVariant::Submit)
        .disabled(!can_preview)
        .on_press(|host: &mut H| {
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
        })
        .build(kit);
    let confirm = Button::new("Save")
        .variant(ButtonVariant::Submit)
        .disabled(!has_confirmation)
        .on_press(|host: &mut H| {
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
        })
        .build(kit);
    let null_toggle = Button::new(if model.is_null {
        "Use text value"
    } else {
        "Set SQL NULL"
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

    let mut toolbar = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text(
                model
                    .target
                    .as_ref()
                    .map_or("Cell value", |target| target.target_column.as_str()),
            )
            .font(TextStyle::new(15.0, 620.0))
            .color(t.text_base),
        )
        .child(rune::spacer().grow(1.0));
    toolbar = toolbar
        .child(switch_mode)
        .child(expand_all)
        .child(collapse_all)
        .child(copy);
    if model.loading {
        toolbar = toolbar.child(
            text("Loading complete value…")
                .key("cell-editor-loading")
                .color(t.text_muted),
        );
    }

    let mut body = col()
        .key("cell-editor")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .padding(14.0)
        .fill(t.bg_base)
        .child(toolbar)
        .child(
            row()
                .key("cell-editor-find-row")
                .w_full()
                .h(28.0)
                .center_y()
                .gap(8.0)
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
                        .min_w(100.0)
                        .h(28.0)
                        .center_y()
                        .padding(5.0)
                        .radius(6.0)
                        .fill(t.layer_01)
                        .border(1.0, t.border_muted)
                        .child(
                            rune::text_input(&model.find, TextStyle::new(12.0, 430.0))
                                .key("cell-editor-find")
                                .single_line()
                                .grow(1.0)
                                .shrink()
                                .color(t.text_base)
                                .placeholder("Find in this value", t.text_faint)
                                .on_edit(|host: &mut H| &mut host.cell_editor_mut().find)
                                .on_input_key(cell_editor_input_key::<H>)
                                .on_input_change(|host: &mut H, _| {
                                    host.cell_editor_mut().update_match_count();
                                }),
                        ),
                )
                .child(
                    text(match_count_label)
                        .key("cell-editor-find-match-count")
                        .font(TextStyle::new(12.0, 430.0).mono())
                        .color(t.text_muted)
                        .w(72.0),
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
                ),
        )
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
                    if let (CellEditorMode::Tree, Some(value)) = (model.mode, parsed_json.as_ref())
                    {
                        let mut nodes = 0;
                        col()
                            .key("cell-editor-json-tree")
                            .selection_group(true)
                            .w_full()
                            .h_full()
                            .min_h(0.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(json_tree_node::<H>(
                                value.as_ref(),
                                "$",
                                "$",
                                0,
                                model,
                                kit,
                                &tree_find_index,
                                model.find_current,
                                find_colors,
                                &mut nodes,
                            ))
                    } else {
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
                                .caret(t.text_base, kit.selection())
                                .placeholder(
                                    if model.is_null {
                                        "SQL NULL"
                                    } else {
                                        "Cell value"
                                    },
                                    t.text_faint,
                                )
                                .disabled(
                                    !model.editable()
                                        || has_conflict
                                        || model.is_null
                                        || model.mode == CellEditorMode::Tree,
                                )
                                .on_edit(|host: &mut H| &mut host.cell_editor_mut().editor)
                                .on_input_key(cell_editor_input_key::<H>)
                                .on_input_change(|host: &mut H, _| {
                                    host.cell_editor_mut().draft_changed();
                                })
                                .on_submit(|host: &mut H, _| {
                                    insert_newline(host.cell_editor_mut());
                                }),
                            )
                    },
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

    body = body
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(null_toggle)
                .child(rune::spacer().grow(1.0))
                .child(preview)
                .child(confirm)
                .child(cancel),
        )
        .child(
            text(model.error.as_deref().unwrap_or(&model.message))
                .key("cell-editor-status")
                .font(TextStyle::new(12.0, 430.0))
                .color(if model.error.is_some() {
                    t.danger.fg
                } else {
                    t.text_muted
                })
                .w_full(),
        );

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
            tree_test_view,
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
            tree_test_view,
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
            tree_test_view,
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
                tree_test_view,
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
    fn rich_value_helpers_pretty_compact_preserve_text_and_build_tree() {
        let pretty = pretty_json(r#"{"a":[1,true]}"#).unwrap();
        assert!(pretty.contains('\n'));
        assert_eq!(compact_json(&pretty), r#"{"a":[1,true]}"#);
        assert_eq!(compact_json("ordinary  text"), "ordinary  text");
        let value: serde_json::Value = serde_json::from_str(&pretty).unwrap();
        assert_eq!(json_tree_count(&value), 1);
        assert_eq!(json_path_child("$", "a/b~c"), "$/a~1b~0c");
    }

    #[test]
    fn json_tree_expand_collapse_paths_cover_nested_objects_and_arrays() {
        let value: serde_json::Value =
            serde_json::from_str(r#"{"items":[{"name":"synthetic"},null],"empty":{}}"#).unwrap();
        let mut paths = BTreeSet::new();
        let mut remaining = 5_000;
        json_container_paths(&value, "$", &mut paths, &mut remaining);
        assert_eq!(
            paths,
            BTreeSet::from(["$".to_owned(), "$/items".to_owned(), "$/items/0".to_owned(),])
        );
        let mut limited_paths = BTreeSet::new();
        let mut remaining = 2;
        json_container_paths(&value, "$", &mut limited_paths, &mut remaining);
        assert_eq!(limited_paths.len(), 2);
        assert_eq!(remaining, 0);
    }

    #[test]
    fn json_opens_pretty_while_controller_keeps_original_value() {
        let raw = r#"{"x":[1]}"#;
        let model = CellEditorModel::new(None, CellValue::Text(raw.into()), false, true);
        assert_eq!(model.mode, CellEditorMode::Tree);
        assert!(model.editor.text.contains('\n'));
        assert_eq!(model.editor.text, pretty_json(raw).unwrap());
    }

    #[test]
    fn only_structured_json_offers_a_tree() {
        assert!(json_tree_value("3384364471276985052").is_none());
        assert!(json_tree_value("null").is_none());
        assert!(json_tree_value("\"text\"").is_none());
        assert!(json_tree_value("{invalid").is_none());
        assert!(json_tree_value(r#"{"a":1}"#).is_some());
        assert!(json_tree_value("[1,2]").is_some());
    }

    #[test]
    fn plain_number_keeps_the_stable_toolbar_with_json_controls_disabled() {
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text("3384364471276985052".into()),
            false,
            false,
        );
        assert_eq!(model.mode, CellEditorMode::Text);
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let button = |label: &str| {
            elements
                .iter()
                .find(|element| element.role == "button" && element.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("stable control {label} is present"))
        };
        assert_eq!(button("JSON").label.as_deref(), Some("JSON"));
        assert!(!button("JSON").focusable, "no JSON mode for a scalar");
        assert!(!button("Expand All").focusable, "nothing to expand");
        assert!(!button("Collapse All").focusable, "nothing to collapse");
        assert!(button("Copy All").focusable);
        assert!(!elements
            .iter()
            .any(|element| element.role == "button" && element.label.as_deref() == Some("Tree")));
        assert!(!elements
            .iter()
            .any(|element| element.key.as_deref() == Some("cell-editor-json-tree")));
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("cell-editor-text")));
    }

    #[test]
    fn structured_json_keeps_one_toolbar_across_modes() {
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(r#"{"name":"value","items":[1,2]}"#.into()),
            false,
            false,
        );
        assert_eq!(model.mode, CellEditorMode::Tree);
        let mount = |model| {
            let mut runtime = rune::Runtime::new(
                Host { model },
                tree_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            runtime
        };
        // The first four buttons are the top row; its slots never change with the mode.
        let toolbar = |rt: &rune::Runtime<Host>| -> Vec<(String, bool)> {
            rt.elements()
                .iter()
                .filter(|element| element.role == "button")
                .take(4)
                .map(|element| {
                    (
                        element.label.clone().expect("toolbar button label"),
                        element.focusable,
                    )
                })
                .collect()
        };
        let labels = |controls: &[(String, bool)]| -> Vec<String> {
            controls.iter().map(|(label, _)| label.clone()).collect()
        };
        let has_key = |rt: &rune::Runtime<Host>, key: &str| {
            rt.elements()
                .iter()
                .any(|element| element.key.as_deref() == Some(key))
        };
        let json_controls = ["Text", "Expand All", "Collapse All", "Copy All"];
        let text_controls = ["JSON", "Expand All", "Collapse All", "Copy All"];

        let mut json_runtime = mount(model);
        assert_eq!(labels(&toolbar(&json_runtime)), json_controls);
        assert!(
            toolbar(&json_runtime)
                .iter()
                .all(|(_, focusable)| *focusable),
            "all JSON-mode toolbar controls stay enabled"
        );
        assert!(has_key(&json_runtime, "cell-editor-json-tree"));
        click_host_button(&mut json_runtime, "Collapse All");
        assert!(json_runtime.state.model.collapsed_json_paths.contains("$"));
        click_host_button(&mut json_runtime, "Expand All");
        assert!(json_runtime.state.model.collapsed_json_paths.is_empty());

        click_host_button(&mut json_runtime, "Text");
        assert_eq!(json_runtime.state.model.mode, CellEditorMode::Text);
        let mut text_runtime = mount(json_runtime.state.model);
        let text_toolbar = toolbar(&text_runtime);
        assert_eq!(labels(&text_toolbar), text_controls);
        assert!(text_toolbar[0].1, "mode switch stays enabled in Text mode");
        assert!(
            !text_toolbar[1].1,
            "Expand All disabled but visible in Text mode"
        );
        assert!(
            !text_toolbar[2].1,
            "Collapse All disabled but visible in Text mode"
        );
        assert!(text_toolbar[3].1, "Copy All stays enabled in Text mode");
        assert!(!has_key(&text_runtime, "cell-editor-json-tree"));
        assert!(has_key(&text_runtime, "cell-editor-text"));

        click_host_button(&mut text_runtime, "JSON");
        assert_eq!(text_runtime.state.model.mode, CellEditorMode::Tree);
        let restored_runtime = mount(text_runtime.state.model);
        assert_eq!(labels(&toolbar(&restored_runtime)), json_controls);
        assert!(has_key(&restored_runtime, "cell-editor-json-tree"));
        assert!(!restored_runtime
            .elements()
            .iter()
            .any(|element| element.role == "button" && element.label.as_deref() == Some("Tree")));
    }

    #[test]
    fn long_single_line_json_text_mode_wraps_and_keeps_every_control_working() {
        use rune::{Key, KeyEvent};

        let raw = format!(r#"{{"payload":"{}"}}"#, "synthetic".repeat(130));
        let model = CellEditorModel::new(
            Some(target(ProfileAccessMode::ReadWrite)),
            CellValue::Text(raw.clone()),
            false,
            false,
        );
        assert_eq!(model.mode, CellEditorMode::Tree);
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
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
        let toolbar = |rt: &rune::Runtime<Host>| -> Vec<String> {
            rt.elements()
                .iter()
                .filter(|item| item.role == "button")
                .take(4)
                .filter_map(|item| item.label.clone())
                .collect()
        };
        let find_keys = [
            "cell-editor-find",
            "cell-editor-find-label",
            "cell-editor-find-match-count",
        ];
        assert_eq!(
            toolbar(&runtime),
            ["Text", "Expand All", "Collapse All", "Copy All"]
        );
        for key in find_keys {
            let _ = element(&runtime, key);
        }

        click_host_button(&mut runtime, "Text");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Text);
        assert_eq!(
            toolbar(&runtime),
            ["JSON", "Expand All", "Collapse All", "Copy All"]
        );
        assert!(!button(&runtime, "Expand All").focusable);
        assert!(!button(&runtime, "Collapse All").focusable);
        assert!(button(&runtime, "JSON").focusable);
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
            "caret at the value's end must be on screen: {caret:?} in {viewport:?}"
        );
        runtime.pointer_down(caret[0] + caret[2] / 2.0, caret[1] + caret[3] / 2.0);
        runtime.pointer_up(caret[0] + caret[2] / 2.0, caret[1] + caret[3] / 2.0);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.model.editor.focus, text_len);

        click_host_button(&mut runtime, "JSON");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Tree);
        assert_eq!(
            toolbar(&runtime),
            ["Text", "Expand All", "Collapse All", "Copy All"]
        );
        for key in find_keys {
            let _ = element(&runtime, key);
        }
        click_host_button(&mut runtime, "Text");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Text);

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
        assert_eq!(runtime.state.model.mode, CellEditorMode::Text);
        assert_eq!(runtime.state.model.editor.selected(), "synthetic");

        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        click_host_button(&mut runtime, "Copy All");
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
    fn find_navigation_in_tree_mode_keeps_mode_and_moves_current_with_reveal() {
        let mut model =
            CellEditorModel::new(None, CellValue::Text(THREE_HITS_JSON.into()), false, true);
        assert_eq!(model.mode, CellEditorMode::Tree);
        model.find.replace_text("candidate");
        model.update_match_count();
        assert_eq!(model.match_count, 3);

        let mut tx = rune::Tx::default();
        for (expected_current, expected_path) in [(1, "$/b"), (2, "$/c"), (0, "$/a")] {
            let before = model.find_reveal_seq;
            navigate_match(&mut model, true, &mut tx);
            assert_eq!(model.mode, CellEditorMode::Tree, "Next never switches mode");
            assert_eq!(model.find_current, expected_current);
            assert_eq!(
                current_find_tree_path(&model).as_deref(),
                Some(expected_path)
            );
            assert_eq!(model.editor.selected(), "candidate");
            assert_eq!(
                model.find_reveal_seq,
                before + 1,
                "each Next requests a reveal"
            );
        }

        navigate_match(&mut model, false, &mut tx);
        assert_eq!(
            model.mode,
            CellEditorMode::Tree,
            "Previous never switches mode"
        );
        assert_eq!(model.find_current, 2, "Previous wraps to the last hit");
        assert_eq!(current_find_tree_path(&model).as_deref(), Some("$/c"));
        assert_eq!(model.find_reveal_seq, 4);
    }

    #[test]
    fn tree_find_index_aligns_pretty_json_rows_with_text_match_ordinals() {
        let value: serde_json::Value = serde_json::from_str(THREE_HITS_JSON).unwrap();
        let source = pretty_json(THREE_HITS_JSON).unwrap();
        let matches = find_matches(&source, "candidate");
        assert_eq!(matches.len(), 3);
        let index = TreeFindIndex::build(&source, &value, "candidate");
        assert_eq!(index.row("$"), Some((0, 0)));
        assert_eq!(index.row("$/a"), Some((0, 1)));
        assert_eq!(index.row("$/b"), Some((1, 1)));
        assert_eq!(index.row("$/c"), Some((2, 1)));
        assert_eq!(index.current_path(0), Some("$/a"));
        assert_eq!(index.current_path(1), Some("$/b"));
        assert_eq!(index.current_path(2), Some("$/c"));
        assert_eq!(index.current_path(3), None);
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
        let (soft, strong) = find_match_colors(&kit);
        assert_eq!(spans[0].bg, Some(soft));
        assert_eq!(spans[2].bg, Some(soft));
        assert_eq!(spans[1].bg, Some(strong));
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
            tree_test_view,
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
            tree_test_view,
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
                tree_test_view,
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
    fn populated_find_has_compact_aligned_geometry_in_full_modal() {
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
                    .unwrap()
            };
            let row = keyed("cell-editor-find-row");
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
            tree_test_view,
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
    fn mounted_find_highlights_tree_rows_and_follows_matches_without_mode_switches() {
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
        let model = CellEditorModel::new(None, CellValue::Text(raw), false, true);
        assert_eq!(model.mode, CellEditorMode::Tree);
        let original = model.editor.text.clone();
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let find_rect = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find"))
            .expect("Find input")
            .rect;
        let point = (find_rect[0] + 5.0, find_rect[1] + 5.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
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
        assert_eq!(runtime.state.model.mode, CellEditorMode::Tree);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-find-match-count")
                && e.text.as_deref() == Some("8 matches")));

        let (soft, strong) = find_match_colors(&Kit::neutral(true));
        let distance = |a: Color, b: Color| -> f64 {
            (((a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2) + (a.a - b.a).powi(2))
                as f64)
                .sqrt()
        };
        let is_strong = |fill: Color| distance(fill, strong) < distance(fill, soft);
        let settle = |rt: &mut rune::Runtime<Host>| {
            for frame in 1..40 {
                rt.frame(frame as f64 / 60.0);
            }
        };
        assert_eq!(runtime.state.model.find_current, 0);
        assert_eq!(
            current_find_tree_path(&runtime.state.model).as_deref(),
            Some("$/k00")
        );
        let hits = |rt: &rune::Runtime<Host>| -> Vec<rune::ElementInfo> {
            rt.elements()
                .into_iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("cell-editor-find-hit-"))
                })
                .collect()
        };
        assert_eq!(
            hits(&runtime).len(),
            8,
            "every matching tree row is highlighted"
        );
        let fill_of = |rt: &rune::Runtime<Host>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .expect(key)
                .fill
        };
        assert!(is_strong(fill_of(&runtime, "cell-editor-find-hit-$/k00")));
        for index in [4, 8, 12, 16, 20, 24, 28] {
            assert!(
                !is_strong(fill_of(
                    &runtime,
                    &format!("cell-editor-find-hit-$/k{index:02}")
                )),
                "non-current hit {index} has the softer wash"
            );
        }
        assert!(
            is_strong(fill_of(&runtime, "cell-editor-json-node-$/k00")),
            "the row itself carries the current highlight"
        );

        let visible_before = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find-hit-$/k28"))
            .expect("far hit")
            .visible[3];
        assert!(
            visible_before <= 0.0,
            "far hit starts off-screen: {visible_before}"
        );

        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Next");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Tree,
            "Next stays in JSON"
        );
        assert_eq!(runtime.state.model.find_current, 1);
        assert_eq!(runtime.state.model.find_reveal_seq, before + 1);
        assert_eq!(
            current_find_tree_path(&runtime.state.model).as_deref(),
            Some("$/k04")
        );
        settle(&mut runtime);
        assert!(is_strong(fill_of(&runtime, "cell-editor-find-hit-$/k04")));
        assert!(!is_strong(fill_of(&runtime, "cell-editor-find-hit-$/k00")));

        click_host_button(&mut runtime, "Previous");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Tree);
        assert_eq!(runtime.state.model.find_current, 0);
        click_host_button(&mut runtime, "Previous");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Tree,
            "Previous stays in JSON"
        );
        assert_eq!(runtime.state.model.find_current, 7, "Previous wraps");
        assert_eq!(
            current_find_tree_path(&runtime.state.model).as_deref(),
            Some("$/k28")
        );
        settle(&mut runtime);
        assert!(is_strong(fill_of(&runtime, "cell-editor-find-hit-$/k28")));
        let visible_after = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-find-hit-$/k28"))
            .expect("revealed hit")
            .visible[3];
        assert!(
            visible_after > 20.0,
            "the viewport followed the wrapped hit: {visible_after}"
        );

        click_host_button(&mut runtime, "Text");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Text);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-text")));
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
        assert_eq!(
            marks(&runtime).len(),
            8,
            "every text-mode hit is highlighted"
        );
        assert!(marks(&runtime)
            .iter()
            .all(|mark| mark.label.as_deref() == Some("candidate")));
        let marked = marks(&runtime);
        let current_mark = marked
            .iter()
            .find(|mark| mark.key.as_deref() == Some("cell-editor-find-match-7"))
            .expect("current text hit");
        assert!(
            is_strong(current_mark.fill),
            "current text hit is emphasised"
        );

        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Next");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Text,
            "Next stays in Text"
        );
        assert_eq!(runtime.state.model.find_current, 0);
        assert_eq!(runtime.state.model.find_reveal_seq, before + 1);
        assert_eq!(runtime.state.model.editor.selected(), "candidate");
        click_host_button(&mut runtime, "Previous");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Text,
            "Previous stays in Text"
        );
        assert_eq!(runtime.state.model.find_current, 7);
        assert!(runtime.state.model.editor.text.contains("candidate"));
        assert_ne!(
            runtime.state.model.editor.text, original,
            "Text mode compacts the JSON"
        );
    }

    #[test]
    fn cmd_f_focuses_find_through_public_helper() {
        use rune::{Key, KeyEvent};

        let model = CellEditorModel::new(None, CellValue::Text("alpha beta".into()), false, true);
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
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
            tree_test_view,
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
    fn finding_in_default_tree_shows_json_without_changing_value() {
        let model = CellEditorModel::new(
            None,
            CellValue::Text(r#"{"name":"needle"}"#.into()),
            false,
            true,
        );
        let original = model.editor.text.clone();
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        click_host_button(&mut runtime, "Next");
        assert_eq!(runtime.state.model.mode, CellEditorMode::Tree);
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
        assert_eq!(runtime.state.model.mode, CellEditorMode::Tree);
        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Next");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Tree,
            "Next never switches mode"
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")));
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("cell-editor-find-hit-$/name")));
        assert!(
            runtime.state.model.find_reveal_seq > before,
            "Next requests a reveal"
        );
        assert_eq!(runtime.state.model.editor.selected(), "needle");
        assert_eq!(runtime.state.model.editor.text, original);
        let before = runtime.state.model.find_reveal_seq;
        click_host_button(&mut runtime, "Previous");
        assert_eq!(
            runtime.state.model.mode,
            CellEditorMode::Tree,
            "Previous never switches mode"
        );
        assert!(
            runtime.state.model.find_reveal_seq > before,
            "Previous requests a reveal"
        );
        assert_eq!(runtime.state.model.editor.selected(), "needle");
        assert_eq!(runtime.state.model.editor.text, original);
    }

    #[test]
    fn save_compacts_valid_json_in_text_mode_and_preserves_invalid_json() {
        for (draft, expected) in [("{ \"x\": 1 }", "{\"x\":1}"), ("{invalid", "{invalid")] {
            let mut model = CellEditorModel::new(
                Some(target(ProfileAccessMode::ReadWrite)),
                CellValue::Text("old".into()),
                false,
                false,
            );
            model.mode = CellEditorMode::Text;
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
    fn accepted_full_reads_select_tree_for_json_and_text_for_other_values() {
        for (value, expected) in [
            (Some(r#"{"nested":[1]}"#), CellEditorMode::Tree),
            (Some("ordinary text"), CellEditorMode::Text),
            (None, CellEditorMode::Text),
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
                tree_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            assert_eq!(runtime.state.model.mode, expected);
            assert_eq!(
                runtime
                    .elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some("cell-editor-json-tree")),
                expected == CellEditorMode::Tree
            );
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

    fn tree_test_view(host: &Host, cx: &mut Cx<Host>) -> El {
        view(host, cx, &Kit::neutral(true))
    }

    #[test]
    fn json_tree_container_counts_use_singular_only_for_one() {
        for (source, expected) in [
            ("{}", "{0 keys}"),
            (r#"{"a":1}"#, "{1 key}"),
            (r#"{"a":1,"b":2}"#, "{2 keys}"),
            ("[]", "[0 items]"),
            ("[1]", "[1 item]"),
            ("[1,2]", "[2 items]"),
        ] {
            let model = CellEditorModel::new(None, CellValue::Text(source.into()), false, true);
            let mut runtime = rune::Runtime::new(
                Host { model },
                tree_test_view,
                (900.0, 620.0),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let root = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("cell-editor-json-text-$"))
                .expect("root tree text");
            assert_eq!(root.text.as_deref(), Some(expected), "source: {source}");
        }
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

    fn populated_tree_root() -> crate::State {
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
    fn full_modal_tree_layout_has_aligned_nested_rows_and_captures() {
        for (width, height) in [(900, 620), (1280, 800)] {
            let mut runtime = rune::Runtime::new(
                populated_tree_root(),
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
            for path in ["$", "$/account", "$/items", "$/items/1"] {
                let node = keyed(&format!("cell-editor-json-node-{path}"));
                let toggle = keyed(&format!("cell-editor-json-toggle-{path}"));
                let label = keyed(&format!("cell-editor-json-text-{path}"));
                assert!(toggle.rect[2] <= 24.0 && toggle.rect[3] <= node.rect[3]);
                assert!((toggle.rect[1] - node.rect[1]).abs() < 1.0);
                assert!((toggle.rect[0] + toggle.rect[2] + 2.0 - label.rect[0]).abs() < 1.0);
            }
            let container = keyed("cell-editor-json-text-$/account");
            let sibling = keyed("cell-editor-json-text-$/items");
            let leaf = keyed("cell-editor-json-text-$/account/name");
            assert!((container.rect[0] - sibling.rect[0]).abs() < 1.0);
            assert!((leaf.rect[0] - container.rect[0] - 16.0).abs() < 1.0);
            let output = std::env::temp_dir().join("mydbms-json-tree-layout");
            std::fs::create_dir_all(&output).unwrap();
            let png = output.join(format!("tree-{width}x{height}.png"));
            let tree = output.join(format!("tree-{width}x{height}.tree.json"));
            let script = output.join(format!("select-{width}x{height}.json"));
            std::fs::write(
                &script,
                serde_json::json!([{"t": 0.1, "type": "drag",
                    "x": leaf.rect[0] + 1.0, "y": leaf.rect[1] + 12.0,
                    "dx": 150.0, "dy": 24.0, "dur": 0.3}])
                .to_string(),
            )
            .unwrap();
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
                "Tree layout",
                (width as f32, height as f32),
                populated_tree_root,
                crate::view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(png).unwrap().len() > 1_000);
            assert!(std::fs::read_to_string(tree).unwrap().contains("synthetic"));
            let selected_png = output.join(format!("selected-{width}x{height}.png"));
            let args = rune::tooling::Args::parse_from(
                [
                    "--snap".into(),
                    selected_png.to_string_lossy().into_owned(),
                    "--script".into(),
                    script.to_string_lossy().into_owned(),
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
                "Tree selection",
                (width as f32, height as f32),
                populated_tree_root,
                crate::view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(selected_png).unwrap().len() > 1_000);
        }
    }

    #[test]
    fn tree_drag_selects_and_copies_colored_rows_without_mutating_source() {
        let source = r#"{"alpha":"one","beta":42}"#;
        let mut model = CellEditorModel::new(None, CellValue::Text(source.into()), false, true);
        model.mode = CellEditorMode::Tree;
        let original = model.editor.text.clone();
        let mut runtime = rune::Runtime::new(
            Host { model },
            tree_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let elements = runtime.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap()
                .rect
        };
        let a = rect("cell-editor-json-text-$/alpha");
        let b = rect("cell-editor-json-text-$/beta");
        runtime.pointer_move(a[0] + 1.0, a[1] + 12.0);
        runtime.pointer_down(a[0] + 1.0, a[1] + 12.0);
        runtime.pointer_move(b[0] + 150.0, b[1] + 12.0);
        runtime.pointer_up(b[0] + 150.0, b[1] + 12.0);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.selected_text().as_deref(),
            Some("alpha: \"one\"\nbeta: 42")
        );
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
            Some("alpha: \"one\"\nbeta: 42")
        );
        assert_eq!(runtime.state.model.editor.text, original);
        let toggle = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-json-toggle-$"))
            .unwrap()
            .rect;
        runtime.pointer_down(toggle[0] + 12.0, toggle[1] + 12.0);
        runtime.pointer_up(toggle[0] + 12.0, toggle[1] + 12.0);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.model.collapsed_json_paths.contains("$"));
        assert_eq!(runtime.state.model.editor.text, original);
    }

    #[test]
    fn rune_tree_scene_renders_and_collapses_nested_json_at_narrow_and_wide_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut model = CellEditorModel::new(
                None,
                CellValue::Text(
                    r#"{"account":{"name":"synthetic","enabled":true},"items":[3]}"#.into(),
                ),
                false,
                true,
            );
            model.mode = CellEditorMode::Tree;
            model.collapsed_json_paths.insert("$/account".into());
            let host = Host { model };
            let mut runtime =
                rune::Runtime::new(host, tree_test_view, size, rune::Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let by_key = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
            };
            let account = by_key("cell-editor-json-node-$/account").unwrap();
            assert!(by_key("cell-editor-json-node-$/account/name").is_none());
            assert!(account.visible[2] > 0.0 && account.visible[3] > 0.0);

            let disclosure = elements
                .iter()
                .find(|element| element.role == "button" && element.label.as_deref() == Some("▸"))
                .unwrap();
            let x = disclosure.rect[0] + disclosure.rect[2] / 2.0;
            let y = disclosure.rect[1] + disclosure.rect[3] / 2.0;
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 60.0);
            assert!(runtime.elements().iter().any(|e| e.key.as_deref()
                == Some("cell-editor-json-node-$/account/name")
                && e.visible[2] > 0.0
                && e.visible[3] > 0.0));
            for _ in 0..40 {
                if runtime.elements().iter().any(|e| {
                    e.key.as_deref() == Some("cell-editor-json-toggle-$/account") && e.focused
                }) {
                    break;
                }
                runtime.key(rune::KeyEvent {
                    key: rune::Key::Tab,
                    mods: rune::Mods::default(),
                });
                runtime.key_up(rune::KeyEvent {
                    key: rune::Key::Tab,
                    mods: rune::Mods::default(),
                });
                runtime.frame(1.0 / 60.0);
            }
            assert!(runtime.elements().iter().any(|e| e.key.as_deref()
                == Some("cell-editor-json-toggle-$/account")
                && e.focused));
            runtime.key(rune::KeyEvent {
                key: rune::Key::Text(" ".into()),
                mods: rune::Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
            assert!(
                runtime
                    .state
                    .model
                    .collapsed_json_paths
                    .contains("$/account"),
                "Space collapses the focused disclosure"
            );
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
            tree_test_view,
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
            tree_test_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        text_runtime.frame(0.0);
        click_host_button(&mut text_runtime, "Set SQL NULL");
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
            tree_test_view,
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
}
