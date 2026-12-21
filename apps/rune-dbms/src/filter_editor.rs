//! Reusable, retained filter editor state for Rune hosts.
//!
//! Text edits stay local to this model until Apply. The host receives typed
//! FFI filter inputs only at explicit Apply/Clear boundaries and owns worker
//! dispatch, page installation, and any timestamp/local-time conversion.

use my_dbms_ffi::{TableColumnRecord, TableFilterInput, TableFilterOperator};
use rune::TextEdit;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FILTER_ROW_ID: AtomicU64 = AtomicU64::new(1);

/// Defensive cap on draft filter rows. The session already bounds tables per tab,
/// but a row is cheap and repeated "Add filter" clicks must not grow memory freely.
pub const MAX_FILTER_ROWS: usize = 32;
/// Matches the connector's per-value limit so a draft never exceeds what Apply accepts.
pub const MAX_FILTER_VALUE_CHARS: usize = 4096;

/// Truncate a draft to at most `MAX_FILTER_VALUE_CHARS` characters, on a char boundary.
fn cap_value_chars(value: &mut String) {
    if value.chars().count() <= MAX_FILTER_VALUE_CHARS {
        return;
    }
    let byte = value
        .char_indices()
        .nth(MAX_FILTER_VALUE_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(value.len());
    value.truncate(byte);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterOperator {
    Contains,
    DoesNotContain,
    StartsWith,
    DoesNotStartWith,
    EndsWith,
    DoesNotEndWith,
    MatchesRegex,
    DoesNotMatchRegex,
    Equal,
    NotEqual,
    InList,
    NotInList,
    GreaterThan,
    GreaterOrEqual,
    LessThan,
    LessOrEqual,
    Between,
    NotBetween,
    IsEmpty,
    IsNotEmpty,
    IsTrue,
    IsFalse,
    JsonContains,
    JsonDoesNotContain,
    HasJsonPath,
    DoesNotHaveJsonPath,
    IsNull,
    IsNotNull,
}

impl FilterOperator {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "Contains",
            Self::DoesNotContain => "Does not contain",
            Self::StartsWith => "Starts with",
            Self::DoesNotStartWith => "Does not start with",
            Self::EndsWith => "Ends with",
            Self::DoesNotEndWith => "Does not end with",
            Self::MatchesRegex => "Matches regular expression",
            Self::DoesNotMatchRegex => "Does not match regular expression",
            Self::Equal => "Equals",
            Self::NotEqual => "Does not equal",
            Self::InList => "In list",
            Self::NotInList => "Not in list",
            Self::GreaterThan => "Greater than",
            Self::GreaterOrEqual => "Greater than or equal",
            Self::LessThan => "Less than",
            Self::LessOrEqual => "Less than or equal",
            Self::Between => "Between",
            Self::NotBetween => "Not between",
            Self::IsEmpty => "Is empty",
            Self::IsNotEmpty => "Is not empty",
            Self::IsTrue => "Is true",
            Self::IsFalse => "Is false",
            Self::JsonContains => "Contains JSON value",
            Self::JsonDoesNotContain => "Does not contain JSON value",
            Self::HasJsonPath => "Has JSON path",
            Self::DoesNotHaveJsonPath => "Does not have JSON path",
            Self::IsNull => "Is null",
            Self::IsNotNull => "Is not null",
        }
    }
    pub fn requires_value(self) -> bool {
        !matches!(
            self,
            Self::IsNull
                | Self::IsNotNull
                | Self::IsEmpty
                | Self::IsNotEmpty
                | Self::IsTrue
                | Self::IsFalse
        )
    }
    pub fn requires_second_value(self) -> bool {
        matches!(self, Self::Between | Self::NotBetween)
    }
    fn ffi(self) -> TableFilterOperator {
        match self {
            Self::Contains => TableFilterOperator::Contains,
            Self::DoesNotContain => TableFilterOperator::DoesNotContain,
            Self::StartsWith => TableFilterOperator::StartsWith,
            Self::DoesNotStartWith => TableFilterOperator::DoesNotStartWith,
            Self::EndsWith => TableFilterOperator::EndsWith,
            Self::DoesNotEndWith => TableFilterOperator::DoesNotEndWith,
            Self::MatchesRegex => TableFilterOperator::MatchesRegex,
            Self::DoesNotMatchRegex => TableFilterOperator::DoesNotMatchRegex,
            Self::Equal => TableFilterOperator::Equal,
            Self::NotEqual => TableFilterOperator::NotEqual,
            Self::InList => TableFilterOperator::In,
            Self::NotInList => TableFilterOperator::NotIn,
            Self::GreaterThan => TableFilterOperator::GreaterThan,
            Self::GreaterOrEqual => TableFilterOperator::GreaterOrEqual,
            Self::LessThan => TableFilterOperator::LessThan,
            Self::LessOrEqual => TableFilterOperator::LessOrEqual,
            Self::Between => TableFilterOperator::Between,
            Self::NotBetween => TableFilterOperator::NotBetween,
            Self::IsEmpty => TableFilterOperator::IsEmpty,
            Self::IsNotEmpty => TableFilterOperator::IsNotEmpty,
            Self::IsTrue => TableFilterOperator::IsTrue,
            Self::IsFalse => TableFilterOperator::IsFalse,
            Self::JsonContains => TableFilterOperator::JsonContains,
            Self::JsonDoesNotContain => TableFilterOperator::JsonDoesNotContain,
            Self::HasJsonPath => TableFilterOperator::HasJsonPath,
            Self::DoesNotHaveJsonPath => TableFilterOperator::DoesNotHaveJsonPath,
            Self::IsNull => TableFilterOperator::IsNull,
            Self::IsNotNull => TableFilterOperator::IsNotNull,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterValidationError {
    MissingColumn,
    UnsupportedOperator,
    MissingValue,
    MissingSecondValue,
}
impl FilterValidationError {
    pub fn message(self) -> &'static str {
        match self {
            Self::MissingColumn => "Choose a column to filter.",
            Self::UnsupportedOperator => "Choose an operator supported by this column.",
            Self::MissingValue => "Enter a filter value.",
            Self::MissingSecondValue => "Enter both range values.",
        }
    }
}

pub struct FilterRow {
    pub id: u64,
    pub enabled: bool,
    pub column: String,
    pub operator: FilterOperator,
    /// Committed value shown when no local edit is active.
    pub value: String,
    pub second_value: String,
    /// Rune-owned edit buffers; keystrokes never produce host effects.
    pub value_edit: TextEdit,
    pub second_value_edit: TextEdit,
    pub value_draft: Option<String>,
    pub second_value_draft: Option<String>,
    pub column_open: bool,
    pub operator_open: bool,
    /// Type-ahead buffers for the closed column and operator pickers. They
    /// accumulate printable keys until an arrow, a choice or Escape resets them.
    pub column_typed: String,
    pub operator_typed: String,
}

/// Small, cloneable draft payload retained with the bounded per-table UI
/// session. It deliberately excludes Rune edit controls and popup state.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterRowDraft {
    pub enabled: bool,
    pub column: String,
    pub operator: FilterOperator,
    pub value: String,
    pub second_value: String,
}

impl FilterRow {
    pub(crate) fn new(
        column: String,
        operator: FilterOperator,
        enabled: bool,
        value: String,
        second: String,
    ) -> Self {
        Self {
            id: NEXT_FILTER_ROW_ID.fetch_add(1, Ordering::Relaxed),
            enabled,
            column,
            operator,
            value_edit: TextEdit::new(value.clone()),
            second_value_edit: TextEdit::new(second.clone()),
            value,
            second_value: second,
            value_draft: None,
            second_value_draft: None,
            column_open: false,
            operator_open: false,
            column_typed: String::new(),
            operator_typed: String::new(),
        }
    }
    pub fn displayed_value(&self) -> &str {
        self.value_draft.as_deref().unwrap_or(&self.value)
    }
    pub fn displayed_second_value(&self) -> &str {
        self.second_value_draft
            .as_deref()
            .unwrap_or(&self.second_value)
    }
    /// Cap the live Rune edit buffer to the connector limit and clamp the caret
    /// back inside it. Call from the field's change handler so keystrokes and
    /// pastes cannot grow the buffer without bound.
    pub fn cap_value_edit(&mut self, second: bool) -> String {
        let edit = if second {
            &mut self.second_value_edit
        } else {
            &mut self.value_edit
        };
        cap_value_chars(&mut edit.text);
        let len = edit.text.len();
        if edit.anchor > len || edit.focus > len {
            edit.set_caret(len);
        }
        edit.text.clone()
    }
}

#[derive(Default)]
pub struct FilterEditorModel {
    pub rows: Vec<FilterRow>,
    pub applied: Vec<TableFilterInput>,
    pub validation: Option<FilterValidationError>,
    pub selected_row: Option<u64>,
    /// Memo for the per-frame draft probe behind the Apply label. Interior
    /// mutability keeps the editor view a pure function of the model.
    prepared_draft: RefCell<PreparedDraftCache>,
}

/// Last draft-matches-applied answer plus the exact inputs it was computed
/// from. `rows`, `applied` and the column catalog are all publicly mutable, so
/// the key is a fingerprint of their current contents rather than a counter
/// that a missed mutation could leave stale.
#[derive(Default)]
struct PreparedDraftCache {
    fingerprint: u64,
    applied: Vec<TableFilterInput>,
    matches: Option<bool>,
}

/// One applied filter as shown in the collapsed chip bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedFilterChip {
    /// Position in [`FilterEditorModel::applied`], so the chip's × removes
    /// exactly the filter it shows.
    pub index: usize,
    pub label: String,
    /// A filter whose draft row was disabled is shown dimmed, not hidden.
    pub enabled: bool,
}

