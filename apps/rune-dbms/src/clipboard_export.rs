//! Bounded selected-cell/row serialization helpers for the Rune grid clipboard.
//!
//! These helpers are pure formatting functions: they take already-bounded
//! snapshot data and return a `String` (or an error). They never touch the OS
//! clipboard, the database, or any file system. The host (Rust engine / FFI
//! layer) is responsible for clipboard integration and for selecting which
//! rows/columns to serialize.
//!
//! Formats:
//!   * CSV  - RFC-4180 style, comma delimiter, CRLF, matches TableGridClipboard.csv
//!   * TSV  - optional additional format; tab delimiter, same quoting rules
//!   * JSON - legacy text-only helper retained for compatibility.
//!   * Typed JSON - schema-aware helper matching the Swift table exporter.
//!
//! The generic compatibility helpers keep the existing Swift conventions:
//! SQL NULL is an empty CSV/TSV field and JSON `null`. Literal `NULL` remains
//! text, matching the current grid clipboard contract. Pass raw values only; never pass
//! display placeholders or truncation ellipses.

use my_dbms_ffi::ColumnKind;
use std::fmt::Write as _;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    EmptySelection,
    InvalidSnapshot,
    NoColumns,
    TruncatedPreview,
}

/// Column metadata needed to reproduce `TableRowExporter` output. `kind` is
/// authoritative for typed FFI values; `data_type` is used for legacy text
/// cells whose Swift representation applies SQL type fallback rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportColumn {
    pub name: String,
    pub data_type: String,
    pub kind: ColumnKind,
    pub is_primary_key: bool,
}

/// Additive options for typed page exports. `column_scope` is an optional
/// set of schema indexes; indexes are normalized to schema order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub include_column_headers: bool,
    pub include_primary_key: bool,
    pub column_scope: Option<Vec<usize>>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            include_column_headers: true,
            include_primary_key: true,
            column_scope: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedExportFormat {
    Csv,
    Json,
    JsonLines,
    InsertSql,
    Markdown,
}

/// Typed bounded-page input. Each cell is a raw value (`None` is SQL NULL),
/// and the parallel truncation matrix must be complete and shape-identical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedExportPage {
    pub table: String,
    pub columns: Vec<ExportColumn>,
    pub rows: Vec<Vec<Cell>>,
    pub truncated: Vec<Vec<bool>>,
}

/// Serialize selected rows using Swift's complete table exporter rules.
/// Truncation is rejected at this raw-value boundary before formatting.
pub fn export_typed_page(
    page: &TypedExportPage,
    selected_rows: &[usize],
    format: TypedExportFormat,
    options: &ExportOptions,
) -> Result<String, ExportError> {
    let headers = page
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    if page.columns.is_empty()
        || page.rows.iter().any(|r| r.len() != page.columns.len())
        || page.truncated.len() != page.rows.len()
        || page.truncated.iter().any(|r| r.len() != page.columns.len())
    {
        return Err(ExportError::InvalidSnapshot);
    }
    let (rows, _) = validate(&headers, &page.rows, selected_rows, None)?;
    let scope = options.column_scope.as_deref();
    let (_, mut columns) = validate(&headers, &page.rows, &rows, scope)?;
    if !options.include_primary_key {
        columns.retain(|&i| !page.columns[i].is_primary_key);
    }
    if columns.is_empty() {
        return Err(ExportError::NoColumns);
    }
    if rows
        .iter()
        .any(|&r| columns.iter().any(|&c| page.truncated[r][c]))
    {
        return Err(ExportError::TruncatedPreview);
    }
    match format {
        TypedExportFormat::Csv => {
            let mut out = String::new();
            if options.include_column_headers {
                for (index, &ci) in columns.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_csv_field(&mut out, Some(&page.columns[ci].name));
                }
                out.push_str("\r\n");
            }
            for &ri in &rows {
                for (index, &ci) in columns.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_csv_field(&mut out, page.rows[ri][ci].as_ref());
                }
                out.push_str("\r\n");
            }
            Ok(out)
        }
        TypedExportFormat::Json | TypedExportFormat::JsonLines => {
            let mut out = String::new();
            if format == TypedExportFormat::Json {
                out.push('[');
            }
            for (rp, &ri) in rows.iter().enumerate() {
                if rp > 0 && format == TypedExportFormat::Json {
                    out.push(',');
                }
                out.push('{');
                for (cp, &ci) in columns.iter().enumerate() {
                    if cp > 0 {
                        out.push(',');
                    }
                    out.push_str(&json_string(&page.columns[ci].name));
                    out.push(':');
                    match page.rows[ri][ci].as_deref() {
                        None => out.push_str("null"),
                        Some(v) => {
                            if page.columns[ci].kind == ColumnKind::FloatingPoint
                                && !v.parse::<f64>().is_ok_and(f64::is_finite)
                            {
                                return Err(ExportError::InvalidSnapshot);
                            }
                            out.push_str(&typed_json_value(
                                v,
                                &page.columns[ci].data_type,
                                page.columns[ci].kind,
                            ));
                        }
                    }
                }
                out.push('}');
                if format == TypedExportFormat::JsonLines {
                    out.push('\n');
                }
            }
            if format == TypedExportFormat::Json {
                out.push(']');
            }
            Ok(out)
        }
        TypedExportFormat::InsertSql => {
            let quote_id = |s: &str| format!("`{}`", s.replace('`', "``"));
            let column_list = columns
                .iter()
                .map(|&i| quote_id(&page.columns[i].name))
                .collect::<Vec<_>>()
                .join(", ");
            let mut out = format!(
                "INSERT INTO {} ({}) VALUES\n",
                quote_id(&page.table),
                column_list
            );
            for (rp, &ri) in rows.iter().enumerate() {
                if rp > 0 {
                    out.push_str(",\n");
                }
                out.push('(');
                for (cp, &ci) in columns.iter().enumerate() {
                    if cp > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&sql_cell(
                        page.rows[ri][ci].as_deref(),
                        page.columns[ci].kind,
                        &page.columns[ci].data_type,
                    ));
                }
                out.push(')');
            }
            out.push_str(";\n");
            Ok(out)
        }
        TypedExportFormat::Markdown => {
            let mut out = String::new();
            out.push('|');
            for &ci in &columns {
                out.push(' ');
                write_markdown_cell(&mut out, &page.columns[ci].name);
                out.push_str(" |");
            }
            out.push('\n');
            out.push('|');
            for _ in &columns {
                out.push_str(" --- |");
            }
            out.push('\n');
            for &ri in &rows {
                out.push('|');
                for &ci in &columns {
                    out.push(' ');
                    match page.rows[ri][ci].as_deref() {
                        None => out.push_str("NULL"),
                        Some(value) => write_markdown_cell(&mut out, value),
                    }
                    out.push_str(" |");
                }
                out.push('\n');
            }
            Ok(out)
        }
    }
}

