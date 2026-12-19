//! Bounded, whole-table file export worker for the Rune host.
//!
//! The host owns save dialogs and confirmation. This module owns page walking,
//! format serialization, cancellation, progress, and atomic file replacement.
//! Its page source must use `ExplorerEngine::export_table_page` (never browse
//! pages), decode typed raw values without display/truncation projections, and
//! return one bounded page at a time.

use crate::grid::TypedExportFormat;
use my_dbms_ffi::{
    ColumnChunk, ColumnKind, ExplorerEngine, ExportSnapshot, PrimaryKeyValueInput, TableExportInput,
};
#[allow(unused_imports)]
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

pub const PAGE_SIZE: u32 = 200;
pub const LARGE_TABLE_WARNING_THRESHOLD: u64 = 10_000;
static PARTIAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompleteTableFormat {
    Csv,
    Json,
    JsonLines,
    Sql,
}

impl From<CompleteTableFormat> for TypedExportFormat {
    fn from(value: CompleteTableFormat) -> Self {
        match value {
            CompleteTableFormat::Csv => Self::Csv,
            CompleteTableFormat::Json => Self::Json,
            CompleteTableFormat::JsonLines => Self::JsonLines,
            CompleteTableFormat::Sql => Self::InsertSql,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompleteTableColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub kind: ColumnKind,
    pub is_primary_key: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportPageRequest {
    pub after_primary_key: Option<Vec<PrimaryKeyValueInput>>,
    pub offset: u64,
    pub page_size: u32,
}

/// Raw FFI-decoded rows. `None` is SQL NULL; `truncated` must reflect the
/// FFI truncation bitmap and is rejected instead of exporting a preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompleteTablePage {
    pub table: String,
    pub columns: Vec<CompleteTableColumn>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: Vec<Vec<bool>>,
    pub has_more: bool,
    pub next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompleteTableExportError {
    Cancelled,
    InvalidPage,
    InconsistentColumns,
    EmptyPageWithMoreRows,
    TruncatedValue,
    Serialization,
    ReadFailed,
    WriteFailed,
}

impl std::fmt::Display for CompleteTableExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "Export cancelled.",
            Self::InvalidPage => "The database returned an invalid table page for export.",
            Self::InconsistentColumns => "The table columns changed while the export was running.",
            Self::EmptyPageWithMoreRows => {
                "The database returned an empty page while reporting more rows."
            }
            Self::TruncatedValue => "The database returned a truncated value for export.",
            Self::Serialization => "The table page could not be formatted for export.",
            Self::ReadFailed => "The table could not be read for export.",
            Self::WriteFailed => "The export file could not be written.",
        })
    }
}

impl std::error::Error for CompleteTableExportError {}

pub type PageLoader<'a> =
    dyn FnMut(&ExportPageRequest) -> Result<CompleteTablePage, PageLoadFailure> + 'a;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExportProgress {
    pub rows: usize,
    pub pages: usize,
    pub elapsed_ms: u64,
}

pub type Progress = dyn FnMut(ExportProgress);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageLoadFailure;

impl From<()> for PageLoadFailure {
    fn from(_: ()) -> Self {
        Self
    }
}

impl std::fmt::Display for PageLoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The table could not be read for export.")
    }
}

impl std::error::Error for PageLoadFailure {}

/// Rows written plus whether the one-connection consistent read view was
/// unavailable. The fallback still exports the same bytes; the flag only adds
/// a plain note to the completion message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportOutcome {
    pub rows: usize,
    pub snapshot_unavailable: bool,
}

/// Adapter for the existing generated Rust FFI. Keep one instance for the
/// export so schema metadata remains available on FFI pages that omit it after
/// the first response. The adapter reads only `export_table_page` records.
pub struct FfiPageSource<'a> {
    pub engine: &'a ExplorerEngine,
    pub profile_id: String,
    pub database: String,
    pub table: String,
    columns: Option<Vec<CompleteTableColumn>>,
    snapshot: Option<ExportSnapshot>,
    snapshot_unavailable: bool,
}

impl<'a> FfiPageSource<'a> {
    #[cfg(test)]
    pub fn new(
        engine: &'a ExplorerEngine,
        profile_id: String,
        database: String,
        table: String,
    ) -> Self {
        Self {
            engine,
            profile_id,
            database,
            table,
            columns: None,
            snapshot: None,
            snapshot_unavailable: false,
        }
    }

    /// Pins one connection and starts a consistent read view before the first
    /// page. If the server cannot provide one, the ordinary per-page path is
    /// used and the outcome records the fallback for the completion message.
    pub fn with_snapshot(
        engine: &'a ExplorerEngine,
        profile_id: String,
        database: String,
        table: String,
    ) -> Self {
        let snapshot = engine
            .begin_export_snapshot(profile_id.clone())
            .ok()
            .flatten();
        let snapshot_unavailable = snapshot.is_none();
        Self {
            engine,
            profile_id,
            database,
            table,
            columns: None,
            snapshot,
            snapshot_unavailable,
        }
    }

    pub fn snapshot_unavailable(&self) -> bool {
        self.snapshot_unavailable
    }