/// Emitted only by Apply, Clear, or a refresh with an invalid draft; the host
/// must schedule any engine work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterEditorEffect {
    Apply(Vec<TableFilterInput>),
    Clear,
    /// Reload the current page without changing the applied filters or the
    /// validation message. Mirrors Swift's refresh falling back to the last
    /// applied filters while keeping an invalid draft on screen.
    Refresh,
}

impl FilterEditorModel {
    /// One chip per applied filter, in applied order. A chip is dimmed when
    /// the draft row that represents it has been disabled since Apply.
    pub fn applied_chips(&self) -> Vec<AppliedFilterChip> {
        self.applied
            .iter()
            .enumerate()
            .map(|(index, filter)| {
                let operator = from_ffi(filter.operator);
                let mut label = format!("{} {}", filter.column, operator.label());
                if let Some(value) = filter.value.as_deref().filter(|value| !value.is_empty()) {
                    label.push(' ');
                    label.push_str(value);
                }
                if let Some(second) = filter
                    .second_value
                    .as_deref()
                    .filter(|value| !value.is_empty())
                {
                    label.push_str(" – ");
                    label.push_str(second);
                }
                let enabled = self
                    .rows
                    .iter()
                    .find(|row| row.column == filter.column && row.operator == operator)
                    .is_none_or(|row| row.enabled);
                AppliedFilterChip {
                    index,
                    label,
                    enabled,
                }
            })
            .collect()
    }

    /// Drop one applied filter and its draft row. The caller dispatches the
    /// remaining applied list so the page refetches without it.
    pub fn remove_applied(
        &mut self,
        index: usize,
        columns: &[TableColumnRecord],
    ) -> Option<TableFilterInput> {
        if index >= self.applied.len() {
            return None;
        }
        let removed = self.applied.remove(index);
        let operator = from_ffi(removed.operator);
        if let Some(position) = self
            .rows
            .iter()
            .position(|row| row.column == removed.column && row.operator == operator)
        {
            self.rows.remove(position);
        }
        if self.rows.is_empty() {
            self.reset_default(columns);
        } else {
            self.selected_row = self.rows.first().map(|row| row.id);
        }
        self.validation = None;
        Some(removed)
    }

    pub fn draft_rows(&self) -> Vec<FilterRowDraft> {
        self.rows
            .iter()
            .map(|row| FilterRowDraft {
                enabled: row.enabled,
                column: row.column.clone(),
                operator: row.operator,
                value: row.displayed_value().to_owned(),
                second_value: row.displayed_second_value().to_owned(),
            })
            .collect()
    }

    pub fn restore(
        &mut self,
        columns: &[TableColumnRecord],
        filters: &[TableFilterInput],
        drafts: &[FilterRowDraft],
    ) {
        self.applied = filters.to_vec();
        if !drafts.is_empty() {
            self.rows = drafts
                .iter()
                .map(|draft| {
                    FilterRow::new(
                        draft.column.clone(),
                        draft.operator,
                        draft.enabled,
                        draft.value.clone(),
                        draft.second_value.clone(),
                    )
                })
                .collect();
            self.selected_row = self
                .rows
                .iter()
                .find(|r| r.enabled)
                .or_else(|| self.rows.first())
                .map(|r| r.id);
            self.validation = None;
        } else {
            self.install_applied(columns, filters);
        }
    }

