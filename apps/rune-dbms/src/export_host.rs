//! Host-side selected-row export boundary. The grid snapshot is already
//! bounded and immutable for the duration of serialization; no database reads
//! occur here.

use crate::grid::{ExportError, ExportOptions, GridState, TypedExportFormat};

pub fn render_selected(
    grid: &GridState,
    table: &str,
    format: TypedExportFormat,
    include_headers: bool,
    include_primary_key: bool,
) -> Result<String, ExportError> {
    grid.selected_rows_typed(
        table,
        format,
        &ExportOptions {
            include_column_headers: include_headers,
            include_primary_key,
            column_scope: grid.export_column_scope(),
        },
    )
}