    pub fn load_page(
        &mut self,
        request: &ExportPageRequest,
    ) -> Result<CompleteTablePage, PageLoadFailure> {
        let input = TableExportInput {
            after_primary_key: request.after_primary_key.clone(),
            offset: request.offset,
            page_size: request.page_size,
        };
        let record = match self.snapshot.as_mut() {
            Some(snapshot) => self.engine.export_table_page_in_snapshot(
                snapshot,
                self.profile_id.clone(),
                self.database.clone(),
                self.table.clone(),
                input,
                None,
            ),
            None => self.engine.export_table_page(
                self.profile_id.clone(),
                self.database.clone(),
                self.table.clone(),
                input,
                None,
            ),
        }
        .map_err(|_| ())?;
        if let Some(columns) = record.columns {
            self.columns = Some(
                columns
                    .into_iter()
                    .enumerate()
                    .map(|(index, column)| CompleteTableColumn {
                        name: column.name,
                        data_type: column.data_type,
                        nullable: column.nullable,
                        kind: record
                            .column_chunks
                            .get(index)
                            .map_or(ColumnKind::Null, |chunk| chunk.kind),
                        is_primary_key: column.column_key.eq_ignore_ascii_case("PRI"),
                    })
                    .collect(),
            );
        }
        let mut columns = self.columns.clone().ok_or(())?;
        if record.column_count as usize != columns.len()
            || record.column_chunks.len() != columns.len()
        {
            return Err(PageLoadFailure);
        }
        for (column, chunk) in columns.iter_mut().zip(&record.column_chunks) {
            column.kind = chunk.kind;
        }
        let row_count = record.row_count as usize;
        let slots = record
            .column_chunks
            .iter()
            .map(|chunk| row_to_slots(chunk, row_count))
            .collect::<Result<Vec<_>, _>>()?;
        let rows = (0..row_count)
            .map(|row| {
                record
                    .column_chunks
                    .iter()
                    .enumerate()
                    .map(|(column, chunk)| decode_chunk_cell(chunk, row, &slots[column]))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let truncated = (0..row_count)
            .map(|row| {
                record
                    .column_chunks
                    .iter()
                    .enumerate()
                    .map(|(column, chunk)| chunk_truncated(chunk, row, &slots[column]))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CompleteTablePage {
            table: self.table.clone(),
            columns,
            rows,
            truncated,
            has_more: record.has_more,
            next_primary_key: record.next_primary_key,
        })
    }
}

fn bitmap_bit(bitmap: &[u8], index: usize) -> Result<bool, ()> {
    bitmap
        .get(index / 8)
        .map(|byte| byte & (1 << (index % 8)) != 0)
        .ok_or(())
}

/// Non-null value offset for every row of one chunk, computed in one pass.
/// Returns `Result` because the export decoder treats a missing null-bitmap
/// byte as a page error rather than an implicit non-null value.
fn row_to_slots(chunk: &ColumnChunk, row_count: usize) -> Result<Vec<usize>, ()> {
    let mut slots = Vec::with_capacity(row_count);
    let mut slot = 0usize;
    for row in 0..row_count {
        slots.push(slot);
        if !bitmap_bit(&chunk.null_bitmap, row)? {
            slot += 1;
        }
    }
    Ok(slots)
}

fn decode_chunk_cell(
    chunk: &ColumnChunk,
    row: usize,
    row_to_slot: &[usize],
) -> Result<Option<String>, ()> {
    if bitmap_bit(&chunk.null_bitmap, row)? || chunk.kind == ColumnKind::Null {
        return Ok(None);
    }
    let slot = *row_to_slot.get(row).ok_or(())?;
    let value = match chunk.kind {
        ColumnKind::Null => None,
        ColumnKind::Boolean => {
            chunk
                .int64_values
                .get(slot)
                .map(|v| if *v == 0 { "0".into() } else { "1".into() })
        }
        ColumnKind::SignedInteger => chunk.int64_values.get(slot).map(ToString::to_string),
        ColumnKind::UnsignedInteger => chunk
            .int64_values
            .get(slot)
            .map(|v| (*v as u64).to_string()),
        ColumnKind::FloatingPoint => chunk.float64_values.get(slot).map(ToString::to_string),
        ColumnKind::Decimal
        | ColumnKind::Text
        | ColumnKind::Date
        | ColumnKind::DateTime
        | ColumnKind::Time
        | ColumnKind::Json => chunk.string_values.get(slot).cloned(),
        ColumnKind::Bytes => chunk.binary_values.get(slot).map(|bytes| {
            let mut out = String::with_capacity(2 + bytes.len() * 2);
            out.push_str("0x");
            for byte in bytes {
                out.push_str(&format!("{byte:02x}"));
            }
            out
        }),
    };
    value.map(Some).ok_or(())
}

fn chunk_truncated(chunk: &ColumnChunk, row: usize, row_to_slot: &[usize]) -> Result<bool, ()> {
    if bitmap_bit(&chunk.null_bitmap, row)? || chunk.kind == ColumnKind::Null {
        return Ok(false);
    }
    let slot = *row_to_slot.get(row).ok_or(())?;
    // The FFI omits an all-zero truncation bitmap to save space. Missing
    // truncation bits therefore mean false (the null bitmap is always padded).
    Ok(chunk
        .truncated_bitmap
        .get(slot / 8)
        .is_some_and(|byte| byte & (1 << (slot % 8)) != 0))
}

/// Stream all pages to a sibling partial file, replacing destination only
/// after success. `cancelled` can be set from the UI thread at any time.
pub fn export(
    table: &str,
    format: CompleteTableFormat,
    destination: &Path,
    cancelled: &AtomicBool,
    load_page: &mut PageLoader<'_>,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<usize, CompleteTableExportError> {
    let partial = partial_path(destination);
    export_with_partial(
        table,
        format,
        destination,
        &partial,
        cancelled,
        load_page,
        progress,
    )
}

fn export_with_partial(
    table: &str,
    format: CompleteTableFormat,
    destination: &Path,
    partial: &Path,
    cancelled: &AtomicBool,
    load_page: &mut PageLoader<'_>,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<usize, CompleteTableExportError> {
    // Only clean up a file that this invocation created. A name collision
    // must never remove another export's partial file.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(partial)
        .map_err(|_| CompleteTableExportError::WriteFailed)?;
    let mut buffered = BufWriter::with_capacity(64 * 1024, file);
    let result = export_to_partial(table, format, &mut buffered, cancelled, load_page, progress);
    // into_inner flushes buffered bytes and drops the File. A flush failure must
    // surface here so an incomplete partial file is never renamed into place.
    let flush = buffered
        .into_inner()
        .map(|_| ())
        .map_err(|_| CompleteTableExportError::WriteFailed);
    let result = result.and_then(|rows| flush.map(|_| rows));
    match result {
        Ok(rows) => {
            if cancelled.load(Ordering::Relaxed) {
                let _ = fs::remove_file(partial);
                return Err(CompleteTableExportError::Cancelled);
            }
            fs::rename(partial, destination).map_err(|_| {
                let _ = fs::remove_file(partial);
                CompleteTableExportError::WriteFailed
            })?;
            Ok(rows)
        }
        Err(error) => {
            let _ = fs::remove_file(partial);
            Err(error)
        }
    }
}

fn export_to_partial<W: Write>(
    table: &str,
    format: CompleteTableFormat,
    file: &mut W,
    cancelled: &AtomicBool,
    load_page: &mut PageLoader<'_>,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<usize, CompleteTableExportError> {
    let body = write_pages(table, format, file, cancelled, load_page, progress);
    let close_result = file
        .flush()
        .map_err(|_| CompleteTableExportError::WriteFailed);
    let rows = body?;
    close_result?;
    Ok(rows)
}

fn write_pages<W: Write>(
    table: &str,
    format: CompleteTableFormat,
    file: &mut W,
    cancelled: &AtomicBool,
    load_page: &mut PageLoader<'_>,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<usize, CompleteTableExportError> {
    let started = Instant::now();
    let mut cursor = None;
    let mut offset = 0u64;
    let mut total = 0usize;
    let mut pages = 0usize;
    let mut columns: Option<Vec<CompleteTableColumn>> = None;
    let mut wrote_json_row = false;
    let mut first_page = true;

    if format == CompleteTableFormat::Json {
        write_bytes(file, b"[")?;
    }
    loop {
        check_cancel(cancelled)?;
        let request = ExportPageRequest {
            after_primary_key: cursor.clone(),
            offset,
            page_size: PAGE_SIZE,
        };
        let page = load_page(&request).map_err(|_| CompleteTableExportError::ReadFailed)?;
        check_cancel(cancelled)?;
        validate_page(table, &page)?;
        if let Some(expected) = &columns {
            if !same_schema(expected, &page.columns) {
                return Err(CompleteTableExportError::InconsistentColumns);
            }
        } else {
            columns = Some(page.columns.clone());
        }
        if !page.rows.is_empty() && page.truncated.iter().flatten().any(|v| *v) {
            return Err(CompleteTableExportError::TruncatedValue);
        }
        if page.rows.is_empty() {
            if page.has_more {
                return Err(CompleteTableExportError::EmptyPageWithMoreRows);
            }
            if first_page && format == CompleteTableFormat::Csv {
                write_csv_header(file, &page.columns)?;
            }
            break;
        }

        if first_page && format == CompleteTableFormat::Csv {
            write_csv_header(file, &page.columns)?;
        }

        match format {
            CompleteTableFormat::Csv => {
                for row in &page.rows {
                    check_cancel(cancelled)?;
                    write_csv_row(file, row)?;
                }
            }
            CompleteTableFormat::Json => {
                for row in &page.rows {
                    check_cancel(cancelled)?;
                    if wrote_json_row {
                        write_bytes(file, b",")?;
                    }
                    write_json_row(file, &page.columns, row)?;
                    wrote_json_row = true;
                }
            }
            CompleteTableFormat::JsonLines => {
                for row in &page.rows {
                    check_cancel(cancelled)?;
                    write_json_row(file, &page.columns, row)?;
                    write_bytes(file, b"\n")?;
                }
            }
            CompleteTableFormat::Sql => {
                write_sql_prefix(file, table, &page.columns)?;
                write_sql_rows(file, &page.columns, &page.rows, cancelled)?;
            }
        }
        first_page = false;
        total = total.saturating_add(page.rows.len());
        pages = pages.saturating_add(1);
        progress(ExportProgress {
            rows: total,
            pages,
            elapsed_ms: elapsed_ms(started),
        });
        if !page.has_more {
            break;
        }
        if let Some(next) = page.next_primary_key {
            cursor = Some(next);
            offset = 0;
        } else {
            cursor = None;
            offset = offset.saturating_add(page.rows.len() as u64);
        }
    }
    if format == CompleteTableFormat::Json {
        write_bytes(file, b"]")?;
    }
    Ok(total)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn validate_page(table: &str, page: &CompleteTablePage) -> Result<(), CompleteTableExportError> {
    if page.table != table
        || page.columns.is_empty()
        || page.rows.len() > PAGE_SIZE as usize
        || page.rows.iter().any(|r| r.len() != page.columns.len())
        || page.truncated.len() != page.rows.len()
        || page.truncated.iter().any(|r| r.len() != page.columns.len())
    {
        return Err(CompleteTableExportError::InvalidPage);
    }
    Ok(())
}

fn same_schema(left: &[CompleteTableColumn], right: &[CompleteTableColumn]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            a.name == b.name
                && a.data_type == b.data_type
                && a.nullable == b.nullable
                && a.is_primary_key == b.is_primary_key
        })
}

fn check_cancel(cancelled: &AtomicBool) -> Result<(), CompleteTableExportError> {
    if cancelled.load(Ordering::Relaxed) {
        Err(CompleteTableExportError::Cancelled)
    } else {
        Ok(())
    }
}

fn write_bytes<W: Write>(file: &mut W, bytes: &[u8]) -> Result<(), CompleteTableExportError> {
    file.write_all(bytes)
        .map_err(|_| CompleteTableExportError::WriteFailed)
}

fn write_csv_header<W: Write>(
    file: &mut W,
    columns: &[CompleteTableColumn],
) -> Result<(), CompleteTableExportError> {
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            write_bytes(file, b",")?;
        }
        write_csv_field(file, Some(&column.name))?;
    }
    write_bytes(file, b"\r\n")
}

fn write_csv_row<W: Write>(
    file: &mut W,
    row: &[Option<String>],
) -> Result<(), CompleteTableExportError> {
    for (i, value) in row.iter().enumerate() {
        if i > 0 {
            write_bytes(file, b",")?;
        }
        write_csv_field(file, value.as_deref())?;
    }
    write_bytes(file, b"\r\n")
}

fn write_csv_field<W: Write>(
    file: &mut W,
    value: Option<&str>,
) -> Result<(), CompleteTableExportError> {
    let Some(value) = value else {
        return Ok(());
    };
    if !value.contains([',', '"', '\n', '\r']) {
        return write_bytes(file, value.as_bytes());
    }
    write_bytes(file, b"\"")?;
    let mut parts = value.as_bytes().split(|&byte| byte == b'"');
    write_bytes(file, parts.next().unwrap_or_default())?;
    for part in parts {
        write_bytes(file, b"\"\"")?;
        write_bytes(file, part)?;
    }
    write_bytes(file, b"\"")
}

fn write_json_row<W: Write>(
    file: &mut W,
    columns: &[CompleteTableColumn],
    row: &[Option<String>],
) -> Result<(), CompleteTableExportError> {
    write_bytes(file, b"{")?;
    for (index, (column, value)) in columns.iter().zip(row).enumerate() {
        if index > 0 {
            write_bytes(file, b",")?;
        }
        write_json_string(file, &column.name)?;
        write_bytes(file, b":")?;
        match value {
            None => write_bytes(file, b"null")?,
            Some(value) => write_typed_json(file, value, &column.data_type, column.kind)?,
        }
    }
    write_bytes(file, b"}")
}

fn write_sql_prefix<W: Write>(
    file: &mut W,
    table: &str,
    columns: &[CompleteTableColumn],
) -> Result<(), CompleteTableExportError> {
    write_bytes(
        file,
        format!(
            "INSERT INTO {} ({}) VALUES\n",
            quote_id(table),
            columns
                .iter()
                .map(|c| quote_id(&c.name))
                .collect::<Vec<_>>()
                .join(", ")
        )
        .as_bytes(),
    )
}