    /// Move focus to the selected row's value field after a page install. The
    /// caller gates this so an open modal or another focused text surface keeps
    /// its own keyboard. Returns false when there is no row to focus.
    pub fn focus_selected_row(&mut self) -> bool {
        let Some(id) = self.selected_row else {
            return false;
        };
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return false;
        };
        let edit = &mut row.value_edit;
        let end = edit.text.len();
        edit.focused = true;
        edit.anchor = end;
        edit.focus = end;
        true
    }

    /// Focus the first row that takes a value, skipping no-value operators and
    /// disabled rows; fall back to the first row. Returns false with no rows.
    pub fn focus_first_value(&mut self) -> bool {
        let index = self
            .rows
            .iter()
            .position(|row| row.enabled && row.operator.requires_value())
            .unwrap_or(0);
        let Some(row) = self.rows.get_mut(index) else {
            return false;
        };
        let id = row.id;
        let end = row.value_edit.text.len();
        row.value_edit.focused = true;
        row.value_edit.anchor = end;
        row.value_edit.focus = end;
        self.selected_row = Some(id);
        true
    }

    pub fn install_applied(&mut self, columns: &[TableColumnRecord], filters: &[TableFilterInput]) {
        self.applied = filters.to_vec();
        let rebuilt = filters
            .iter()
            .map(|f| {
                FilterRow::new(
                    f.column.clone(),
                    from_ffi(f.operator),
                    true,
                    f.value.clone().unwrap_or_default(),
                    f.second_value.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        if self.rows.iter().map(row_key).collect::<Vec<_>>()
            != rebuilt.iter().map(row_key).collect::<Vec<_>>()
        {
            self.rows = rebuilt;
        }
        self.selected_row = self
            .rows
            .first()
            .filter(|r| !r.operator.requires_value() || !r.value.is_empty())
            .map(|r| r.id);
        if self.rows.is_empty() {
            self.reset_default(columns);
        }
        self.validation = None;
    }
    pub fn reset_default(&mut self, columns: &[TableColumnRecord]) {
        self.rows.clear();
        if let Some(c) = columns
            .iter()
            .find(|c| c.column_key == "PRI")
            .or_else(|| columns.first())
        {
            let ops = available_operators(Some(c));
            let op = if ops.contains(&FilterOperator::Equal) {
                FilterOperator::Equal
            } else {
                ops.first().copied().unwrap_or(FilterOperator::Equal)
            };
            self.rows.push(FilterRow::new(
                c.name.clone(),
                op,
                false,
                String::new(),
                String::new(),
            ));
        }
        self.selected_row = self.rows.first().map(|r| r.id);
        self.validation = None;
    }
    pub fn can_add_row(&self) -> bool {
        self.rows.len() < MAX_FILTER_ROWS
    }
    pub fn add_row(&mut self, columns: &[TableColumnRecord]) {
        if !self.can_add_row() {
            return;
        }
        let c = columns
            .iter()
            .find(|c| !self.rows.iter().any(|r| r.column == c.name))
            .or_else(|| columns.first());
        if let Some(c) = c {
            let ops = available_operators(Some(c));
            let op = if ops.contains(&FilterOperator::Equal) {
                FilterOperator::Equal
            } else {
                ops.first().copied().unwrap_or(FilterOperator::Equal)
            };
            let row = FilterRow::new(c.name.clone(), op, true, String::new(), String::new());
            self.selected_row = Some(row.id);
            self.rows.push(row);
        } else {
            let row = FilterRow::new(
                String::new(),
                FilterOperator::Equal,
                false,
                String::new(),
                String::new(),
            );
            self.selected_row = Some(row.id);
            self.rows.push(row);
        }
        self.validation = None;
    }
    pub fn remove_row(&mut self, id: u64, columns: &[TableColumnRecord]) {
        let _ = columns;
        self.rows.retain(|r| r.id != id);
        if self.selected_row == Some(id) {
            self.selected_row = self.rows.last().map(|r| r.id);
        }
        self.validation = None;
    }
    pub fn set_enabled(&mut self, id: u64, enabled: bool) {
        self.selected_row = Some(id);
        if let Some(r) = self.row_mut(id) {
            r.enabled = enabled && !r.column.is_empty();
        }
        self.validation = None;
    }
    pub fn set_all_enabled(&mut self, enabled: bool) {
        for r in &mut self.rows {
            r.enabled = enabled && !r.column.is_empty();
        }
        self.validation = None;
    }
    pub fn set_column(&mut self, id: u64, column: String, columns: &[TableColumnRecord]) {
        self.selected_row = Some(id);
        if let Some(r) = self.row_mut(id) {
            r.column = column.clone();
            r.enabled = !column.is_empty();
            let ops = available_operators(columns.iter().find(|c| c.name == column));
            if !ops.contains(&r.operator) {
                r.operator = default_operator(&ops);
                r.clear_values();
            }
        }
        self.validation = None;
    }
    pub fn set_operator(&mut self, id: u64, operator: FilterOperator) {
        self.selected_row = Some(id);
        if let Some(r) = self.row_mut(id) {
            r.operator = operator;
            r.enabled = !r.column.is_empty();
            if !operator.requires_value() {
                r.clear_values()
            } else if !operator.requires_second_value() {
                r.clear_second()
            }
        }
        self.validation = None;
    }

    /// Cycle the row's column through the catalog, wrapping at either end.
    /// Clears any type-ahead so the next typed key starts a fresh match.
    pub fn cycle_column(&mut self, id: u64, forward: bool, columns: &[TableColumnRecord]) -> bool {
        if columns.is_empty() {
            return false;
        }
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return false;
        };
        row.column_typed.clear();
        let current = columns
            .iter()
            .position(|column| column.name == row.column)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % columns.len()
        } else {
            (current + columns.len() - 1) % columns.len()
        };
        let name = columns[next].name.clone();
        self.set_column(id, name, columns);
        true
    }

    /// Extend the column type-ahead with one typed character and select the
    /// first catalog name that starts with the accumulated prefix.
    pub fn type_column(&mut self, id: u64, typed: &str, columns: &[TableColumnRecord]) -> bool {
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return false;
        };
        row.column_typed.push_str(typed);
        let prefix = row.column_typed.to_lowercase();
        let Some(name) = columns
            .iter()
            .find(|column| column.name.to_lowercase().starts_with(&prefix))
            .map(|column| column.name.clone())
        else {
            return false;
        };
        self.set_column(id, name, columns);
        true
    }

    /// Pop one character from the column type-ahead. The chosen column stays.
    pub fn backspace_column_typeahead(&mut self, id: u64) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.column_typed.pop();
        }
    }

    /// Cycle the row's operator through the ones this column supports.
    pub fn cycle_operator(
        &mut self,
        id: u64,
        forward: bool,
        columns: &[TableColumnRecord],
    ) -> bool {
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return false;
        };
        row.operator_typed.clear();
        let column = row.column.clone();
        let operators = available_operators(columns.iter().find(|c| c.name == column));
        if operators.is_empty() {
            return false;
        }
        let current = operators
            .iter()
            .position(|operator| *operator == row.operator)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % operators.len()
        } else {
            (current + operators.len() - 1) % operators.len()
        };
        self.set_operator(id, operators[next]);
        true
    }

    /// Extend the operator type-ahead and select the first supported operator
    /// whose label starts with the accumulated prefix.
    pub fn type_operator(&mut self, id: u64, typed: &str, columns: &[TableColumnRecord]) -> bool {
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return false;
        };
        row.operator_typed.push_str(typed);
        let prefix = row.operator_typed.to_lowercase();
        let column = row.column.clone();
        let Some(operator) = available_operators(columns.iter().find(|c| c.name == column))
            .into_iter()
            .find(|operator| operator.label().to_lowercase().starts_with(&prefix))
        else {
            return false;
        };
        self.set_operator(id, operator);
        true
    }

    /// Pop one character from the operator type-ahead. The chosen operator stays.
    pub fn backspace_operator_typeahead(&mut self, id: u64) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.operator_typed.pop();
        }
    }

    pub fn edit_value(&mut self, id: u64, second: bool, value: String) {
        self.selected_row = Some(id);
        if let Some(r) = self.row_mut(id) {
            let mut value = value;
            cap_value_chars(&mut value);
            if second {
                r.second_value_draft = Some(value);
                r.enabled = !r.column.is_empty();
            } else {
                r.enabled = !r.column.is_empty() && !value.is_empty();
                r.value_draft = Some(value);
            }
        }
        self.validation = None;
    }
    pub fn row(&self, id: u64) -> Option<&FilterRow> {
        self.rows.iter().find(|r| r.id == id)
    }
    pub fn row_mut(&mut self, id: u64) -> Option<&mut FilterRow> {
        self.rows.iter_mut().find(|r| r.id == id)
    }
    /// Whether [`Self::prepare`] would return exactly the applied filters,
    /// memoized until the draft rows, the applied filters, the column catalog
    /// or `conversion_revision` change. The view asks this every frame only to
    /// decide the Apply label, so the full conversion of every row must not
    /// rerun when nothing moved.
    pub fn draft_matches_applied(
        &self,
        columns: &[TableColumnRecord],
        conversion_revision: u64,
        convert: impl Fn(&str, &str) -> String,
    ) -> bool {
        let fingerprint = self.draft_fingerprint(columns, conversion_revision);
        {
            let cache = self.prepared_draft.borrow();
            if cache.fingerprint == fingerprint && cache.applied == self.applied {
                if let Some(matches) = cache.matches {
                    return matches;
                }
            }
        }
        let matches = self
            .prepare(columns, convert)
            .is_ok_and(|filters| filters == self.applied);
        *self.prepared_draft.borrow_mut() = PreparedDraftCache {
            fingerprint,
            applied: self.applied.clone(),
            matches: Some(matches),
        };
        matches
    }

    fn draft_fingerprint(&self, columns: &[TableColumnRecord], conversion_revision: u64) -> u64 {
        let mut hasher = DefaultHasher::new();
        columns.as_ptr().hash(&mut hasher);
        columns.len().hash(&mut hasher);
        conversion_revision.hash(&mut hasher);
        for row in &self.rows {
            row.id.hash(&mut hasher);
            row.enabled.hash(&mut hasher);
            row.column.hash(&mut hasher);
            row.operator.label().hash(&mut hasher);
            row.displayed_value().hash(&mut hasher);
            row.displayed_second_value().hash(&mut hasher);
        }
        hasher.finish()
    }

    pub fn prepare(
        &self,
        columns: &[TableColumnRecord],
        convert: impl Fn(&str, &str) -> String,
    ) -> Result<Vec<TableFilterInput>, FilterValidationError> {
        let mut out = Vec::new();
        for r in self.rows.iter().filter(|r| r.enabled) {
            if r.column.is_empty() {
                return Err(FilterValidationError::MissingColumn);
            }
            let column = columns.iter().find(|c| c.name == r.column);
            let ops = available_operators(column);
            if !ops.contains(&r.operator) {
                return Err(FilterValidationError::UnsupportedOperator);
            }
            let exact = preserves_typed_value(r.operator, column);
            let raw = r.displayed_value();
            let second = r.displayed_second_value();
            let missing = |value: &str| {
                if exact {
                    value.is_empty()
                } else {
                    value.trim().is_empty()
                }
            };
            if r.operator.requires_value() && missing(raw) {
                return Err(FilterValidationError::MissingValue);
            }
            if r.operator.requires_second_value() && missing(second) {
                return Err(FilterValidationError::MissingSecondValue);
            }
            let convert_value = |value: &str| {
                if exact {
                    value.to_owned()
                } else {
                    convert(&r.column, value.trim())
                }
            };
            let value = if matches!(
                r.operator,
                FilterOperator::InList | FilterOperator::NotInList
            ) {
                raw.split(',')
                    .map(|x| convert(&r.column, x.trim()))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else if r.operator.requires_value() {
                convert_value(raw)
            } else {
                String::new()
            };
            let second_value = if r.operator.requires_second_value() {
                convert_value(second)
            } else {
                String::new()
            };
            out.push(TableFilterInput {
                column: r.column.clone(),
                operator: r.operator.ffi(),
                value: r.operator.requires_value().then_some(value),
                second_value: r.operator.requires_second_value().then_some(second_value),
            });
        }
        Ok(out)
    }
    pub fn mark_applied(&mut self, filters: Vec<TableFilterInput>) {
        self.applied = filters;
        for r in &mut self.rows {
            if let Some(v) = r.value_draft.take() {
                r.value = v;
            }
            if let Some(v) = r.second_value_draft.take() {
                r.second_value = v;
            }
        }
        self.validation = None;
    }
}
impl FilterRow {
    fn clear_values(&mut self) {
        self.value.clear();
        self.value_edit = TextEdit::new("");
        self.value_draft = None;
        self.clear_second();
    }
    fn clear_second(&mut self) {
        self.second_value.clear();
        self.second_value_edit = TextEdit::new("");
        self.second_value_draft = None;
    }
}
fn row_key(r: &FilterRow) -> (bool, String, FilterOperator, String, String) {
    (
        r.enabled,
        r.column.clone(),
        r.operator,
        r.value.clone(),
        r.second_value.clone(),
    )
}