/// GFM table cell escaping: backslash and pipe are escaped, and CR/LF pairs
/// become a single `<br>` so one row stays on one source line.
fn write_markdown_cell(out: &mut String, value: &str) {
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
}

fn sql_cell(value: Option<&str>, kind: ColumnKind, data_type: &str) -> String {
    let Some(value) = value else {
        return "NULL".into();
    };
    match kind {
        ColumnKind::Boolean => {
            if value == "1" || value.eq_ignore_ascii_case("true") {
                "1".into()
            } else if value == "0" || value.eq_ignore_ascii_case("false") {
                "0".into()
            } else {
                quote_sql(value)
            }
        }
        ColumnKind::SignedInteger
        | ColumnKind::UnsignedInteger
        | ColumnKind::FloatingPoint
        | ColumnKind::Decimal => {
            if normalize_decimal(value)
                .and_then(|v| serde_json::Number::from_str(&v).ok())
                .is_some()
            {
                value.to_owned()
            } else {
                quote_sql(value)
            }
        }
        ColumnKind::Bytes => {
            let hex = value.strip_prefix("0x").unwrap_or(value);
            if hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                format!("X'{}'", hex.to_ascii_lowercase())
            } else {
                format!(
                    "X'{}'",
                    value
                        .as_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                )
            }
        }
        ColumnKind::Date | ColumnKind::DateTime | ColumnKind::Time | ColumnKind::Json => {
            quote_sql(value)
        }
        ColumnKind::Text | ColumnKind::Null => {
            let t = data_type.to_ascii_lowercase();
            if is_numeric_type(&t)
                && normalize_decimal(value)
                    .and_then(|v| serde_json::Number::from_str(&v).ok())
                    .is_some()
            {
                value.to_owned()
            } else {
                quote_sql(value)
            }
        }
    }
}