fn write_sql_rows<W: Write>(
    file: &mut W,
    columns: &[CompleteTableColumn],
    rows: &[Vec<Option<String>>],
    cancelled: &AtomicBool,
) -> Result<(), CompleteTableExportError> {
    for (ri, row) in rows.iter().enumerate() {
        check_cancel(cancelled)?;
        if ri > 0 {
            write_bytes(file, b",\n")?;
        }
        write_bytes(file, b"(")?;
        for (ci, (column, value)) in columns.iter().zip(row).enumerate() {
            if ci > 0 {
                write_bytes(file, b", ")?;
            }
            write_sql_literal(file, value.as_deref(), column.kind, &column.data_type)?;
        }
        write_bytes(file, b")")?;
    }
    write_bytes(file, b";\n")
}

fn quote_id(value: &str) -> String {
    format!("`{}`", value.replace('`', "``"))
}
fn write_sql_string<W: Write>(file: &mut W, value: &str) -> Result<(), CompleteTableExportError> {
    write_bytes(file, b"'")?;
    for byte in value.bytes() {
        match byte {
            b'\\' => write_bytes(file, b"\\\\")?,
            b'\'' => write_bytes(file, b"''")?,
            _ => write_bytes(file, &[byte])?,
        }
    }
    write_bytes(file, b"'")
}

fn write_sql_literal<W: Write>(
    file: &mut W,
    value: Option<&str>,
    kind: ColumnKind,
    data_type: &str,
) -> Result<(), CompleteTableExportError> {
    let Some(value) = value else {
        return write_bytes(file, b"NULL");
    };
    match kind {
        ColumnKind::Boolean => match value.to_ascii_lowercase().as_str() {
            "1" | "true" => write_bytes(file, b"1"),
            "0" | "false" => write_bytes(file, b"0"),
            _ => write_sql_string(file, value),
        },
        ColumnKind::SignedInteger
        | ColumnKind::UnsignedInteger
        | ColumnKind::FloatingPoint
        | ColumnKind::Decimal => {
            if valid_number(value) {
                write_bytes(file, value.as_bytes())
            } else {
                write_sql_string(file, value)
            }
        }
        ColumnKind::Bytes => {
            let bytes = value.strip_prefix("0x").unwrap_or(value);
            if bytes.len() % 2 == 0 && bytes.bytes().all(|b| b.is_ascii_hexdigit()) {
                write_bytes(file, b"X'")?;
                for b in bytes.bytes() {
                    write_bytes(file, &[b.to_ascii_lowercase()])?;
                }
                write_bytes(file, b"'")
            } else {
                write_bytes(file, b"X'")?;
                for b in value.bytes() {
                    write_bytes(file, format!("{b:02x}").as_bytes())?;
                }
                write_bytes(file, b"'")
            }
        }
        ColumnKind::Date | ColumnKind::DateTime | ColumnKind::Time | ColumnKind::Json => {
            write_sql_string(file, value)
        }
        ColumnKind::Text | ColumnKind::Null => {
            if is_numeric_type(data_type) && valid_number(value) {
                write_bytes(file, value.as_bytes())
            } else {
                write_sql_string(file, value)
            }
        }
    }
}