/// Text-style predicates bind exactly what was typed: no trimming, no
/// timestamp canonicalization, and no case changes. Case and collation remain
/// the server's concern. Numeric and date predicates keep their conversion.
fn preserves_typed_value(operator: FilterOperator, column: Option<&TableColumnRecord>) -> bool {
    use FilterOperator::*;
    if matches!(
        operator,
        Contains
            | DoesNotContain
            | StartsWith
            | DoesNotStartWith
            | EndsWith
            | DoesNotEndWith
            | MatchesRegex
            | DoesNotMatchRegex
    ) {
        return true;
    }
    if !matches!(operator, Equal | NotEqual) {
        return false;
    }
    let Some(c) = column else {
        return false;
    };
    let t = c.data_type.to_lowercase();
    !(t == "bool"
        || t == "boolean"
        || t.starts_with("tinyint(1)")
        || [
            "int",
            "decimal",
            "numeric",
            "float",
            "double",
            "real",
            "date",
            "time",
            "year",
            "bit",
            "binary",
            "blob",
            "geometry",
            "point",
            "linestring",
            "polygon",
        ]
        .iter()
        .any(|x| t.contains(x)))
}

pub fn available_operators(column: Option<&TableColumnRecord>) -> Vec<FilterOperator> {
    use FilterOperator::*;
    let Some(c) = column else {
        return vec![Equal, NotEqual, InList, NotInList, IsNull, IsNotNull];
    };
    let t = c.data_type.to_lowercase();
    let nulls = if c.nullable {
        vec![IsNull, IsNotNull]
    } else {
        vec![]
    };
    let mut v = if t == "bool" || t == "boolean" || t.starts_with("tinyint(1)") {
        vec![IsTrue, IsFalse, Equal, NotEqual]
    } else if [
        "int", "decimal", "numeric", "float", "double", "real", "date", "time", "year", "bit",
    ]
    .iter()
    .any(|x| t.contains(x))
    {
        vec![
            Equal,
            NotEqual,
            InList,
            NotInList,
            GreaterThan,
            GreaterOrEqual,
            LessThan,
            LessOrEqual,
            Between,
            NotBetween,
        ]
    } else if [
        "binary",
        "blob",
        "geometry",
        "point",
        "linestring",
        "polygon",
    ]
    .iter()
    .any(|x| t.contains(x))
    {
        vec![Equal, NotEqual, InList, NotInList]
    } else {
        vec![
            Contains,
            DoesNotContain,
            StartsWith,
            DoesNotStartWith,
            EndsWith,
            DoesNotEndWith,
            Equal,
            NotEqual,
            InList,
            NotInList,
            MatchesRegex,
            DoesNotMatchRegex,
            IsEmpty,
            IsNotEmpty,
        ]
    };
    v.extend(nulls);
    if t == "json" {
        // Plain substring operators come first for JSON columns too. The
        // JSON-specific operators remain available, but as last options.
        v.extend([
            JsonContains,
            JsonDoesNotContain,
            HasJsonPath,
            DoesNotHaveJsonPath,
        ]);
    }
    v
}
fn default_operator(ops: &[FilterOperator]) -> FilterOperator {
    if ops.contains(&FilterOperator::Equal) {
        FilterOperator::Equal
    } else {
        ops.first().copied().unwrap_or(FilterOperator::Equal)
    }
}
fn from_ffi(v: TableFilterOperator) -> FilterOperator {
    use FilterOperator::*;
    match v {
        TableFilterOperator::Contains => Contains,
        TableFilterOperator::DoesNotContain => DoesNotContain,
        TableFilterOperator::StartsWith => StartsWith,
        TableFilterOperator::DoesNotStartWith => DoesNotStartWith,
        TableFilterOperator::EndsWith => EndsWith,
        TableFilterOperator::DoesNotEndWith => DoesNotEndWith,
        TableFilterOperator::MatchesRegex => MatchesRegex,
        TableFilterOperator::DoesNotMatchRegex => DoesNotMatchRegex,
        TableFilterOperator::Equal => Equal,
        TableFilterOperator::NotEqual => NotEqual,
        TableFilterOperator::In => InList,
        TableFilterOperator::NotIn => NotInList,
        TableFilterOperator::GreaterThan => GreaterThan,
        TableFilterOperator::GreaterOrEqual => GreaterOrEqual,
        TableFilterOperator::LessThan => LessThan,
        TableFilterOperator::LessOrEqual => LessOrEqual,
        TableFilterOperator::Between => Between,
        TableFilterOperator::NotBetween => NotBetween,
        TableFilterOperator::IsEmpty => IsEmpty,
        TableFilterOperator::IsNotEmpty => IsNotEmpty,
        TableFilterOperator::IsTrue => IsTrue,
        TableFilterOperator::IsFalse => IsFalse,
        TableFilterOperator::JsonContains => JsonContains,
        TableFilterOperator::JsonDoesNotContain => JsonDoesNotContain,
        TableFilterOperator::HasJsonPath => HasJsonPath,
        TableFilterOperator::DoesNotHaveJsonPath => DoesNotHaveJsonPath,
        TableFilterOperator::IsNull => IsNull,
        TableFilterOperator::IsNotNull => IsNotNull,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn col(name: &str, ty: &str, nullable: bool, key: &str) -> TableColumnRecord {
        TableColumnRecord {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            column_key: key.into(),
            is_auto_increment: false,
        }
    }
    #[test]
    fn swift_operator_choices_and_defaults_are_preserved() {
        assert_eq!(
            available_operators(Some(&col("n", "decimal(8,2)", true, ""))),
            vec![
                FilterOperator::Equal,
                FilterOperator::NotEqual,
                FilterOperator::InList,
                FilterOperator::NotInList,
                FilterOperator::GreaterThan,
                FilterOperator::GreaterOrEqual,
                FilterOperator::LessThan,
                FilterOperator::LessOrEqual,
                FilterOperator::Between,
                FilterOperator::NotBetween,
                FilterOperator::IsNull,
                FilterOperator::IsNotNull
            ]
        );
        assert_eq!(
            available_operators(Some(&col("b", "tinyint(1)", false, "")))[0],
            FilterOperator::IsTrue
        );
    }

    #[test]
    fn json_columns_offer_text_operators_first_and_json_operators_last() {
        let expected_text_and_general = vec![
            FilterOperator::Contains,
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
            FilterOperator::Equal,
            FilterOperator::NotEqual,
            FilterOperator::InList,
            FilterOperator::NotInList,
            FilterOperator::MatchesRegex,
            FilterOperator::DoesNotMatchRegex,
            FilterOperator::IsEmpty,
            FilterOperator::IsNotEmpty,
            FilterOperator::IsNull,
            FilterOperator::IsNotNull,
        ];
        let json_operators = [
            FilterOperator::JsonContains,
            FilterOperator::JsonDoesNotContain,
            FilterOperator::HasJsonPath,
            FilterOperator::DoesNotHaveJsonPath,
        ];

        for data_type in ["json", "JSON"] {
            let ops = available_operators(Some(&col("payload", data_type, true, "")));
            assert_eq!(
                &ops[..expected_text_and_general.len()],
                &expected_text_and_general[..],
                "substring operators precede every JSON-specific operator for {data_type}"
            );
            assert_eq!(
                &ops[expected_text_and_general.len()..],
                &json_operators,
                "JSON-specific operators are the last options for {data_type}"
            );
        }
    }

    #[test]
    fn string_like_columns_offer_substring_operators_in_a_fixed_order() {
        let expected = vec![
            FilterOperator::Contains,
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
            FilterOperator::Equal,
            FilterOperator::NotEqual,
            FilterOperator::InList,
            FilterOperator::NotInList,
            FilterOperator::MatchesRegex,
            FilterOperator::DoesNotMatchRegex,
            FilterOperator::IsEmpty,
            FilterOperator::IsNotEmpty,
        ];
        for data_type in ["text", "longtext", "mediumtext", "varchar(255)", "char(8)"] {
            let ops = available_operators(Some(&col("note", data_type, false, "")));
            assert_eq!(
                ops, expected,
                "exact ordering for string-like type {data_type}"
            );
        }
    }

    #[test]
    fn prepare_preserves_the_exact_typed_text_for_substring_operators() {
        let cols = vec![
            col("payload", "json", true, ""),
            col("note", "longtext", true, ""),
        ];
        let typed = "  key: \"value\"  ";
        for operator in [
            FilterOperator::Contains,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotContain,
            FilterOperator::DoesNotEndWith,
        ] {
            let mut m = FilterEditorModel::default();
            m.rows.push(FilterRow::new(
                "payload".into(),
                operator,
                true,
                typed.into(),
                String::new(),
            ));
            let filters = m
                .prepare(&cols, |_, value| format!("reformatted:{value}"))
                .unwrap();
            assert_eq!(
                filters[0].value.as_deref(),
                Some(typed),
                "{operator:?} binds the typed bytes exactly, including spaces, quotes and colon"
            );
        }

        let mut text_equal = FilterEditorModel::default();
        text_equal.rows.push(FilterRow::new(
            "note".into(),
            FilterOperator::Equal,
            true,
            typed.into(),
            String::new(),
        ));
        let filters = text_equal
            .prepare(&cols, |_, value| format!("reformatted:{value}"))
            .unwrap();
        assert_eq!(filters[0].value.as_deref(), Some(typed));
    }

    #[test]
    fn prepare_accepts_spaces_only_for_contains_but_still_rejects_numeric_blank_values() {
        let cols = vec![col("payload", "json", true, ""), col("n", "int", false, "")];
        let mut contains = FilterEditorModel::default();
        contains.rows.push(FilterRow::new(
            "payload".into(),
            FilterOperator::Contains,
            true,
            "   ".into(),
            String::new(),
        ));
        let filters = contains
            .prepare(&cols, |_, value| value.to_owned())
            .unwrap();
        assert_eq!(filters[0].value.as_deref(), Some("   "));

        let mut numeric = FilterEditorModel::default();
        numeric.rows.push(FilterRow::new(
            "n".into(),
            FilterOperator::Equal,
            true,
            "   ".into(),
            String::new(),
        ));
        assert_eq!(
            numeric.prepare(&cols, |_, value| value.to_owned()),
            Err(FilterValidationError::MissingValue)
        );
    }

    #[test]
    fn draft_matches_applied_memoizes_until_an_input_changes() {
        let cols = vec![
            col("id", "int", false, "PRI"),
            col("note", "varchar", true, ""),
        ];
        let convert = |_: &str, value: &str| value.to_owned();
        let mut m = FilterEditorModel::default();
        m.reset_default(&cols);
        let id = m.rows[0].id;
        m.set_enabled(id, true);
        m.edit_value(id, false, "7".into());

        assert!(!m.draft_matches_applied(&cols, 0, convert));
        let (matches, allocations) =
            crate::test_alloc::count(|| m.draft_matches_applied(&cols, 0, convert));
        assert!(!matches);
        assert_eq!(allocations, 0, "an unchanged draft is not prepared again");

        // Each input of the probe invalidates the memo: draft text, conversion
        // context, and the applied filter list.
        m.edit_value(id, false, "8".into());
        let (_, allocations) =
            crate::test_alloc::count(|| m.draft_matches_applied(&cols, 0, convert));
        assert!(allocations > 0, "a changed draft is prepared again");
        let (_, allocations) =
            crate::test_alloc::count(|| m.draft_matches_applied(&cols, 1, convert));
        assert!(allocations > 0, "a changed conversion context invalidates");
        m.mark_applied(m.prepare(&cols, convert).unwrap());
        let (matches, allocations) =
            crate::test_alloc::count(|| m.draft_matches_applied(&cols, 1, convert));
        assert!(matches);
        assert!(allocations > 0, "changed applied filters invalidate");
    }

    #[test]
    fn defaults_add_remove_and_stable_install_match_swift_rules() {
        let cols = vec![
            col("id", "int", false, "PRI"),
            col("note", "varchar", true, ""),
        ];
        let mut m = FilterEditorModel::default();
        m.reset_default(&cols);
        assert_eq!(m.rows[0].column, "id");
        assert!(!m.rows[0].enabled);
        let id = m.rows[0].id;
        m.add_row(&cols);
        let second = m.rows[1].id;
        assert_ne!(id, second);
        m.remove_row(second, &cols);
        assert_eq!(m.rows[0].id, id);
        m.remove_row(id, &cols);
        assert!(
            m.rows.is_empty(),
            "removing the final row does not reseed the editor"
        );
        m.reset_default(&cols);
        assert_eq!(
            m.rows[0].column, "id",
            "Clear reseeds the primary-key default"
        );
    }
    #[test]
    fn changing_column_resets_only_an_operator_that_is_no_longer_supported() {
        let cols = vec![
            col("note", "varchar(255)", false, ""),
            col("amount", "decimal(8,2)", false, ""),
        ];
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "note".into(),
            FilterOperator::Contains,
            true,
            "x".into(),
            "stale".into(),
        ));
        let id = m.rows[0].id;
        m.set_column(id, "amount".into(), &cols);
        assert_eq!(m.rows[0].operator, FilterOperator::Equal);
        assert!(m.rows[0].value.is_empty() && m.rows[0].second_value.is_empty());
        m.set_operator(id, FilterOperator::Between);
        m.rows[0].value = "low".into();
        m.rows[0].second_value = "high".into();
        m.set_operator(id, FilterOperator::GreaterThan);
        assert_eq!(m.rows[0].value, "low");
        assert!(m.rows[0].second_value.is_empty());
    }
    #[test]
    fn apply_validates_enabled_rows_and_maps_optional_values() {
        let cols = vec![col("n", "int", false, "")];
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "n".into(),
            FilterOperator::Between,
            true,
            " 1 ".into(),
            " 9 ".into(),
        ));
        let out = m.prepare(&cols, |_, v| v.into()).unwrap();
        assert_eq!(out[0].value.as_deref(), Some("1"));
        assert_eq!(out[0].second_value.as_deref(), Some("9"));
        assert!(m.prepare(&cols, |_, v| v.into()).is_ok());
        m.rows[0].second_value_draft = Some("  ".into());
        assert_eq!(
            m.prepare(&cols, |_, v| v.into()),
            Err(FilterValidationError::MissingSecondValue)
        );
    }

    #[test]
    fn zero_one_and_two_value_rows_map_to_ordered_ffi_inputs_without_applying_drafts() {
        let cols = vec![
            col("email", "varchar(255)", true, ""),
            col("amount", "decimal(8,2)", false, ""),
        ];
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "email".into(),
            FilterOperator::IsNull,
            true,
            "ignored".into(),
            "ignored".into(),
        ));
        m.rows.push(FilterRow::new(
            "email".into(),
            FilterOperator::Contains,
            true,
            "  buyer  ".into(),
            String::new(),
        ));
        m.rows.push(FilterRow::new(
            "amount".into(),
            FilterOperator::Between,
            true,
            " 1 ".into(),
            " 9 ".into(),
        ));
        let before = m.applied.clone();
        let out = m.prepare(&cols, |_, v| v.to_owned()).unwrap();
        assert_eq!(out.len(), 3, "enabled rows preserve AND order");
        assert_eq!(out[0].value, None);
        assert_eq!(out[0].second_value, None);
        assert_eq!(
            out[1].value.as_deref(),
            Some("  buyer  "),
            "substring filters keep the value exactly as typed"
        );
        assert_eq!(out[1].second_value, None);
        assert_eq!(out[2].value.as_deref(), Some("1"));
        assert_eq!(out[2].second_value.as_deref(), Some("9"));
        assert_eq!(
            m.applied, before,
            "preparing a draft does not change applied filters"
        );
        m.mark_applied(out.clone());
        assert_eq!(m.applied, out);
    }
    #[test]
    fn conversion_is_injected_and_list_items_are_converted_individually() {
        let cols = vec![col("at", "datetime", false, "")];
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "at".into(),
            FilterOperator::InList,
            true,
            "a, b".into(),
            String::new(),
        ));
        let f = m.prepare(&cols, |_, v| format!("utc:{v}")).unwrap();
        assert_eq!(f[0].value.as_deref(), Some("utc:a, utc:b"));
    }

    #[test]
    fn prepare_rejects_missing_column_unsupported_operator_and_missing_value() {
        let cols = vec![col("n", "int", false, "")];

        let mut missing_column = FilterEditorModel::default();
        missing_column.rows.push(FilterRow::new(
            String::new(),
            FilterOperator::Equal,
            true,
            "x".into(),
            String::new(),
        ));
        assert_eq!(
            missing_column.prepare(&cols, |_, v| v.to_owned()),
            Err(FilterValidationError::MissingColumn)
        );

        let mut unsupported = FilterEditorModel::default();
        unsupported.rows.push(FilterRow::new(
            "n".into(),
            FilterOperator::Contains,
            true,
            "x".into(),
            String::new(),
        ));
        assert_eq!(
            unsupported.prepare(&cols, |_, v| v.to_owned()),
            Err(FilterValidationError::UnsupportedOperator)
        );

        let mut missing_value = FilterEditorModel::default();
        missing_value.rows.push(FilterRow::new(
            "n".into(),
            FilterOperator::Equal,
            true,
            String::new(),
            String::new(),
        ));
        assert_eq!(
            missing_value.prepare(&cols, |_, v| v.to_owned()),
            Err(FilterValidationError::MissingValue)
        );

        let mut missing_second = FilterEditorModel::default();
        missing_second.rows.push(FilterRow::new(
            "n".into(),
            FilterOperator::Between,
            true,
            "1".into(),
            String::new(),
        ));
        assert_eq!(
            missing_second.prepare(&cols, |_, v| v.to_owned()),
            Err(FilterValidationError::MissingSecondValue)
        );
    }

    #[test]
    fn applied_chips_label_filters_dim_disabled_rows_and_remove_their_row() {
        let cols = vec![
            col("id", "int", false, "PRI"),
            col("email", "varchar(255)", true, ""),
            col("amount", "decimal(8,2)", false, ""),
        ];
        let filters = vec![
            TableFilterInput {
                column: "email".into(),
                operator: TableFilterOperator::Equal,
                value: Some("a@b".into()),
                second_value: None,
            },
            TableFilterInput {
                column: "amount".into(),
                operator: TableFilterOperator::Between,
                value: Some("1".into()),
                second_value: Some("9".into()),
            },
        ];
        let mut m = FilterEditorModel::default();
        m.install_applied(&cols, &filters);
        let chips = m.applied_chips();
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].label, "email Equals a@b");
        assert_eq!(chips[1].label, "amount Between 1 – 9");
        assert!(chips.iter().all(|chip| chip.enabled));

        m.set_enabled(m.rows[0].id, false);
        assert!(!m.applied_chips()[0].enabled, "disabled row dims its chip");
        m.set_enabled(m.rows[0].id, true);

        let removed = m.remove_applied(0, &cols).expect("first applied filter");
        assert_eq!(removed.column, "email");
        assert_eq!(m.applied.len(), 1);
        assert!(
            m.rows.iter().all(|row| row.column != "email"),
            "the chip's draft row goes with it"
        );
        assert_eq!(m.applied_chips()[0].label, "amount Between 1 – 9");
    }

    #[test]
    fn add_row_stops_at_the_row_cap() {
        let cols = vec![col("id", "int", false, "PRI")];
        let mut m = FilterEditorModel::default();
        for _ in 0..MAX_FILTER_ROWS {
            assert!(m.can_add_row());
            m.add_row(&cols);
        }
        assert_eq!(m.rows.len(), MAX_FILTER_ROWS);
        assert!(!m.can_add_row());
        m.add_row(&cols);
        assert_eq!(
            m.rows.len(),
            MAX_FILTER_ROWS,
            "add_row is a no-op once the cap is reached"
        );
        m.remove_row(m.rows[0].id, &cols);
        assert!(m.can_add_row());
        m.add_row(&cols);
        assert_eq!(m.rows.len(), MAX_FILTER_ROWS);
    }

    #[test]
    fn draft_value_text_is_capped_on_edit() {
        let mut m = FilterEditorModel::default();
        let row = FilterRow::new(
            "note".into(),
            FilterOperator::Contains,
            true,
            String::new(),
            String::new(),
        );
        let id = row.id;
        m.rows.push(row);

        let ascii = "x".repeat(MAX_FILTER_VALUE_CHARS + 10);
        m.edit_value(id, false, ascii.clone());
        assert_eq!(
            m.rows[0].displayed_value().chars().count(),
            MAX_FILTER_VALUE_CHARS
        );
        m.edit_value(id, true, ascii);
        assert_eq!(
            m.rows[0].displayed_second_value().chars().count(),
            MAX_FILTER_VALUE_CHARS
        );

        let multibyte = "😀".repeat(MAX_FILTER_VALUE_CHARS + 10);
        m.edit_value(id, false, multibyte);
        assert_eq!(
            m.rows[0].displayed_value().chars().count(),
            MAX_FILTER_VALUE_CHARS,
            "cap is measured in characters and lands on a char boundary"
        );
    }

    #[test]
    fn value_edit_buffer_is_capped_and_caret_clamped() {
        let mut row = FilterRow::new(
            "note".into(),
            FilterOperator::Contains,
            true,
            String::new(),
            String::new(),
        );
        row.value_edit.text = "😀".repeat(MAX_FILTER_VALUE_CHARS + 5);
        let end = row.value_edit.text.len();
        row.value_edit.anchor = end;
        row.value_edit.focus = end;

        let capped = row.cap_value_edit(false);
        assert_eq!(capped.chars().count(), MAX_FILTER_VALUE_CHARS);
        assert_eq!(row.value_edit.text, capped);
        assert_eq!(
            row.value_edit.anchor,
            row.value_edit.text.len(),
            "caret is clamped back inside the truncated buffer"
        );
        assert_eq!(row.value_edit.focus, row.value_edit.text.len());
    }

    #[test]
    fn picker_typeahead_selects_prefix_matches_and_cycles_in_order() {
        let cols = vec![
            col("id", "int", false, "PRI"),
            col("email", "varchar(255)", true, ""),
            col("created_at", "datetime", false, ""),
        ];
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "email".into(),
            FilterOperator::Contains,
            true,
            String::new(),
            String::new(),
        ));
        let id = m.rows[0].id;

        assert!(m.type_operator(id, "s", &cols));
        assert_eq!(m.rows[0].operator, FilterOperator::StartsWith);
        assert!(m.type_operator(id, "t", &cols));
        assert_eq!(
            m.rows[0].operator,
            FilterOperator::StartsWith,
            "a longer prefix keeps the match"
        );
        assert!(m.type_operator(id, "a", &cols));
        assert_eq!(m.rows[0].operator_typed, "sta");

        assert!(m.cycle_operator(id, true, &cols));
        assert_eq!(m.rows[0].operator, FilterOperator::DoesNotStartWith);
        assert!(m.rows[0].operator_typed.is_empty());

        assert!(m.type_column(id, "c", &cols));
        assert_eq!(m.rows[0].column, "created_at");
        m.backspace_column_typeahead(id);
        assert!(m.rows[0].column_typed.is_empty());
        assert!(m.cycle_column(id, false, &cols));
        assert_eq!(m.rows[0].column, "email", "cycling wraps backwards");
        assert!(m.cycle_column(id, true, &cols));
        assert_eq!(m.rows[0].column, "created_at");
    }

    #[test]
    fn first_value_focus_skips_disabled_and_no_value_rows_and_selects_the_target() {
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "id".into(),
            FilterOperator::IsNull,
            true,
            String::new(),
            String::new(),
        ));
        m.rows.push(FilterRow::new(
            "email".into(),
            FilterOperator::Contains,
            false,
            "x".into(),
            String::new(),
        ));
        m.rows.push(FilterRow::new(
            "created_at".into(),
            FilterOperator::Contains,
            true,
            "needle".into(),
            String::new(),
        ));
        let target = m.rows[2].id;
        assert!(m.focus_first_value());
        assert_eq!(m.selected_row, Some(target));
        assert!(m.rows[2].value_edit.focused);
        assert_eq!(m.rows[2].value_edit.focus, "needle".len());
        assert!(!m.rows[0].value_edit.focused);
        assert!(!m.rows[1].value_edit.focused);

        // With no usable row the first one still receives focus.
        let mut m = FilterEditorModel::default();
        m.rows.push(FilterRow::new(
            "id".into(),
            FilterOperator::IsNull,
            true,
            String::new(),
            String::new(),
        ));
        assert!(m.focus_first_value());
        assert!(m.rows[0].value_edit.focused);

        let mut empty = FilterEditorModel::default();
        assert!(!empty.focus_first_value());
    }
}