fn quote_sql(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExportError::EmptySelection => write!(f, "Select at least one row to export."),
            ExportError::InvalidSnapshot => write!(f, "The table page is not valid for export."),
            ExportError::NoColumns => write!(f, "The selected export would contain no columns."),
            ExportError::TruncatedPreview => write!(
                f,
                "Cannot copy selected rows because the page contains truncated previews. Fetch full values first."
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// A single cell value. `None` denotes SQL NULL.
pub type Cell = Option<String>;

fn validate(
    headers: &[String],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<(Vec<usize>, Vec<usize>), ExportError> {
    if selected_rows.is_empty() {
        return Err(ExportError::EmptySelection);
    }
    if headers.is_empty() || rows.iter().any(|r| r.len() != headers.len()) {
        return Err(ExportError::InvalidSnapshot);
    }
    // Normalize to ascending, de-duplicated indices to match the Swift
    // `IndexSet` semantics used by `TableGridClipboard` (sorted + unique).
    let mut resolved_rows: Vec<usize> = selected_rows
        .iter()
        .copied()
        .filter(|&i| i < rows.len())
        .collect();
    resolved_rows.sort_unstable();
    resolved_rows.dedup();
    if resolved_rows.is_empty() {
        return Err(ExportError::EmptySelection);
    }
    let mut resolved_cols: Vec<usize> = match selected_columns {
        None => (0..headers.len()).collect(),
        Some(cols) => cols
            .iter()
            .copied()
            .filter(|&c| c < headers.len())
            .collect(),
    };
    resolved_cols.sort_unstable();
    resolved_cols.dedup();
    if resolved_cols.is_empty() {
        return Err(ExportError::NoColumns);
    }
    Ok((resolved_rows, resolved_cols))
}

/// Serialize selected rows/columns as TSV.
///
/// Header row is always included. Rows are emitted in `selected_rows` order,
/// columns in `selected_columns` order (or table order when `None`). A NULL cell
/// becomes an empty field. Tabs, newlines and quotes are quoted per RFC-4180
/// style but with a tab delimiter.
pub fn export_tsv(
    headers: &[String],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<String, ExportError> {
    let (resolved_rows, resolved_cols) = validate(headers, rows, selected_rows, selected_columns)?;

    let mut out = String::new();
    for (index, &c) in resolved_cols.iter().enumerate() {
        if index > 0 {
            out.push('\t');
        }
        write_tsv_field(&mut out, Some(&headers[c]));
    }
    out.push_str("\r\n");
    for &ri in &resolved_rows {
        let row = &rows[ri];
        for (index, &c) in resolved_cols.iter().enumerate() {
            if index > 0 {
                out.push('\t');
            }
            write_tsv_field(&mut out, row[c].as_ref());
        }
        out.push_str("\r\n");
    }
    Ok(out)
}

/// Serialize selected rows/columns as an HTML `<table>` for spreadsheet pastes.
///
/// Mirrors [`export_csv`] layout: header row in `<th>` cells, followed by the
/// selected rows in `<td>` cells, NULL as an empty cell, and the same scope and
/// ordering rules. The markup is a compact fragment with no insignificant
/// whitespace, and every value is HTML-entity escaped.
pub fn export_html(
    headers: &[String],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<String, ExportError> {
    if headers.is_empty() || rows.iter().any(|r| r.len() != headers.len()) {
        return Err(ExportError::InvalidSnapshot);
    }
    let mut resolved_rows: Vec<usize> = selected_rows
        .iter()
        .copied()
        .filter(|&i| i < rows.len())
        .collect();
    resolved_rows.sort_unstable();
    resolved_rows.dedup();
    let mut resolved_cols: Vec<usize> = match selected_columns {
        None => (0..headers.len()).collect(),
        Some(cols) => cols
            .iter()
            .copied()
            .filter(|&c| c < headers.len())
            .collect(),
    };
    resolved_cols.sort_unstable();
    resolved_cols.dedup();
    if resolved_rows.is_empty() || resolved_cols.is_empty() {
        return Ok(String::new());
    }

    let mut out = String::from("<table>");
    out.push_str("<tr>");
    for &c in &resolved_cols {
        write_html_cell(&mut out, "th", Some(&headers[c]));
    }
    out.push_str("</tr>");
    for &ri in &resolved_rows {
        out.push_str("<tr>");
        for &c in &resolved_cols {
            write_html_cell(&mut out, "td", rows[ri][c].as_ref());
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    Ok(out)
}

fn write_html_cell(out: &mut String, tag: &str, value: Option<&String>) {
    out.push('<');
    out.push_str(tag);
    out.push('>');
    if let Some(v) = value {
        for ch in v.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#39;"),
                c => out.push(c),
            }
        }
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

/// Serialize selected rows/columns as CSV, matching `TableGridClipboard.csv` in
/// `Sources/DBMSUI/FixtureTableView.swift`: header + rows in table order, CRLF
/// line endings with a trailing CRLF, NULL cells become empty fields, and RFC-4180
/// quoting for comma/quote/CR/LF. An empty selection or empty column scope
/// yields an empty string (no error) to mirror Swift's `""` early return; the
/// Rust API still validates snapshot shape and reports `EmptySelection` only when
/// *all* requested rows are out of range? Actually Swift returns "" for no valid
/// rows; this helper follows Swift and returns Ok("") in that case.
pub fn export_csv(
    headers: &[String],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<String, ExportError> {
    if headers.is_empty() || rows.iter().any(|r| r.len() != headers.len()) {
        return Err(ExportError::InvalidSnapshot);
    }
    // Resolve rows/cols with Swift IndexSet semantics (sorted, unique, in-range).
    let mut resolved_rows: Vec<usize> = selected_rows
        .iter()
        .copied()
        .filter(|&i| i < rows.len())
        .collect();
    resolved_rows.sort_unstable();
    resolved_rows.dedup();
    let mut resolved_cols: Vec<usize> = match selected_columns {
        None => (0..headers.len()).collect(),
        Some(cols) => cols
            .iter()
            .copied()
            .filter(|&c| c < headers.len())
            .collect(),
    };
    resolved_cols.sort_unstable();
    resolved_cols.dedup();

    if resolved_rows.is_empty() || resolved_cols.is_empty() {
        return Ok(String::new());
    }

    let mut out = String::new();
    for (index, &c) in resolved_cols.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_csv_field(&mut out, Some(&headers[c]));
    }
    out.push_str("\r\n");
    for &ri in &resolved_rows {
        let row = &rows[ri];
        for (index, &c) in resolved_cols.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write_csv_field(&mut out, row[c].as_ref());
        }
        out.push_str("\r\n");
    }
    Ok(out)
}

fn write_csv_field(out: &mut String, value: Option<&String>) {
    let Some(v) = value else {
        return;
    };
    if v.contains(',') || v.contains('"') || v.contains('\n') || v.contains('\r') {
        out.push('"');
        for ch in v.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(v);
    }
}

fn write_tsv_field(out: &mut String, value: Option<&String>) {
    let Some(v) = value else {
        return;
    };
    if v.contains('\t') || v.contains('\n') || v.contains('\r') || v.contains('"') {
        out.push('"');
        for ch in v.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(v);
    }
}

/// Legacy text-only JSON serializer. Every non-NULL cell remains a string.
/// Kept unchanged for compatibility; use [`export_typed_json`] for grid export.
pub fn export_json(
    headers: &[String],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<String, ExportError> {
    let (resolved_rows, resolved_cols) = validate(headers, rows, selected_rows, selected_columns)?;

    let mut out = String::new();
    out.push('[');
    for (ri_idx, &ri) in resolved_rows.iter().enumerate() {
        if ri_idx > 0 {
            out.push(',');
        }
        out.push('{');
        let row = &rows[ri];
        for (ci_idx, &c) in resolved_cols.iter().enumerate() {
            if ci_idx > 0 {
                out.push(',');
            }
            write!(out, "{}:", json_string(&headers[c])).unwrap();
            match &row[c] {
                None => out.push_str("null"),
                Some(v) => out.push_str(&json_string(v)),
            }
        }
        out.push('}');
    }
    out.push(']');
    Ok(out)
}

/// Typed JSON export matching `TableRowExporter.render(.json)`. SQL NULL is
/// `null`; numeric and boolean SQL columns are emitted as scalars, JSON columns
/// preserve valid JSON values, and other values remain strings. Invalid values
/// in typed columns fall back to strings, matching the Swift exporter.
pub fn export_typed_json(
    headers: &[String],
    data_types: &[String],
    kinds: &[ColumnKind],
    rows: &[Vec<Cell>],
    selected_rows: &[usize],
    selected_columns: Option<&[usize]>,
) -> Result<String, ExportError> {
    let (resolved_rows, resolved_cols) = validate(headers, rows, selected_rows, selected_columns)?;
    if data_types.len() != headers.len() || kinds.len() != headers.len() {
        return Err(ExportError::InvalidSnapshot);
    }
    let mut out = String::from("[");
    for (row_position, &row_index) in resolved_rows.iter().enumerate() {
        if row_position > 0 {
            out.push(',');
        }
        out.push('{');
        for (column_position, &column_index) in resolved_cols.iter().enumerate() {
            if column_position > 0 {
                out.push(',');
            }
            out.push_str(&json_string(&headers[column_index]));
            out.push(':');
            match rows[row_index][column_index].as_deref() {
                None => out.push_str("null"),
                Some(value) => {
                    // Swift's typed floating-point export rejects non-finite
                    // numbers rather than silently changing their type to text.
                    if kinds[column_index] == ColumnKind::FloatingPoint
                        && !value.parse::<f64>().is_ok_and(f64::is_finite)
                    {
                        return Err(ExportError::InvalidSnapshot);
                    }
                    out.push_str(&typed_json_value(
                        value,
                        &data_types[column_index],
                        kinds[column_index],
                    ));
                }
            }
        }
        out.push('}');
    }
    out.push(']');
    Ok(out)
}

/// Match Swift Foundation's `JSONSerialization` exponent bytes for typed
/// floats: positive exponents keep an explicit `+` and the exponent is
/// zero-padded to at least two digits (`1e-7` -> `1e-07`, `1e+7` -> `1e+07`).
/// Numbers without an exponent pass through unchanged.
fn swift_float_exponent(number: String) -> String {
    let Some(index) = number.find(['e', 'E']) else {
        return number;
    };
    let (mantissa, exponent) = number.split_at(index + 1);
    let (sign, digits) = match exponent.as_bytes().first() {
        Some(b'-') => ("-", &exponent[1..]),
        Some(b'+') => ("+", &exponent[1..]),
        _ => ("+", exponent),
    };
    let digits = if digits.len() < 2 {
        format!("0{digits}")
    } else {
        digits.to_owned()
    };
    format!("{mantissa}{sign}{digits}")
}

fn typed_json_value(value: &str, data_type: &str, kind: ColumnKind) -> String {
    let normalized = data_type.to_ascii_lowercase();
    match kind {
        ColumnKind::Null => return "null".into(),
        ColumnKind::Boolean => {
            return if value == "1" || value.eq_ignore_ascii_case("true") {
                "true".into()
            } else if value == "0" || value.eq_ignore_ascii_case("false") {
                "false".into()
            } else {
                json_string(value)
            };
        }
        ColumnKind::SignedInteger | ColumnKind::UnsignedInteger | ColumnKind::FloatingPoint => {
            return serde_json::Number::from_str(value)
                .map(|number| swift_float_exponent(number.to_string()))
                .unwrap_or_else(|_| json_string(value));
        }
        ColumnKind::Decimal => {
            return normalize_decimal(value)
                .and_then(|normalized| serde_json::Number::from_str(&normalized).ok())
                .map(|number| number.to_string())
                .unwrap_or_else(|| json_string(value));
        }
        ColumnKind::Json => {
            return serde_json::from_str::<serde_json::Value>(value)
                .map(|json| json.to_string())
                .unwrap_or_else(|_| json_string(value));
        }
        ColumnKind::Date | ColumnKind::DateTime | ColumnKind::Time | ColumnKind::Bytes => {
            return json_string(value);
        }
        ColumnKind::Text => {}
    }
    if normalized.contains("bool") || normalized == "tinyint(1)" {
        if value == "1" || value.eq_ignore_ascii_case("true") {
            return "true".into();
        }
        if value == "0" || value.eq_ignore_ascii_case("false") {
            return "false".into();
        }
    }
    if is_numeric_type(&normalized) {
        return normalize_decimal(value)
            .and_then(|normalized| serde_json::Number::from_str(&normalized).ok())
            .map(|number| number.to_string())
            .unwrap_or_else(|| json_string(value));
    }
    json_string(value)
}

/// Convert MySQL decimal text, which can have leading zeroes, to JSON number
/// syntax while preserving its value. `serde_json` then handles serialization.
fn normalize_decimal(value: &str) -> Option<String> {
    let value = value.trim();
    let (mantissa, exponent) = match value.find(['e', 'E']) {
        Some(index) => (&value[..index], Some(&value[index + 1..])),
        None => (value, None),
    };
    let exponent = match exponent {
        Some(exp) if !exp.is_empty() && exp.parse::<i32>().is_ok() => Some(exp),
        Some(_) => return None,
        None => None,
    };
    let (negative, unsigned) = mantissa
        .strip_prefix('-')
        .map_or((false, mantissa), |v| (true, v));
    let (integer, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, None), |(i, f)| (i, Some(f)));
    if integer.is_empty()
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || fraction.is_some_and(|f| !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let integer = integer.trim_start_matches('0');
    let integer = if integer.is_empty() { "0" } else { integer };
    let fraction = fraction
        .map(|f| f.trim_end_matches('0'))
        .filter(|f| !f.is_empty());
    let zero = integer == "0" && fraction.is_none_or(|f| f.bytes().all(|b| b == b'0'));
    let mut result = String::new();
    if negative && !zero {
        result.push('-');
    }
    result.push_str(integer);
    if let Some(fraction) = fraction {
        result.push('.');
        result.push_str(fraction);
    }
    if let Some(exponent) = exponent {
        result.push('e');
        result.push_str(exponent);
    }
    Some(result)
}

fn is_numeric_type(data_type: &str) -> bool {
    [
        "tinyint",
        "smallint",
        "mediumint",
        "int",
        "integer",
        "bigint",
        "decimal",
        "numeric",
        "float",
        "double",
        "real",
    ]
    .iter()
    .any(|kind| data_type.contains(kind))
}

fn json_string(value: &str) -> String {
    let mut s = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            '\u{08}' => s.push_str("\\b"),
            '\u{0c}' => s.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                write!(s, "\\u{:04x}", c as u32).unwrap();
            }
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h() -> Vec<String> {
        vec!["id".into(), "name".into(), "note".into()]
    }
    fn rows() -> Vec<Vec<Cell>> {
        vec![
            vec![Some("7".into()), Some("Ada".into()), Some("first".into())],
            vec![
                Some("8".into()),
                Some("Grace".into()),
                Some("second".into()),
            ],
        ]
    }

    #[test]
    fn tsv_basic() {
        let out = export_tsv(&h(), &rows(), &[0, 1], None).unwrap();
        assert_eq!(
            out,
            "id\tname\tnote\r\n7\tAda\tfirst\r\n8\tGrace\tsecond\r\n"
        );
    }

    #[test]
    fn tsv_column_scope() {
        let out = export_tsv(&h(), &rows(), &[0, 1], Some(&[0, 2])).unwrap();
        assert_eq!(out, "id\tnote\r\n7\tfirst\r\n8\tsecond\r\n");
    }

    #[test]
    fn tsv_empty_selection_errors() {
        assert_eq!(
            export_tsv(&h(), &rows(), &[], None).unwrap_err(),
            ExportError::EmptySelection
        );
    }

    #[test]
    fn tsv_null_becomes_empty() {
        let r = vec![vec![Some("1".into()), None, Some("x".into())]];
        let out = export_tsv(&h(), &r, &[0], None).unwrap();
        assert_eq!(out, "id\tname\tnote\r\n1\t\tx\r\n");
    }

    #[test]
    fn tsv_quotes_tabs_newlines() {
        let r = vec![vec![
            Some("a\tb".into()),
            Some("line1\nline2".into()),
            Some("q\"q".into()),
        ]];
        let out = export_tsv(&h(), &r, &[0], None).unwrap();
        assert_eq!(
            out,
            "id\tname\tnote\r\n\"a\tb\"\t\"line1\nline2\"\t\"q\"\"q\"\r\n"
        );
    }

    #[test]
    fn html_basic() {
        let out = export_html(&h(), &rows(), &[0, 1], None).unwrap();
        assert_eq!(
            out,
            "<table><tr><th>id</th><th>name</th><th>note</th></tr>\
             <tr><td>7</td><td>Ada</td><td>first</td></tr>\
             <tr><td>8</td><td>Grace</td><td>second</td></tr></table>"
        );
    }

    #[test]
    fn html_escapes_entities_and_keeps_unicode() {
        let r = vec![vec![
            Some("A & B <x> \"q\" 's' 日本語 😊".into()),
            None,
            None,
        ]];
        let out = export_html(&h(), &r, &[0], None).unwrap();
        assert_eq!(
            out,
            "<table><tr><th>id</th><th>name</th><th>note</th></tr>\
             <tr><td>A &amp; B &lt;x&gt; &quot;q&quot; &#39;s&#39; 日本語 😊</td><td></td><td></td></tr></table>"
        );
    }

    #[test]
    fn html_null_is_empty_and_scope_selects_columns() {
        let r = vec![vec![Some("1".into()), None, Some("x".into())]];
        let out = export_html(&h(), &r, &[0], Some(&[0, 2])).unwrap();
        assert_eq!(
            out,
            "<table><tr><th>id</th><th>note</th></tr><tr><td>1</td><td>x</td></tr></table>"
        );
        let all = export_html(&h(), &r, &[0], None).unwrap();
        assert!(
            all.contains("<td></td>"),
            "NULL must be an empty cell: {all}"
        );
    }

    #[test]
    fn html_empty_selection_and_bad_snapshot() {
        assert_eq!(export_html(&h(), &rows(), &[], None).unwrap(), "");
        assert_eq!(export_html(&h(), &rows(), &[0], Some(&[])).unwrap(), "");
        assert_eq!(
            export_html(&h(), &[vec![Some("1".into())]], &[0], None).unwrap_err(),
            ExportError::InvalidSnapshot
        );
    }

    #[test]
    fn json_basic() {
        let out = export_json(&h(), &rows(), &[0], None).unwrap();
        assert_eq!(out, r#"[{"id":"7","name":"Ada","note":"first"}]"#);
    }

    #[test]
    fn json_null_and_unicode_control() {
        let r = vec![vec![Some("1".into()), None, Some("a\tb\nc".into())]];
        let out = export_json(&h(), &r, &[0], None).unwrap();
        assert_eq!(out, r#"[{"id":"1","name":null,"note":"a\tb\nc"}]"#);
    }

    #[test]
    fn json_empty_selection() {
        assert_eq!(
            export_json(&h(), &rows(), &[], None).unwrap_err(),
            ExportError::EmptySelection
        );
    }

    #[test]
    fn typed_json_preserves_scalar_types_nested_json_null_and_sorted_selection() {
        let headers = vec![
            "id".into(),
            "enabled".into(),
            "payload".into(),
            "label".into(),
        ];
        let types = vec![
            "bigint".into(),
            "tinyint(1)".into(),
            "json".into(),
            "text".into(),
        ];
        let values = vec![
            vec![
                Some("2".into()),
                Some("0".into()),
                Some("{\"ok\":true}".into()),
                None,
            ],
            vec![
                Some("1".into()),
                Some("1".into()),
                Some("[1,2]".into()),
                Some("NULL".into()),
            ],
        ];
        let kinds = vec![
            ColumnKind::SignedInteger,
            ColumnKind::Boolean,
            ColumnKind::Json,
            ColumnKind::Text,
        ];
        let out = export_typed_json(&headers, &types, &kinds, &values, &[1, 0, 1], None).unwrap();
        assert_eq!(
            out,
            r#"[{"id":2,"enabled":false,"payload":{"ok":true},"label":null},{"id":1,"enabled":true,"payload":[1,2],"label":"NULL"}]"#
        );
    }

    #[test]
    fn typed_json_keeps_invalid_typed_values_as_strings_and_validates_schema() {
        let headers = vec!["amount".into(), "payload".into()];
        let types = vec!["decimal(12,2)".into(), "json".into()];
        let values = vec![vec![Some("not-number".into()), Some("{broken}".into())]];
        assert_eq!(
            export_typed_json(
                &headers,
                &types,
                &[ColumnKind::Decimal, ColumnKind::Json],
                &values,
                &[0],
                None
            )
            .unwrap(),
            r#"[{"amount":"not-number","payload":"{broken}"}]"#
        );
        assert_eq!(
            export_typed_json(
                &headers,
                &["text".into()],
                &[ColumnKind::Text],
                &values,
                &[0],
                None
            )
            .unwrap_err(),
            ExportError::InvalidSnapshot
        );
    }

    #[test]
    fn typed_json_uses_cell_kind_before_metadata_and_normalizes_decimal() {
        let headers = vec!["flag".into(), "amount".into()];
        let data_types = vec!["text".into(), "decimal(10,2)".into()];
        let kinds = vec![ColumnKind::Boolean, ColumnKind::Decimal];
        let rows = vec![vec![Some("1".into()), Some("001.20".into())]];
        assert_eq!(
            export_typed_json(&headers, &data_types, &kinds, &rows, &[0], None).unwrap(),
            r#"[{"flag":true,"amount":1.2}]"#
        );
    }

    #[test]
    fn text_cell_with_json_metadata_uses_swift_text_fallback() {
        let headers = vec!["payload".into()];
        let types = vec!["json".into()];
        let kinds = vec![ColumnKind::Text];
        let rows = vec![vec![Some(r#"{"ok":true}"#.into())]];
        assert_eq!(
            export_typed_json(&headers, &types, &kinds, &rows, &[0], None).unwrap(),
            r#"[{"payload":"{\"ok\":true}"}]"#
        );
    }

    #[test]
    fn typed_floating_export_rejects_non_finite_values() {
        for value in ["NaN", "inf", "-inf"] {
            assert_eq!(
                export_typed_json(
                    &["value".into()],
                    &["double".into()],
                    &[ColumnKind::FloatingPoint],
                    &[vec![Some(value.into())]],
                    &[0],
                    None,
                ),
                Err(ExportError::InvalidSnapshot)
            );
        }
    }

    #[test]
    fn typed_json_serde_rejects_invalid_json_and_handles_deep_valid_json() {
        let headers = vec!["payload".into()];
        let types = vec!["json".into()];
        let kinds = vec![ColumnKind::Json];
        let invalid = vec![vec![Some(r#"{"bad":"\ud800"}"#.into())]];
        assert_eq!(
            export_typed_json(&headers, &types, &kinds, &invalid, &[0], None).unwrap(),
            r#"[{"payload":"{\"bad\":\"\\ud800\"}"}]"#
        );
        let deep_value = format!("{}0{}", "[".repeat(64), "]".repeat(64));
        let deep = vec![vec![Some(deep_value.clone())]];
        assert_eq!(
            export_typed_json(&headers, &types, &kinds, &deep, &[0], None).unwrap(),
            format!("[{{\"payload\":{deep_value}}}]")
        );
    }

    #[test]
    fn typed_float_json_matches_swift_exponent_bytes() {
        for (value, expected) in [
            ("1e21", "1e+21"),
            ("1e-7", "1e-07"),
            ("1e7", "1e+07"),
            ("1e-12", "1e-12"),
        ] {
            assert_eq!(
                export_typed_json(
                    &["value".into()],
                    &["double".into()],
                    &[ColumnKind::FloatingPoint],
                    &[vec![Some(value.into())]],
                    &[0],
                    None,
                )
                .unwrap(),
                format!(r#"[{{"value":{expected}}}]"#),
                "float {value}"
            );
        }
    }

    #[test]
    fn typed_boolean_json_matches_swift_case_insensitive_values() {
        let headers = vec!["flag".into()];
        let types = vec!["boolean".into()];
        let rows = vec![vec![Some("True".into())], vec![Some("FaLsE".into())]];
        assert_eq!(
            export_typed_json(
                &headers,
                &types,
                &[ColumnKind::Boolean],
                &rows,
                &[0, 1],
                None,
            )
            .unwrap(),
            r#"[{"flag":true},{"flag":false}]"#
        );
    }

    #[test]
    fn no_columns_error() {
        assert_eq!(
            export_tsv(&h(), &rows(), &[0], Some(&[])).unwrap_err(),
            ExportError::NoColumns
        );
    }

    #[test]
    fn csv_basic() {
        let out = export_csv(&h(), &rows(), &[0, 1], None).unwrap();
        assert_eq!(out, "id,name,note\r\n7,Ada,first\r\n8,Grace,second\r\n");
    }

    #[test]
    fn csv_quoting_comma_quote_newline_null() {
        let r = vec![vec![
            Some("a,b".into()),
            Some("q\"q".into()),
            Some("line1\nline2\r\nline3".into()),
        ]];
        // NULL cell via second row? test null separately
        let out = export_csv(&h(), &r, &[0], None).unwrap();
        assert_eq!(
            out,
            "id,name,note\r\n\"a,b\",\"q\"\"q\",\"line1\nline2\r\nline3\"\r\n"
        );
        let r2 = vec![vec![Some("1".into()), None, Some("x".into())]];
        let out2 = export_csv(&h(), &r2, &[0], None).unwrap();
        assert_eq!(out2, "id,name,note\r\n1,,x\r\n");
    }

    #[test]
    fn csv_scope_order_dedup() {
        let out = export_csv(&h(), &rows(), &[1, 0, 1], Some(&[2, 0, 2])).unwrap();
        assert_eq!(out, "id,note\r\n7,first\r\n8,second\r\n");
    }

    #[test]
    fn csv_invalid_rows_returns_empty() {
        let out = export_csv(&h(), &rows(), &[99, 100], None).unwrap();
        assert_eq!(out, "");
    }

    #[test]
    fn csv_empty_columns_returns_empty() {
        let out = export_csv(&h(), &rows(), &[0], Some(&[])).unwrap();
        assert_eq!(out, "");
    }

    #[test]
    fn write_joined_fields_match_legacy_vec_join_bytes() {
        fn legacy_csv_field(value: Option<&String>) -> String {
            let Some(v) = value else {
                return String::new();
            };
            if v.contains(',') || v.contains('"') || v.contains('\n') || v.contains('\r') {
                format!("\"{}\"", v.replace('"', "\"\""))
            } else {
                v.clone()
            }
        }
        fn legacy_tsv_field(value: Option<&String>) -> String {
            let Some(v) = value else {
                return String::new();
            };
            if v.contains('\t') || v.contains('\n') || v.contains('\r') || v.contains('"') {
                format!("\"{}\"", v.replace('"', "\"\""))
            } else {
                v.clone()
            }
        }

        let cells: Vec<Option<String>> = vec![
            None,
            Some(String::new()),
            Some("plain".into()),
            Some("a,b".into()),
            Some("q\"q".into()),
            Some("a\tb".into()),
            Some("line1\r\nline2".into()),
            Some("naïve, café \"日本語\"\r\n😊".into()),
        ];
        let refs: Vec<Option<&String>> = cells.iter().map(Option::as_ref).collect();

        let expected_csv = refs
            .iter()
            .map(|v| legacy_csv_field(*v))
            .collect::<Vec<_>>()
            .join(",");
        let mut actual_csv = String::new();
        for (index, &v) in refs.iter().enumerate() {
            if index > 0 {
                actual_csv.push(',');
            }
            write_csv_field(&mut actual_csv, v);
        }
        assert_eq!(actual_csv, expected_csv);

        let expected_tsv = refs
            .iter()
            .map(|v| legacy_tsv_field(*v))
            .collect::<Vec<_>>()
            .join("\t");
        let mut actual_tsv = String::new();
        for (index, &v) in refs.iter().enumerate() {
            if index > 0 {
                actual_tsv.push('\t');
            }
            write_tsv_field(&mut actual_tsv, v);
        }
        assert_eq!(actual_tsv, expected_tsv);
    }

    #[test]
    fn sql_null_and_literal_null_match_swift_csv_conventions() {
        let headers = vec!["value".to_owned()];
        let rows = vec![vec![None], vec![Some("NULL".into())]];
        let out = export_csv(&headers, &rows, &[1, 0, 1], None).unwrap();
        assert_eq!(out, "value\r\n\r\nNULL\r\n");
    }

    #[test]
    fn typed_insert_and_json_lines_match_swift_golden_and_options() {
        let page = TypedExportPage {
            table: "user`events".into(),
            columns: vec![
                ExportColumn {
                    name: "id".into(),
                    data_type: "BIGINT".into(),
                    kind: ColumnKind::SignedInteger,
                    is_primary_key: true,
                },
                ExportColumn {
                    name: "name".into(),
                    data_type: "TEXT".into(),
                    kind: ColumnKind::Text,
                    is_primary_key: false,
                },
                ExportColumn {
                    name: "flag".into(),
                    data_type: "TINYINT(1)".into(),
                    kind: ColumnKind::Boolean,
                    is_primary_key: false,
                },
                ExportColumn {
                    name: "payload".into(),
                    data_type: "JSON".into(),
                    kind: ColumnKind::Json,
                    is_primary_key: false,
                },
                ExportColumn {
                    name: "created".into(),
                    data_type: "DATETIME".into(),
                    kind: ColumnKind::DateTime,
                    is_primary_key: false,
                },
                ExportColumn {
                    name: "blob".into(),
                    data_type: "BLOB".into(),
                    kind: ColumnKind::Bytes,
                    is_primary_key: false,
                },
                ExportColumn {
                    name: "note".into(),
                    data_type: "TEXT".into(),
                    kind: ColumnKind::Text,
                    is_primary_key: false,
                },
            ],
            rows: vec![vec![
                Some("7".into()),
                Some("O'Reilly\\ok".into()),
                Some("1".into()),
                Some(r#"{"ok":true}"#.into()),
                Some("2026-11-08 12:30:00".into()),
                Some("0x00ff".into()),
                None,
            ]],
            truncated: vec![vec![false; 7]],
        };
        let sql = export_typed_page(
            &page,
            &[0],
            TypedExportFormat::InsertSql,
            &ExportOptions::default(),
        )
        .unwrap();
        assert_eq!(
            sql,
            "INSERT INTO `user``events` (`id`, `name`, `flag`, `payload`, `created`, `blob`, `note`) VALUES\n(7, 'O''Reilly\\\\ok', 1, '{\"ok\":true}', '2026-11-08 12:30:00', X'00ff', NULL);\n"
        );
        let jsonl = export_typed_page(
            &page,
            &[0],
            TypedExportFormat::JsonLines,
            &ExportOptions::default(),
        )
        .unwrap();
        assert_eq!(
            jsonl,
            "{\"id\":7,\"name\":\"O'Reilly\\\\ok\",\"flag\":true,\"payload\":{\"ok\":true},\"created\":\"2026-11-08 12:30:00\",\"blob\":\"0x00ff\",\"note\":null}\n"
        );
        let scoped = ExportOptions {
            include_column_headers: true,
            include_primary_key: false,
            column_scope: Some(vec![6, 0, 1]),
        };
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::InsertSql, &scoped).unwrap(),
            "INSERT INTO `user``events` (`name`, `note`) VALUES\n('O''Reilly\\\\ok', NULL);\n"
        );
    }

    fn markdown_page() -> TypedExportPage {
        TypedExportPage {
            table: "t".into(),
            columns: vec![
                ExportColumn {
                    name: "id".into(),
                    data_type: "BIGINT".into(),
                    kind: ColumnKind::SignedInteger,
                    is_primary_key: true,
                },
                ExportColumn {
                    name: "note".into(),
                    data_type: "TEXT".into(),
                    kind: ColumnKind::Text,
                    is_primary_key: false,
                },
            ],
            rows: vec![
                vec![Some("1".into()), Some("a|b\\c\nx\r\ny".into())],
                vec![Some("2".into()), None],
            ],
            truncated: vec![vec![false, false], vec![false, false]],
        }
    }

    #[test]
    fn markdown_typed_export_matches_golden() {
        let out = export_typed_page(
            &markdown_page(),
            &[0, 1],
            TypedExportFormat::Markdown,
            &ExportOptions::default(),
        )
        .unwrap();
        assert_eq!(
            out,
            "| id | note |\n| --- | --- |\n| 1 | a\\|b\\\\c<br>x<br>y |\n| 2 | NULL |\n"
        );
    }

    #[test]
    fn markdown_export_uses_visible_columns_and_rejects_truncation() {
        let mut page = markdown_page();
        let options = ExportOptions {
            column_scope: Some(vec![1, 0, 1]),
            include_primary_key: false,
            ..Default::default()
        };
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Markdown, &options).unwrap(),
            "| note |\n| --- |\n| a\\|b\\\\c<br>x<br>y |\n"
        );
        page.truncated[0][1] = true;
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Markdown, &options),
            Err(ExportError::TruncatedPreview)
        );
    }

    #[test]
    fn typed_export_checks_truncation_only_in_effective_output_columns() {
        let column = |name: &str, is_primary_key| ExportColumn {
            name: name.into(),
            data_type: "TEXT".into(),
            kind: ColumnKind::Text,
            is_primary_key,
        };
        let mut page = TypedExportPage {
            table: "t".into(),
            columns: vec![
                column("id", true),
                column("kept", false),
                column("other", false),
            ],
            rows: vec![vec![
                Some("preview id".into()),
                Some("safe".into()),
                Some("preview".into()),
            ]],
            truncated: vec![vec![true, false, true]],
        };
        let options = ExportOptions {
            include_primary_key: false,
            column_scope: Some(vec![1, 0]),
            ..Default::default()
        };
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Json, &options).unwrap(),
            r#"[{"kept":"safe"}]"#
        );
        let selected_truncated = ExportOptions {
            column_scope: Some(vec![2]),
            ..Default::default()
        };
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Json, &selected_truncated),
            Err(ExportError::TruncatedPreview)
        );
        let excluded_only = ExportOptions {
            include_primary_key: false,
            column_scope: Some(vec![0]),
            ..Default::default()
        };
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Json, &excluded_only),
            Err(ExportError::NoColumns)
        );
        page.truncated[0].pop();
        assert_eq!(
            export_typed_page(&page, &[0], TypedExportFormat::Json, &options),
            Err(ExportError::InvalidSnapshot)
        );
    }

    #[test]
    fn typed_export_rejects_truncated_or_malformed_input_and_keeps_null_distinct() {
        let column = ExportColumn {
            name: "v".into(),
            data_type: "TEXT".into(),
            kind: ColumnKind::Text,
            is_primary_key: false,
        };
        let mut page = TypedExportPage {
            table: "t".into(),
            columns: vec![column],
            rows: vec![vec![None], vec![Some("NULL".into())]],
            truncated: vec![vec![false], vec![false]],
        };
        assert_eq!(
            export_typed_page(
                &page,
                &[0, 1],
                TypedExportFormat::InsertSql,
                &ExportOptions::default()
            )
            .unwrap(),
            "INSERT INTO `t` (`v`) VALUES\n(NULL),\n('NULL');\n"
        );
        page.truncated[1][0] = true;
        assert_eq!(
            export_typed_page(
                &page,
                &[1],
                TypedExportFormat::Json,
                &ExportOptions::default()
            ),
            Err(ExportError::TruncatedPreview)
        );
        page.truncated.pop();
        assert_eq!(
            export_typed_page(
                &page,
                &[0],
                TypedExportFormat::Json,
                &ExportOptions::default()
            ),
            Err(ExportError::InvalidSnapshot)
        );
    }
}