fn write_json_string<W: Write>(file: &mut W, value: &str) -> Result<(), CompleteTableExportError> {
    write_bytes(file, b"\"")?;
    for ch in value.chars() {
        match ch {
            '"' => write_bytes(file, b"\\\"")?,
            '\\' => write_bytes(file, b"\\\\")?,
            '\n' => write_bytes(file, b"\\n")?,
            '\r' => write_bytes(file, b"\\r")?,
            '\t' => write_bytes(file, b"\\t")?,
            '\u{08}' => write_bytes(file, b"\\b")?,
            '\u{0c}' => write_bytes(file, b"\\f")?,
            c if (c as u32) < 0x20 => write_bytes(file, format!("\\u{:04x}", c as u32).as_bytes())?,
            c => {
                let mut buf = [0; 4];
                write_bytes(file, c.encode_utf8(&mut buf).as_bytes())?;
            }
        }
    }
    write_bytes(file, b"\"")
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

fn write_typed_json<W: Write>(
    file: &mut W,
    value: &str,
    data_type: &str,
    kind: ColumnKind,
) -> Result<(), CompleteTableExportError> {
    match kind {
        ColumnKind::Null => write_bytes(file, b"null"),
        ColumnKind::Boolean => {
            if value == "1" || value.eq_ignore_ascii_case("true") {
                write_bytes(file, b"true")
            } else if value == "0" || value.eq_ignore_ascii_case("false") {
                write_bytes(file, b"false")
            } else {
                write_json_string(file, value)
            }
        }
        ColumnKind::SignedInteger | ColumnKind::UnsignedInteger => {
            if let Some(number) = normalize_number(value) {
                write_bytes(file, number.as_bytes())
            } else {
                write_json_string(file, value)
            }
        }
        ColumnKind::FloatingPoint => {
            if let Some(number) = normalize_number(value) {
                let number = swift_float_exponent(number);
                write_bytes(file, number.as_bytes())
            } else {
                Err(CompleteTableExportError::Serialization)
            }
        }
        ColumnKind::Decimal => {
            if let Some(number) = normalize_decimal(value)
                .and_then(|number| serde_json::Number::from_str(&number).ok())
                .map(|number| number.to_string())
            {
                write_bytes(file, number.as_bytes())
            } else {
                write_json_string(file, value)
            }
        }
        ColumnKind::Json => match serde_json::from_str::<serde_json::Value>(value) {
            Ok(json) => serde_json::to_writer(file, &json).map_err(|error| {
                if error.is_io() {
                    CompleteTableExportError::WriteFailed
                } else {
                    CompleteTableExportError::Serialization
                }
            }),
            Err(_) => write_json_string(file, value),
        },
        ColumnKind::Date | ColumnKind::DateTime | ColumnKind::Time | ColumnKind::Bytes => {
            write_json_string(file, value)
        }
        ColumnKind::Text => {
            let normalized = data_type.to_ascii_lowercase();
            if normalized.contains("bool") || normalized == "tinyint(1)" {
                match value.to_ascii_lowercase().as_str() {
                    "1" | "true" => return write_bytes(file, b"true"),
                    "0" | "false" => return write_bytes(file, b"false"),
                    _ => {}
                }
            }
            if is_numeric_type(&normalized) {
                if let Some(number) = normalize_decimal(value)
                    .and_then(|number| serde_json::Number::from_str(&number).ok())
                    .map(|number| number.to_string())
                {
                    return write_bytes(file, number.as_bytes());
                }
            }
            write_json_string(file, value)
        }
    }
}

fn valid_number(value: &str) -> bool {
    serde_json::Number::from_str(value.trim().trim_start_matches('+')).is_ok()
}
fn normalize_number(value: &str) -> Option<String> {
    serde_json::Number::from_str(value)
        .ok()
        .map(|n| n.to_string())
}
fn normalize_decimal(value: &str) -> Option<String> {
    let value = value.trim();
    let (mantissa, exponent) = match value.find(['e', 'E']) {
        Some(i) => (&value[..i], Some(&value[i + 1..])),
        None => (value, None),
    };
    if exponent.is_some_and(|e| e.is_empty() || e.parse::<i32>().is_err()) {
        return None;
    }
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
    if let Some(f) = fraction {
        result.push('.');
        result.push_str(f);
    }
    if let Some(e) = exponent {
        result.push('e');
        result.push_str(e);
    }
    Some(result)
}
fn is_numeric_type(kind: &str) -> bool {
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
    .any(|s| kind.to_ascii_lowercase().contains(s))
}

fn partial_path(destination: &Path) -> PathBuf {
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = PARTIAL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    destination.with_file_name(format!(
        ".{name}.{}.{}.partial",
        std::process::id(),
        sequence
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{
        BrowsePageSize, ConnectionProfileInput, ExplorerEngine, ProfileAccessMode, ProfileEngine,
        ProfileTlsMode, TableBrowseInput,
    };
    use my_dbms_ffi::{TableSortDirection, TableSortInput};
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct LiveMysql {
        _state_dir: PathBuf,
        engine: Arc<ExplorerEngine>,
        profile_id: String,
        host: String,
        username: String,
        password: String,
        database: String,
    }

    impl LiveMysql {
        fn from_env() -> Self {
            fn var(name: &str) -> String {
                std::env::var(name)
                    .unwrap_or_else(|_| panic!("{name} must be set for live Rune export tests"))
            }

            let host = var("MYSQL_TEST_HOST");
            let port = var("MYSQL_TEST_PORT").parse().expect("MySQL port parses");
            let username = var("MYSQL_TEST_USERNAME");
            let password = var("MYSQL_TEST_PASSWORD");
            let database = var("MYSQL_TEST_DATABASE");
            let state_dir = std::env::temp_dir().join(format!(
                "rune-live-export-state-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&state_dir).expect("private temporary app state directory creates");
            let state_path = state_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned();
            let engine = ExplorerEngine::open(state_path).expect("real FFI engine opens");
            let profile = engine
                .save_profile(ConnectionProfileInput {
                    id: "rune-live-export".into(),
                    name: "Rune live export acceptance".into(),
                    host: host.clone(),
                    port,
                    username: username.clone(),
                    password: password.clone(),
                    replace_saved_password: true,
                    access_mode: ProfileAccessMode::ReadOnly,
                    tls_mode: ProfileTlsMode::Disabled,
                    default_database: Some(database.clone()),
                    folder: None,
                    engine: ProfileEngine::MySql,
                    d1_account_id: None,
                })
                .expect("isolated read-only MySQL profile saves");
            Self {
                _state_dir: state_dir,
                engine,
                profile_id: profile.id,
                host,
                username,
                password,
                database,
            }
        }

        fn source(&self, table: &str) -> FfiPageSource<'_> {
            FfiPageSource::new(
                &self.engine,
                self.profile_id.clone(),
                self.database.clone(),
                table.into(),
            )
        }

        fn destination(&self, label: &str) -> PathBuf {
            self._state_dir.join(format!("{label}.out"))
        }
    }

    impl Drop for LiveMysql {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self._state_dir);
        }
    }

    fn destination(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rune-export-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn columns() -> Vec<CompleteTableColumn> {
        vec![
            CompleteTableColumn {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                kind: ColumnKind::SignedInteger,
                is_primary_key: true,
            },
            CompleteTableColumn {
                name: "name".into(),
                data_type: "VARCHAR(255)".into(),
                nullable: true,
                kind: ColumnKind::Text,
                is_primary_key: false,
            },
        ]
    }

    fn page(rows: Vec<Vec<Option<String>>>, has_more: bool, next: bool) -> CompleteTablePage {
        let truncated = vec![vec![false; 2]; rows.len()];
        CompleteTablePage {
            table: "events".into(),
            columns: columns(),
            rows,
            truncated,
            has_more,
            next_primary_key: next.then(|| {
                vec![PrimaryKeyValueInput {
                    column: "id".into(),
                    value: "2".into(),
                }]
            }),
        }
    }

    fn run(format: CompleteTableFormat) -> String {
        let destination = destination("format");
        let cancelled = AtomicBool::new(false);
        let mut calls = 0;
        let mut loader = |request: &ExportPageRequest| {
            assert_eq!(request.page_size, PAGE_SIZE);
            calls += 1;
            if calls == 1 {
                assert_eq!(request.offset, 0);
                assert!(request.after_primary_key.is_none());
                Ok(page(
                    vec![vec![Some("1".into()), Some("Ada, \"A\"".into())]],
                    true,
                    true,
                ))
            } else {
                assert_eq!(request.offset, 0);
                assert_eq!(request.after_primary_key.as_ref().unwrap()[0].value, "2");
                Ok(page(vec![vec![Some("2".into()), None]], false, false))
            }
        };
        let mut progress = |_| {};
        assert_eq!(
            export(
                "events",
                format,
                &destination,
                &cancelled,
                &mut loader,
                &mut progress
            )
            .unwrap(),
            2
        );
        assert_eq!(calls, 2);
        let output = fs::read_to_string(&destination).unwrap();
        let _ = fs::remove_file(destination);
        output
    }

    #[test]
    fn empty_terminal_page_does_not_repeat_csv_header() {
        let path = destination("terminal-empty");
        let cancelled = AtomicBool::new(false);
        let mut calls = 0;
        let mut loader = |_: &ExportPageRequest| {
            calls += 1;
            Ok(if calls == 1 {
                page(
                    vec![vec![Some("1".into()), Some("Ada".into())]],
                    true,
                    false,
                )
            } else {
                page(vec![], false, false)
            })
        };
        let mut reports = Vec::new();
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Csv,
                &path,
                &cancelled,
                &mut loader,
                &mut |report| reports.push(report)
            )
            .unwrap(),
            1
        );
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].rows, 1);
        assert_eq!(reports[0].pages, 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "id,name\r\n1,Ada\r\n");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn partial_name_collision_preserves_existing_files() {
        let path = destination("collision");
        let partial = path.with_extension("partial");
        fs::write(&path, "existing destination").unwrap();
        fs::write(&partial, "another operation").unwrap();
        let error = export_with_partial(
            "events",
            CompleteTableFormat::Csv,
            &path,
            &partial,
            &AtomicBool::new(false),
            &mut |_| panic!("must not fetch after collision"),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error, CompleteTableExportError::WriteFailed);
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing destination");
        assert_eq!(fs::read_to_string(&partial).unwrap(), "another operation");
        fs::remove_file(path).unwrap();
        fs::remove_file(partial).unwrap();
    }

    #[test]
    fn flush_failure_is_reported_as_write_failure() {
        struct FailingFlush;

        impl Write for FailingFlush {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("simulated flush failure"))
            }
        }

        let mut writer = FailingFlush;
        let mut loader =
            |_: &ExportPageRequest| Ok(page(vec![vec![Some("1".into()), None]], false, false));
        assert_eq!(
            export_to_partial(
                "events",
                CompleteTableFormat::Csv,
                &mut writer,
                &AtomicBool::new(false),
                &mut loader,
                &mut |_| {},
            ),
            Err(CompleteTableExportError::WriteFailed)
        );
    }

    #[test]
    fn sql_row_writer_checks_cancellation_before_writing() {
        let path = destination("sql-cancel");
        let mut file = File::create(&path).unwrap();
        assert_eq!(
            write_sql_rows(
                &mut file,
                &columns(),
                &[vec![Some("1".into()), None]],
                &AtomicBool::new(true)
            ),
            Err(CompleteTableExportError::Cancelled)
        );
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn formats_match_complete_table_swift_shapes_and_page_semantics() {
        assert_eq!(
            run(CompleteTableFormat::Csv),
            "id,name\r\n1,\"Ada, \"\"A\"\"\"\r\n2,\r\n"
        );
        assert_eq!(
            run(CompleteTableFormat::Json),
            "[{\"id\":1,\"name\":\"Ada, \\\"A\\\"\"},{\"id\":2,\"name\":null}]"
        );
        assert_eq!(
            run(CompleteTableFormat::JsonLines),
            "{\"id\":1,\"name\":\"Ada, \\\"A\\\"\"}\n{\"id\":2,\"name\":null}\n"
        );
        assert_eq!(
            run(CompleteTableFormat::Sql),
            "INSERT INTO `events` (`id`, `name`) VALUES\n(1, 'Ada, \"A\"');\nINSERT INTO `events` (`id`, `name`) VALUES\n(2, NULL);\n"
        );
    }

    #[test]
    fn typed_float_json_matches_swift_exponent_bytes() {
        let path = destination("float-exponent");
        for (value, expected) in [
            ("1e21", "1e+21"),
            ("1e-7", "1e-07"),
            ("1e7", "1e+07"),
            ("1e-12", "1e-12"),
        ] {
            let mut file = File::create(&path).unwrap();
            write_typed_json(&mut file, value, "DOUBLE", ColumnKind::FloatingPoint).unwrap();
            drop(file);
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                expected,
                "float {value}"
            );
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn typed_boolean_json_matches_swift_case_insensitive_values() {
        let path = destination("boolean-case");
        for (value, expected) in [("True", "true"), ("FaLsE", "false")] {
            let mut file = File::create(&path).unwrap();
            write_typed_json(&mut file, value, "BOOLEAN", ColumnKind::Boolean).unwrap();
            drop(file);
            assert_eq!(fs::read_to_string(&path).unwrap(), expected, "bool {value}");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn csv_field_bulk_write_is_byte_identical_to_per_byte_reference() {
        fn reference(value: Option<&str>, out: &mut Vec<u8>) {
            let Some(value) = value else {
                return;
            };
            if value.contains([',', '"', '\n', '\r']) {
                out.extend_from_slice(b"\"");
                for byte in value.bytes() {
                    if byte == b'"' {
                        out.extend_from_slice(b"\"\"");
                    } else {
                        out.push(byte);
                    }
                }
                out.extend_from_slice(b"\"");
            } else {
                out.extend_from_slice(value.as_bytes());
            }
        }

        let cases: Vec<Option<&str>> = vec![
            None,
            Some(""),
            Some("plain"),
            Some("a,b"),
            Some("a\"b"),
            Some("\"\""),
            Some("\""),
            Some("\"leading"),
            Some("trailing\""),
            Some("line1\r\nline2"),
            Some("cr\ronly"),
            Some("lf\nonly"),
            Some("a,b\"c\r\nd"),
            Some("naïve, café \"日本語\"\r\n😊"),
        ];
        for value in cases {
            let mut expected = Vec::new();
            reference(value, &mut expected);
            let mut actual = Vec::new();
            write_csv_field(&mut actual, value).unwrap();
            assert_eq!(actual, expected, "value {value:?}");
        }
    }

    #[test]
    fn all_null_page_does_not_make_cell_kind_a_schema_change() {
        let destination = destination("null-kind-transition");
        let cancelled = AtomicBool::new(false);
        let mut calls = 0;
        let mut loader = |request: &ExportPageRequest| {
            calls += 1;
            if calls == 1 {
                assert!(request.after_primary_key.is_none());
                let mut all_null = page(vec![vec![Some("1".into()), None]], true, true);
                all_null.columns[1].kind = ColumnKind::Null;
                Ok(all_null)
            } else {
                assert!(request.after_primary_key.is_some());
                Ok(page(
                    vec![vec![Some("2".into()), Some("text".into())]],
                    false,
                    false,
                ))
            }
        };
        let mut progress = |_| {};
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Json,
                &destination,
                &cancelled,
                &mut loader,
                &mut progress,
            )
            .unwrap(),
            2
        );
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            "[{\"id\":1,\"name\":null},{\"id\":2,\"name\":\"text\"}]"
        );
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn cancellation_and_page_failure_remove_partial_and_preserve_destination() {
        for cancel in [true, false] {
            let destination = destination("failure");
            fs::write(&destination, "prior file").unwrap();
            let cancelled = AtomicBool::new(false);
            let mut loader = |_: &ExportPageRequest| {
                if cancel {
                    cancelled.store(true, Ordering::Relaxed);
                    Ok(page(
                        vec![vec![Some("1".into()), Some("x".into())]],
                        false,
                        false,
                    ))
                } else {
                    Err(PageLoadFailure)
                }
            };
            let mut progress = |_| {};
            let error = export(
                "events",
                CompleteTableFormat::Csv,
                &destination,
                &cancelled,
                &mut loader,
                &mut progress,
            )
            .unwrap_err();
            assert_eq!(
                error,
                if cancel {
                    CompleteTableExportError::Cancelled
                } else {
                    CompleteTableExportError::ReadFailed
                }
            );
            assert_eq!(
                error.to_string(),
                if cancel {
                    "Export cancelled."
                } else {
                    "The table could not be read for export."
                }
            );
            assert_eq!(fs::read_to_string(&destination).unwrap(), "prior file");
            assert!(!fs::read_dir(destination.parent().unwrap())
                .unwrap()
                .flatten()
                .any(
                    |entry| entry.file_name().to_string_lossy().starts_with(&format!(
                        ".{}.",
                        destination.file_name().unwrap().to_string_lossy()
                    )) && entry.file_name().to_string_lossy().ends_with(".partial")
                ));
            fs::remove_file(destination).unwrap();
        }
    }

    #[test]
    fn empty_table_csv_keeps_header_and_large_export_never_requests_unbounded_page() {
        let path = destination("empty");
        let cancelled = AtomicBool::new(false);
        let mut loader = |request: &ExportPageRequest| {
            assert_eq!(request.page_size, PAGE_SIZE);
            Ok(page(vec![], false, false))
        };
        let mut progress = |_| {};
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Csv,
                &path,
                &cancelled,
                &mut loader,
                &mut progress
            )
            .unwrap(),
            0
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "id,name\r\n");
        fs::remove_file(path).unwrap();

        let path = destination("bounded");
        let mut total = 0usize;
        let mut pages = 0usize;
        let mut loader = |request: &ExportPageRequest| {
            assert_eq!(request.page_size, PAGE_SIZE);
            pages += 1;
            let remaining = 450 - total;
            let count = remaining.min(PAGE_SIZE as usize);
            total += count;
            Ok(CompleteTablePage {
                table: "events".into(),
                columns: columns(),
                rows: (0..count)
                    .map(|n| vec![Some((total - count + n).to_string()), Some("v".into())])
                    .collect(),
                truncated: vec![vec![false; 2]; count],
                has_more: total < 450,
                next_primary_key: (total < 450).then(|| {
                    vec![PrimaryKeyValueInput {
                        column: "id".into(),
                        value: total.to_string(),
                    }]
                }),
            })
        };
        let mut reports = Vec::new();
        let mut progress = |report: ExportProgress| reports.push(report);
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::JsonLines,
                &path,
                &cancelled,
                &mut loader,
                &mut progress
            )
            .unwrap(),
            450
        );
        assert_eq!(pages, 3);
        assert_eq!(
            reports.iter().map(|report| report.rows).collect::<Vec<_>>(),
            [200, 400, 450]
        );
        assert_eq!(
            reports
                .iter()
                .map(|report| report.pages)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(reports
            .windows(2)
            .all(|window| window[0].elapsed_ms <= window[1].elapsed_ms));
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 450);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn progress_is_bounded_cumulative_and_emitted_for_every_written_page() {
        let path = destination("progress-detail");
        let cancelled = AtomicBool::new(false);
        let mut calls = 0;
        let mut loader = |request: &ExportPageRequest| {
            calls += 1;
            assert_eq!(request.page_size, PAGE_SIZE);
            match calls {
                1 => {
                    assert_eq!(request.offset, 0);
                    assert!(request.after_primary_key.is_none());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    Ok(page(
                        vec![
                            vec![Some("1".into()), Some("a".into())],
                            vec![Some("2".into()), Some("b".into())],
                        ],
                        true,
                        true,
                    ))
                }
                2 => {
                    assert_eq!(request.offset, 0);
                    assert!(request.after_primary_key.is_some());
                    Ok(page(
                        vec![vec![Some("3".into()), Some("c".into())]],
                        true,
                        false,
                    ))
                }
                3 => {
                    assert_eq!(request.offset, 1);
                    assert!(request.after_primary_key.is_none());
                    Ok(page(
                        vec![
                            vec![Some("4".into()), Some("d".into())],
                            vec![Some("5".into()), Some("e".into())],
                            vec![Some("6".into()), Some("f".into())],
                        ],
                        true,
                        false,
                    ))
                }
                4 => {
                    assert_eq!(request.offset, 4);
                    assert!(request.after_primary_key.is_none());
                    Ok(page(
                        vec![vec![Some("7".into()), Some("g".into())]],
                        false,
                        false,
                    ))
                }
                _ => unreachable!("the export stops after the terminal page"),
            }
        };
        let mut reports = Vec::new();
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Csv,
                &path,
                &cancelled,
                &mut loader,
                &mut |report: ExportProgress| reports.push(report)
            )
            .unwrap(),
            7
        );
        assert_eq!(calls, 4);
        assert_eq!(
            reports.iter().map(|report| report.rows).collect::<Vec<_>>(),
            [2, 3, 6, 7]
        );
        assert_eq!(
            reports
                .iter()
                .map(|report| report.pages)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert!(reports[0].elapsed_ms >= 5, "{reports:?}");
        assert!(
            reports
                .windows(2)
                .all(|window| window[0].elapsed_ms <= window[1].elapsed_ms),
            "{reports:?}"
        );
        assert_eq!(reports.last().unwrap().rows, 7);
        assert_eq!(reports.last().unwrap().pages, 4);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "id,name\r\n1,a\r\n2,b\r\n3,c\r\n4,d\r\n5,e\r\n6,f\r\n7,g\r\n"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn schema_change_empty_more_truncation_and_oversized_page_are_rejected() {
        let destination = destination("invalid-pages");
        let cancelled = AtomicBool::new(false);
        for (case, expected) in [
            (0, CompleteTableExportError::InconsistentColumns),
            (1, CompleteTableExportError::EmptyPageWithMoreRows),
            (2, CompleteTableExportError::TruncatedValue),
            (3, CompleteTableExportError::InvalidPage),
        ] {
            let mut calls = 0;
            let mut loader = move |_: &ExportPageRequest| {
                calls += 1;
                match (case, calls) {
                    (0, 1) => Ok(page(
                        vec![vec![Some("1".into()), Some("x".into())]],
                        true,
                        true,
                    )),
                    (0, _) => {
                        let mut changed =
                            page(vec![vec![Some("2".into()), Some("y".into())]], false, false);
                        changed.columns[1].name = "renamed".into();
                        Ok(changed)
                    }
                    (1, _) => Ok(page(vec![], true, true)),
                    (2, _) => {
                        let mut truncated = page(
                            vec![vec![Some("1".into()), Some("preview".into())]],
                            false,
                            false,
                        );
                        truncated.truncated[0][1] = true;
                        Ok(truncated)
                    }
                    (3, _) => {
                        let mut oversized = page(vec![], false, false);
                        oversized.rows =
                            vec![vec![Some("1".into()), Some("x".into())]; PAGE_SIZE as usize + 1];
                        oversized.truncated = vec![vec![false; 2]; oversized.rows.len()];
                        Ok(oversized)
                    }
                    _ => unreachable!(),
                }
            };
            let mut progress = |_| {};
            assert_eq!(
                export(
                    "events",
                    CompleteTableFormat::Csv,
                    &destination,
                    &cancelled,
                    &mut loader,
                    &mut progress
                )
                .unwrap_err(),
                expected
            );
            assert!(!destination.exists());
        }
    }

    #[test]
    fn ffi_chunk_decoder_preserves_raw_null_binary_and_truncation() {
        let text = ColumnChunk {
            kind: ColumnKind::Text,
            null_bitmap: vec![0b0000_0010],
            int64_values: vec![],
            float64_values: vec![],
            string_values: vec!["raw value".into(), "complete".into()],
            binary_values: vec![],
            truncated_bitmap: vec![0b0000_0010],
        };
        let text_slots = row_to_slots(&text, 3).unwrap();
        assert_eq!(
            decode_chunk_cell(&text, 0, &text_slots).unwrap(),
            Some("raw value".into())
        );
        assert!(!chunk_truncated(&text, 0, &text_slots).unwrap());
        assert_eq!(decode_chunk_cell(&text, 1, &text_slots).unwrap(), None);
        assert_eq!(
            decode_chunk_cell(&text, 2, &text_slots).unwrap(),
            Some("complete".into())
        );
        assert!(chunk_truncated(&text, 2, &text_slots).unwrap());

        let bytes = ColumnChunk {
            kind: ColumnKind::Bytes,
            null_bitmap: vec![0],
            int64_values: vec![],
            float64_values: vec![],
            string_values: vec![],
            binary_values: vec![vec![0x00, 0xA5]],
            truncated_bitmap: vec![0],
        };
        let bytes_slots = row_to_slots(&bytes, 1).unwrap();
        assert_eq!(
            decode_chunk_cell(&bytes, 0, &bytes_slots).unwrap(),
            Some("0x00a5".into())
        );

        let no_truncation_bitmap = ColumnChunk {
            kind: ColumnKind::Text,
            null_bitmap: vec![0],
            int64_values: vec![],
            float64_values: vec![],
            string_values: vec!["ordinary".into()],
            binary_values: vec![],
            truncated_bitmap: vec![],
        };
        let no_truncation_slots = row_to_slots(&no_truncation_bitmap, 1).unwrap();
        assert!(!chunk_truncated(&no_truncation_bitmap, 0, &no_truncation_slots).unwrap());
    }

    // Oracles: the exact per-row quadratic computation the precomputed slots
    // replaced. Kept verbatim so a future change to slots cannot silently
    // alter NULL, value, or truncation semantics.
    fn legacy_slot(chunk: &ColumnChunk, row: usize) -> Result<usize, ()> {
        (0..row).try_fold(0usize, |slot, previous| {
            Ok::<_, ()>(slot + usize::from(!bitmap_bit(&chunk.null_bitmap, previous)?))
        })
    }

    fn legacy_decode_chunk_cell(chunk: &ColumnChunk, row: usize) -> Result<Option<String>, ()> {
        if bitmap_bit(&chunk.null_bitmap, row)? || chunk.kind == ColumnKind::Null {
            return Ok(None);
        }
        let mut slot = 0usize;
        for previous in 0..row {
            if !bitmap_bit(&chunk.null_bitmap, previous)? {
                slot += 1;
            }
        }
        let value = match chunk.kind {
            ColumnKind::Null => None,
            ColumnKind::Boolean => {
                chunk
                    .int64_values
                    .get(slot)
                    .map(|v| if *v == 0 { "0".into() } else { "1".into() })
            }
            ColumnKind::SignedInteger => chunk.int64_values.get(slot).map(ToString::to_string),
            ColumnKind::UnsignedInteger => chunk
                .int64_values
                .get(slot)
                .map(|v| (*v as u64).to_string()),
            ColumnKind::FloatingPoint => chunk.float64_values.get(slot).map(ToString::to_string),
            ColumnKind::Decimal
            | ColumnKind::Text
            | ColumnKind::Date
            | ColumnKind::DateTime
            | ColumnKind::Time
            | ColumnKind::Json => chunk.string_values.get(slot).cloned(),
            ColumnKind::Bytes => chunk.binary_values.get(slot).map(|bytes| {
                let mut out = String::with_capacity(2 + bytes.len() * 2);
                out.push_str("0x");
                for byte in bytes {
                    out.push_str(&format!("{byte:02x}"));
                }
                out
            }),
        };
        value.map(Some).ok_or(())
    }

    fn legacy_chunk_truncated(chunk: &ColumnChunk, row: usize) -> Result<bool, ()> {
        if bitmap_bit(&chunk.null_bitmap, row)? || chunk.kind == ColumnKind::Null {
            return Ok(false);
        }
        let slot = legacy_slot(chunk, row)?;
        Ok(chunk
            .truncated_bitmap
            .get(slot / 8)
            .is_some_and(|byte| byte & (1 << (slot % 8)) != 0))
    }

    fn patterned_chunk(
        kind: ColumnKind,
        null_pattern: &[bool],
        int64_values: Vec<i64>,
        float64_values: Vec<f64>,
        string_values: Vec<String>,
        binary_values: Vec<Vec<u8>>,
        truncated_bitmap: Vec<u8>,
    ) -> ColumnChunk {
        let mut null_bitmap = vec![0u8; (null_pattern.len() + 7) / 8];
        for (row, is_null) in null_pattern.iter().enumerate() {
            if *is_null {
                null_bitmap[row / 8] |= 1 << (row % 8);
            }
        }
        ColumnChunk {
            kind,
            null_bitmap,
            int64_values,
            float64_values,
            string_values,
            binary_values,
            truncated_bitmap,
        }
    }

    #[test]
    fn row_to_slots_match_quadratic_decoder_over_mixed_null_pages() {
        // 20 rows span three null-bitmap bytes; the two patterns differ so a
        // wrong slot cannot hide behind an all-null or all-present column.
        // Before: O(rows^2 x columns) bitmap probes per page. After: one
        // O(rows x columns) pass; allocation is O(rows x columns) slots.
        let row_count = 20usize;
        let pattern_a: Vec<bool> = (0..row_count)
            .map(|row| matches!(row, 0 | 3 | 4 | 9 | 10 | 11 | 17))
            .collect();
        let pattern_b: Vec<bool> = (0..row_count)
            .map(|row| matches!(row, 1 | 2 | 7 | 8 | 15 | 19))
            .collect();

        let text = patterned_chunk(
            ColumnKind::Text,
            &pattern_a,
            vec![],
            vec![],
            (0..13).map(|n| format!("text-{n}")).collect(),
            vec![],
            vec![0b0000_0100, 0b1000_0000], // truncation on value slots 2 and 15
        );
        let integers = patterned_chunk(
            ColumnKind::SignedInteger,
            &pattern_b,
            (0..14).map(|n| -n as i64).collect(),
            vec![],
            vec![],
            vec![],
            vec![],
        );
        let booleans = patterned_chunk(
            ColumnKind::Boolean,
            &pattern_a,
            (0..13).map(|n| n % 2).collect(),
            vec![],
            vec![],
            vec![],
            vec![],
        );
        let bytes = patterned_chunk(
            ColumnKind::Bytes,
            &pattern_b,
            vec![],
            vec![],
            vec![],
            (0..14).map(|n| vec![n as u8, 0xA5]).collect(),
            vec![0b0000_0011],
        );
        let floats = patterned_chunk(
            ColumnKind::FloatingPoint,
            &pattern_a,
            vec![],
            (0..13).map(|n| n as f64 * 0.5).collect(),
            vec![],
            vec![],
            vec![],
        );
        let nulls = patterned_chunk(
            ColumnKind::Null,
            &pattern_a,
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
        );
        let no_truncation_bitmap = patterned_chunk(
            ColumnKind::Text,
            &pattern_b,
            vec![],
            vec![],
            (0..14).map(|n| format!("plain-{n}")).collect(),
            vec![],
            vec![],
        );

        for chunk in [
            text,
            integers,
            booleans,
            bytes,
            floats,
            nulls,
            no_truncation_bitmap,
        ] {
            let slots = row_to_slots(&chunk, row_count).unwrap();
            assert_eq!(slots.len(), row_count);
            for row in 0..row_count {
                let legacy = legacy_slot(&chunk, row).unwrap();
                assert_eq!(slots[row], legacy, "slot for row {row}");
                assert_eq!(
                    decode_chunk_cell(&chunk, row, &slots).unwrap(),
                    legacy_decode_chunk_cell(&chunk, row).unwrap(),
                    "value for row {row}"
                );
                assert_eq!(
                    chunk_truncated(&chunk, row, &slots).unwrap(),
                    legacy_chunk_truncated(&chunk, row).unwrap(),
                    "truncation for row {row}"
                );
                // A NULL row still carries a slot (the next non-null value's)
                // but must decode to no value and no truncation.
                if chunk.null_bitmap[row / 8] & (1 << (row % 8)) != 0 {
                    assert_eq!(decode_chunk_cell(&chunk, row, &slots).unwrap(), None);
                    assert!(!chunk_truncated(&chunk, row, &slots).unwrap());
                }
            }
        }
    }

    #[test]
    #[ignore = "requires the disposable MySQL 8 fixture from scripts/test-integration.sh"]
    fn live_mysql_export_worker_walks_every_large_table_row_once_in_primary_key_order() {
        let live = LiveMysql::from_env();
        let destination = live.destination("export-heavy");
        let cancelled = AtomicBool::new(false);
        let mut source = live.source("export_heavy");
        let mut observed_ids = Vec::new();
        let mut requests = Vec::new();
        let mut progress_rows = Vec::new();
        let rows = export(
            "export_heavy",
            CompleteTableFormat::Csv,
            &destination,
            &cancelled,
            &mut |request| {
                assert_eq!(request.page_size, PAGE_SIZE);
                assert_eq!(request.offset, 0, "a primary key uses keyset paging");
                requests.push(request.clone());
                let page = source.load_page(request)?;
                observed_ids.extend(
                    page.rows
                        .iter()
                        .map(|row| row[0].as_deref().unwrap().parse::<u64>().unwrap()),
                );
                Ok(page)
            },
            &mut |report: ExportProgress| progress_rows.push(report.rows),
        )
        .expect("live export completes");

        assert_eq!(rows, 12_340);
        assert_eq!(requests.len(), 62);
        assert!(requests[0].after_primary_key.is_none());
        assert!(requests[1..]
            .iter()
            .all(|request| request.after_primary_key.is_some()));
        assert_eq!(observed_ids, (1..=12_340).collect::<Vec<_>>());
        assert_eq!(progress_rows.last(), Some(&12_340));
        assert_eq!(
            fs::read_to_string(destination).unwrap().lines().count(),
            12_341
        );
    }

    #[test]
    #[ignore = "requires the disposable MySQL 8 fixture from scripts/test-integration.sh"]
    fn live_mysql_typed_values_are_complete_and_serialize_in_all_export_formats() {
        let live = LiveMysql::from_env();
        let table = "types_kitchen";
        let browse = live
            .engine
            .browse_page(
                live.profile_id.clone(),
                live.database.clone(),
                table.into(),
                TableBrowseInput {
                    offset: 0,
                    page_size: BrowsePageSize::TwentyFive,
                    // Match the complete export's primary-key order so the
                    // preview and raw value below refer to the same fixture row.
                    sort: Some(TableSortInput {
                        column: "id".into(),
                        direction: TableSortDirection::Ascending,
                    }),
                    filters: Vec::new(),
                    default_sort: None,
                },
                None,
            )
            .expect("browse preview page loads through the real FFI");
        let mut source = live.source(table);
        let first = source
            .load_page(&ExportPageRequest {
                after_primary_key: None,
                offset: 0,
                page_size: PAGE_SIZE,
            })
            .expect("complete export page loads through the real FFI adapter");

        let col = |name: &str| {
            first
                .columns
                .iter()
                .position(|column| column.name == name)
                .unwrap()
        };
        let long_text = col("long_text");
        let complete_text = first.rows[0][long_text].as_deref().unwrap();
        assert_eq!(complete_text.len(), 1_205);
        let browse_text = &browse.column_chunks[long_text].string_values[0];
        let browse_id = browse
            .columns
            .as_ref()
            .unwrap()
            .iter()
            .position(|column| column.name == "id")
            .unwrap();
        assert_eq!(browse.effective_sort.as_ref().unwrap().column, "id");
        assert_eq!(
            browse.effective_sort.as_ref().unwrap().direction,
            TableSortDirection::Ascending
        );
        assert_eq!(browse.column_chunks[browse_id].int64_values[0], 1);
        assert_eq!(first.rows[0][col("id")].as_deref(), Some("1"));
        assert!(browse.column_chunks[long_text]
            .truncated_bitmap
            .iter()
            .any(|byte| *byte != 0));
        assert!(complete_text.starts_with(browse_text));
        assert!(complete_text.len() > browse_text.len());
        assert!(!first.truncated.iter().flatten().any(|truncated| *truncated));
        assert_eq!(
            first.rows[1][col("short_text")].as_deref(),
            Some("日本語テキスト 🚀 emoji ✓")
        );
        assert_eq!(first.rows[1][col("doc")], Some("[]".into()));
        assert_eq!(first.rows[1][col("payload")], None);
        assert_eq!(first.rows[0][col("payload")].as_deref(), Some("0x00ff10"));
        assert_eq!(first.rows[1][col("small_int")], None);

        for format in [
            CompleteTableFormat::Csv,
            CompleteTableFormat::Json,
            CompleteTableFormat::JsonLines,
            CompleteTableFormat::Sql,
        ] {
            let destination = live.destination(match format {
                CompleteTableFormat::Csv => "typed.csv",
                CompleteTableFormat::Json => "typed.json",
                CompleteTableFormat::JsonLines => "typed.jsonl",
                CompleteTableFormat::Sql => "typed.sql",
            });
            let mut source = live.source(table);
            let rows = export(
                table,
                format,
                &destination,
                &AtomicBool::new(false),
                &mut |request| source.load_page(request),
                &mut |_| {},
            )
            .expect("typed fixture export succeeds");
            assert_eq!(rows, 4);
            let output = fs::read_to_string(destination).unwrap();
            assert!(output.contains("日本語テキスト 🚀 emoji ✓"));
            match format {
                CompleteTableFormat::Csv => {
                    assert!(output.starts_with("id,flag,small_int,"));
                    assert!(output.contains("0x00ff10"));
                }
                CompleteTableFormat::Json | CompleteTableFormat::JsonLines => {
                    let values = if format == CompleteTableFormat::Json {
                        serde_json::from_str::<Vec<serde_json::Value>>(&output).unwrap()
                    } else {
                        output
                            .lines()
                            .map(serde_json::from_str::<serde_json::Value>)
                            .collect::<Result<Vec<_>, _>>()
                            .unwrap()
                    };
                    assert_eq!(values.len(), 4);
                    assert_eq!(values[0]["id"], 1);
                    assert_eq!(
                        values[0]["doc"],
                        serde_json::json!({"kind":"order", "total":12.5, "items":[1,2,3]})
                    );
                    assert_eq!(values[0]["payload"], "0x00ff10");
                    assert_eq!(values[1]["doc"], serde_json::json!([]));
                    assert_eq!(values[1]["small_int"], serde_json::Value::Null);
                }
                CompleteTableFormat::Sql => {
                    assert!(output.contains("X'00ff10'"));
                    assert!(output.contains("NULL"));
                    assert!(output.contains("'日本語テキスト 🚀 emoji ✓'"));
                }
            }
        }
    }

    #[test]
    #[ignore = "requires the disposable MySQL 8 fixture from scripts/test-integration.sh"]
    fn live_mysql_cancel_and_read_failure_clean_partial_preserve_destination_and_hide_credentials()
    {
        let live = LiveMysql::from_env();
        let destination = live.destination("preserved.csv");
        fs::write(&destination, "previous export").unwrap();
        let cancelled = AtomicBool::new(false);
        let mut source = live.source("export_heavy");
        let cancelled_result = export(
            "export_heavy",
            CompleteTableFormat::Csv,
            &destination,
            &cancelled,
            &mut |request| source.load_page(request),
            &mut |report: ExportProgress| {
                if report.rows >= PAGE_SIZE as usize {
                    cancelled.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(cancelled_result, Err(CompleteTableExportError::Cancelled));
        assert_eq!(fs::read_to_string(&destination).unwrap(), "previous export");
        assert_no_partial_files(&live._state_dir, "preserved.csv");

        let missing_destination = live.destination("missing-table.csv");
        let mut missing_source = live.source("table_that_does_not_exist");
        let read_result = export(
            "table_that_does_not_exist",
            CompleteTableFormat::Csv,
            &missing_destination,
            &AtomicBool::new(false),
            &mut |request| missing_source.load_page(request),
            &mut |_| {},
        );
        let diagnostic = read_result.unwrap_err().to_string();
        assert_eq!(diagnostic, "The table could not be read for export.");
        for secret in [&live.host, &live.username, &live.password] {
            assert!(!diagnostic.contains(secret));
        }
        assert_no_partial_files(&live._state_dir, "missing-table.csv");
    }

    fn assert_no_partial_files(directory: &Path, destination_name: &str) {
        let prefix = format!(".{destination_name}.");
        assert!(!fs::read_dir(directory).unwrap().flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&prefix) && name.ends_with(".partial")
        }));
    }

    fn isolated_fixture_engine(label: &str) -> (std::path::PathBuf, Arc<ExplorerEngine>) {
        let dir = std::env::temp_dir().join(format!(
            "mydbms-rune-export-adapter-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("isolated engine directory");
        let engine = ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated engine opens");
        (dir, engine)
    }

    #[test]
    fn ffi_adapter_reports_a_missing_profile_and_a_missing_snapshot() {
        let (dir, engine) = isolated_fixture_engine("adapter");
        let mut source = FfiPageSource::new(
            &engine,
            "not-saved".into(),
            "tenant".into(),
            "events".into(),
        );
        let error = source
            .load_page(&ExportPageRequest {
                after_primary_key: None,
                offset: 0,
                page_size: PAGE_SIZE,
            })
            .unwrap_err();
        assert_eq!(error, PageLoadFailure);

        let source = FfiPageSource::with_snapshot(
            &engine,
            "not-saved".into(),
            "tenant".into(),
            "events".into(),
        );
        assert!(source.snapshot_unavailable());
        drop(source);
        drop(engine);
        let _ = fs::remove_dir_all(&dir);
    }

    fn column(name: &str, data_type: &str, kind: ColumnKind) -> CompleteTableColumn {
        CompleteTableColumn {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            kind,
            is_primary_key: false,
        }
    }

    fn typed_json(
        value: &str,
        data_type: &str,
        kind: ColumnKind,
    ) -> Result<String, CompleteTableExportError> {
        let mut bytes = Vec::new();
        write_typed_json(&mut bytes, value, data_type, kind)?;
        Ok(String::from_utf8(bytes).expect("serialized JSON is UTF-8"))
    }

    #[test]
    fn typed_json_covers_decimal_json_and_text_numeric_variants() {
        assert_eq!(
            typed_json("12.3400", "DECIMAL", ColumnKind::Decimal).unwrap(),
            "12.34"
        );
        assert_eq!(
            typed_json("not-a-number", "DECIMAL", ColumnKind::Decimal).unwrap(),
            "\"not-a-number\""
        );
        assert_eq!(
            typed_json("not-a-number", "DOUBLE", ColumnKind::FloatingPoint).unwrap_err(),
            CompleteTableExportError::Serialization
        );
        assert_eq!(
            typed_json("{\"a\":[1,2]}", "JSON", ColumnKind::Json).unwrap(),
            "{\"a\":[1,2]}"
        );
        assert_eq!(
            typed_json("broken json", "JSON", ColumnKind::Json).unwrap(),
            "\"broken json\""
        );
        assert_eq!(
            typed_json("true", "TINYINT(1)", ColumnKind::Text).unwrap(),
            "true"
        );
        assert_eq!(
            typed_json("0", "BOOLEAN", ColumnKind::Text).unwrap(),
            "false"
        );
        assert_eq!(typed_json("42", "BIGINT", ColumnKind::Text).unwrap(), "42");
        assert_eq!(
            typed_json("plain", "VARCHAR(20)", ColumnKind::Text).unwrap(),
            "\"plain\""
        );
    }

    #[test]
    fn sql_row_writer_honours_cancellation_before_writing_any_row() {
        let columns = [column("id", "BIGINT", ColumnKind::SignedInteger)];
        let rows = [vec![Some("1".into())]];
        let cancelled = AtomicBool::new(true);
        let mut bytes = Vec::new();
        assert_eq!(
            write_sql_rows(&mut bytes, &columns, &rows, &cancelled),
            Err(CompleteTableExportError::Cancelled)
        );
        assert!(bytes.is_empty());

        let two_rows = [vec![Some("1".into())], vec![Some("2".into())]];
        let mut bytes = Vec::new();
        write_sql_rows(&mut bytes, &columns, &two_rows, &AtomicBool::new(false)).unwrap();
        let sql = String::from_utf8(bytes).unwrap();
        assert!(sql.contains("(1),\n(2);"));
    }

    #[derive(Default)]
    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "controlled write failure",
            ))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn json_writer_maps_a_failed_sink_to_write_failed() {
        let mut writer = FailingWriter;
        assert_eq!(
            write_typed_json(&mut writer, "{\"a\":1}", "JSON", ColumnKind::Json),
            Err(CompleteTableExportError::WriteFailed)
        );
        assert_eq!(
            typed_json("maybe", "TINYINT(1)", ColumnKind::Text).unwrap(),
            "\"maybe\""
        );
    }

    #[test]
    fn format_conversion_and_every_diagnostic_message_match_the_native_contract() {
        assert_eq!(
            TypedExportFormat::from(CompleteTableFormat::Csv),
            TypedExportFormat::Csv
        );
        assert_eq!(
            TypedExportFormat::from(CompleteTableFormat::Json),
            TypedExportFormat::Json
        );
        assert_eq!(
            TypedExportFormat::from(CompleteTableFormat::JsonLines),
            TypedExportFormat::JsonLines
        );
        assert_eq!(
            TypedExportFormat::from(CompleteTableFormat::Sql),
            TypedExportFormat::InsertSql
        );

        for (error, message) in [
            (CompleteTableExportError::Cancelled, "Export cancelled."),
            (
                CompleteTableExportError::InvalidPage,
                "The database returned an invalid table page for export.",
            ),
            (
                CompleteTableExportError::InconsistentColumns,
                "The table columns changed while the export was running.",
            ),
            (
                CompleteTableExportError::EmptyPageWithMoreRows,
                "The database returned an empty page while reporting more rows.",
            ),
            (
                CompleteTableExportError::TruncatedValue,
                "The database returned a truncated value for export.",
            ),
            (
                CompleteTableExportError::Serialization,
                "The table page could not be formatted for export.",
            ),
            (
                CompleteTableExportError::ReadFailed,
                "The table could not be read for export.",
            ),
            (
                CompleteTableExportError::WriteFailed,
                "The export file could not be written.",
            ),
        ] {
            assert_eq!(error.to_string(), message);
        }
        assert_eq!(PageLoadFailure::from(()), PageLoadFailure);
        assert_eq!(
            PageLoadFailure.to_string(),
            "The table could not be read for export."
        );
    }

    #[test]
    fn unsigned_null_and_missing_bitmap_chunks_decode_exactly() {
        let unsigned = patterned_chunk(
            ColumnKind::UnsignedInteger,
            &[false],
            vec![-1],
            vec![],
            vec![],
            vec![],
            vec![],
        );
        let slots = row_to_slots(&unsigned, 1).unwrap();
        assert_eq!(
            decode_chunk_cell(&unsigned, 0, &slots).unwrap(),
            Some("18446744073709551615".into())
        );

        let nulls = patterned_chunk(
            ColumnKind::Null,
            &[false],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
        );
        let slots = row_to_slots(&nulls, 1).unwrap();
        assert_eq!(decode_chunk_cell(&nulls, 0, &slots).unwrap(), None);
        assert!(!chunk_truncated(&nulls, 0, &slots).unwrap());

        let missing_bitmap = patterned_chunk(
            ColumnKind::Text,
            &[],
            vec![],
            vec![],
            vec!["value".into()],
            vec![],
            vec![],
        );
        assert_eq!(row_to_slots(&missing_bitmap, 1), Err(()));
        assert_eq!(bitmap_bit(&missing_bitmap.null_bitmap, 0), Err(()));
    }

    fn serialized(
        write: impl FnOnce(&mut Vec<u8>) -> Result<(), CompleteTableExportError>,
    ) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn sql_literals_cover_null_boolean_numeric_binary_and_escaped_text() {
        assert_eq!(
            serialized(|out| write_sql_literal(out, None, ColumnKind::Text, "VARCHAR")),
            "NULL"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("TRUE"), ColumnKind::Boolean, "BOOLEAN")),
            "1"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("false"), ColumnKind::Boolean, "BOOLEAN")),
            "0"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("maybe"), ColumnKind::Boolean, "BOOLEAN")),
            "'maybe'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(
                out,
                Some("not-a-number"),
                ColumnKind::SignedInteger,
                "BIGINT"
            )),
            "'not-a-number'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("0x00Ff"), ColumnKind::Bytes, "BLOB")),
            "X'00ff'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("A5"), ColumnKind::Bytes, "BLOB")),
            "X'a5'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("0x0"), ColumnKind::Bytes, "BLOB")),
            "X'307830'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("a'b\\c"), ColumnKind::Date, "DATE")),
            "'a''b\\\\c'"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(
                out,
                Some("-4.5"),
                ColumnKind::Text,
                "DECIMAL(8,2)"
            )),
            "-4.5"
        );
        assert_eq!(
            serialized(|out| write_sql_literal(out, Some("-4.5"), ColumnKind::Text, "VARCHAR(8)")),
            "'-4.5'"
        );
        assert_eq!(quote_id("a`b"), "`a``b`");
    }

    #[test]
    fn typed_json_covers_every_kind_and_escape_shape() {
        assert_eq!(
            serialized(|out| write_typed_json(out, "anything", "ANY", ColumnKind::Null)),
            "null"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "maybe", "BOOLEAN", ColumnKind::Boolean)),
            "\"maybe\""
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "oops", "BIGINT", ColumnKind::SignedInteger)),
            "\"oops\""
        );
        let mut out = Vec::new();
        assert_eq!(
            write_typed_json(
                &mut out,
                "not-a-number",
                "DOUBLE",
                ColumnKind::FloatingPoint
            ),
            Err(CompleteTableExportError::Serialization)
        );
        assert_eq!(
            serialized(|out| write_typed_json(
                out,
                "0001.2300",
                "DECIMAL(8,2)",
                ColumnKind::Decimal
            )),
            "1.23"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "1e", "DECIMAL(8,2)", ColumnKind::Decimal)),
            "\"1e\""
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "{\"a\":1}", "JSON", ColumnKind::Json)),
            "{\"a\":1}"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "not json", "JSON", ColumnKind::Json)),
            "\"not json\""
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "TRUE", "BOOLEAN", ColumnKind::Text)),
            "true"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "FALSE", "BOOLEAN", ColumnKind::Text)),
            "false"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "1", "tinyint(1)", ColumnKind::Text)),
            "true"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "7", "BIGINT", ColumnKind::Text)),
            "7"
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "7", "VARCHAR(8)", ColumnKind::Text)),
            "\"7\""
        );
        assert_eq!(
            serialized(|out| write_typed_json(out, "2026-01-01", "DATE", ColumnKind::Date)),
            "\"2026-01-01\""
        );
        assert_eq!(
            serialized(|out| write_json_string(out, "a\"\\\n\r\t\u{08}\u{0c}\u{01}München")),
            "\"a\\\"\\\\\\n\\r\\t\\b\\f\\u0001München\""
        );
    }

    #[test]
    fn float_exponent_and_decimal_normalization_keep_native_byte_shapes() {
        assert_eq!(swift_float_exponent("1.5".into()), "1.5");
        assert_eq!(swift_float_exponent("1e".into()), "1e+0");
        assert_eq!(swift_float_exponent("1E-7".into()), "1E-07");
        assert_eq!(
            normalize_decimal("  -001.2300e+2  "),
            Some("-1.23e+2".into())
        );
        assert_eq!(normalize_decimal("-0.00"), Some("0".into()));
        assert_eq!(normalize_decimal("000"), Some("0".into()));
        assert_eq!(normalize_decimal("0.500"), Some("0.5".into()));
        for invalid in ["1e", "1ex", ".5", "1.a", "", "+1"] {
            assert_eq!(normalize_decimal(invalid), None, "value {invalid}");
        }
    }

    #[test]
    fn cancellation_after_success_and_failed_rename_clean_up_the_partial() {
        let late_cancel_path = destination("late-cancel");
        let cancelled = AtomicBool::new(false);
        let mut loader =
            |_: &ExportPageRequest| Ok(page(vec![vec![Some("1".into()), None]], false, false));
        let mut progress = |_| cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Csv,
                &late_cancel_path,
                &cancelled,
                &mut loader,
                &mut progress,
            ),
            Err(CompleteTableExportError::Cancelled)
        );
        assert!(!late_cancel_path.exists());
        assert_no_partial_files(
            &std::env::temp_dir(),
            &late_cancel_path.file_name().unwrap().to_string_lossy(),
        );

        let blocked_destination = destination("rename-blocked");
        fs::create_dir(&blocked_destination).unwrap();
        let mut loader =
            |_: &ExportPageRequest| Ok(page(vec![vec![Some("1".into()), None]], false, false));
        assert_eq!(
            export(
                "events",
                CompleteTableFormat::Csv,
                &blocked_destination,
                &AtomicBool::new(false),
                &mut loader,
                &mut |_| {},
            ),
            Err(CompleteTableExportError::WriteFailed)
        );
        assert_no_partial_files(
            &std::env::temp_dir(),
            &blocked_destination.file_name().unwrap().to_string_lossy(),
        );
        fs::remove_dir(&blocked_destination).unwrap();
    }

    #[test]
    fn ffi_page_source_reports_missing_catalogs_without_a_live_connection() {
        let state_dir = destination("ffi-source");
        fs::create_dir_all(&state_dir).unwrap();
        let engine = ExplorerEngine::open(
            state_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("isolated test engine");
        let request = ExportPageRequest {
            after_primary_key: None,
            offset: 0,
            page_size: PAGE_SIZE,
        };
        {
            let mut source = FfiPageSource::new(
                &engine,
                "missing-profile".into(),
                "missing_database".into(),
                "missing_table".into(),
            );
            assert!(source.load_page(&request).is_err());
        }
        {
            let mut source = FfiPageSource::with_snapshot(
                &engine,
                "missing-profile".into(),
                "missing_database".into(),
                "missing_table".into(),
            );
            assert!(source.snapshot_unavailable());
            assert!(source.load_page(&request).is_err());
        }
        fs::remove_dir_all(&state_dir).unwrap();
    }

    #[test]
    fn live_fixture_adapters_build_isolated_paths_without_a_connection() {
        let state_dir = destination("live-adapter");
        fs::create_dir_all(&state_dir).unwrap();
        let engine = ExplorerEngine::open(
            state_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("isolated test engine");
        let live = LiveMysql {
            _state_dir: state_dir.clone(),
            engine,
            profile_id: "fixture-profile".into(),
            host: "unused.invalid".into(),
            username: "unused".into(),
            password: "unused".into(),
            database: "fixture_database".into(),
        };
        let _source = live.source("fixture_events");
        assert_eq!(
            live.destination("output.csv"),
            state_dir.join("output.csv.out")
        );
        drop(live);
        assert!(!state_dir.exists());
    }
}
