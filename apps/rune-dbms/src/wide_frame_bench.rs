//! F-113 / T-104 R2 step 1: wide-table build+layout frame timing.
//!
//! Measurement only. Uses the pinned Rune headless `Runtime`: each sample forces a
//! view rebuild (`invalidate`) and times `frame`, which re-runs the view, lays it
//! out and builds the frame's instances. No GPU paint, no database, no new deps.

use crate::*;
use std::time::Instant;

const ROWS: usize = 25;
const WINDOW: (f32, f32) = (1280.0, 800.0);

fn wide_page(columns: usize) -> TablePageRecord {
    let mut metadata = vec![TableColumnRecord {
        name: "id".into(),
        data_type: "BIGINT".into(),
        nullable: false,
        column_key: "PRI".into(),
        is_auto_increment: true,
    }];
    let mut chunks = vec![ColumnChunk {
        kind: ColumnKind::SignedInteger,
        null_bitmap: Vec::new(),
        int64_values: (0..ROWS as i64).collect(),
        float64_values: Vec::new(),
        string_values: Vec::new(),
        binary_values: Vec::new(),
        truncated_bitmap: Vec::new(),
    }];
    for column in 1..columns {
        metadata.push(TableColumnRecord {
            name: format!("col_{column:04}"),
            data_type: "VARCHAR(64)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        chunks.push(ColumnChunk {
            kind: ColumnKind::Text,
            null_bitmap: Vec::new(),
            int64_values: Vec::new(),
            float64_values: Vec::new(),
            string_values: (0..ROWS)
                .map(|row| format!("value-{row}-{column}"))
                .collect(),
            binary_values: Vec::new(),
            truncated_bitmap: Vec::new(),
        });
    }
    TablePageRecord {
        columns: Some(metadata),
        column_chunks: chunks,
        offset: 0,
        page_size: ROWS as u32,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: ROWS as u32,
        column_count: columns as u32,
        schema_generation: 1,
        effective_sort: None,
    }
}

fn wide_state(columns: usize) -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
    let prepared = grid::prepare_page(key.clone(), &wide_page(columns), None)
        .expect("wide benchmark fixture is valid");
    state.grid.install_page(prepared);
    state.grid_key = Some(key);
    state
}

fn measure(columns: usize) -> (f64, f64, usize) {
    let mut runtime = rune::Runtime::new(
        wide_state(columns),
        crate::view,
        WINDOW,
        rune::Env::new(true, 1.0),
    );
    for _ in 0..5 {
        runtime.invalidate();
        runtime.frame(1.0 / 120.0);
    }
    let frames = if columns <= 200 { 60 } else { 24 };
    let mut samples = Vec::with_capacity(frames);
    for _ in 0..frames {
        runtime.invalidate();
        let started = Instant::now();
        runtime.frame(1.0 / 120.0);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95) / 100];
    (p50, p95, samples.len())
}

fn sidebar_state(tables: usize) -> State {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.tables = (0..tables)
        .map(|index| format!("table_{index:05}"))
        .collect();
    state.tables_revision = state.tables_revision.wrapping_add(1);
    state
}

fn measure_sidebar(tables: usize) -> (f64, f64, usize) {
    let mut runtime = rune::Runtime::new(
        sidebar_state(tables),
        crate::view,
        WINDOW,
        rune::Env::new(true, 1.0),
    );
    for _ in 0..5 {
        runtime.invalidate();
        runtime.frame(1.0 / 120.0);
    }
    let mut samples = Vec::with_capacity(30);
    for _ in 0..30 {
        runtime.invalidate();
        let started = Instant::now();
        runtime.frame(1.0 / 120.0);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[(samples.len() * 95) / 100],
        30,
    )
}

/// Frame cost of the expanded filter editor over a wide table. The metadata
/// vector is rebuilt (and previously cloned per row) on every frame, so a
/// 500-column schema makes the per-row copies dominate.
fn measure_filter_editor(columns: usize, filter_rows: usize) -> (f64, f64, usize) {
    let mut state = wide_state(columns);
    let metadata = state.grid.column_metadata();
    state.filter_editor.rows.clear();
    for _ in 0..filter_rows {
        state.filter_editor.add_row(&metadata);
    }
    state.filter_editor_expanded = true;
    let mut runtime = rune::Runtime::new(state, crate::view, WINDOW, rune::Env::new(true, 1.0));
    for _ in 0..5 {
        runtime.invalidate();
        runtime.frame(1.0 / 120.0);
    }
    runtime.invalidate();
    let (_, allocations) = crate::test_alloc::count(|| runtime.frame(1.0 / 120.0));
    let mut samples = Vec::with_capacity(30);
    for _ in 0..30 {
        runtime.invalidate();
        let started = Instant::now();
        runtime.frame(1.0 / 120.0);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[(samples.len() * 95) / 100],
        allocations,
    )
}

#[test]
#[ignore = "reports frame timings and allocations; run explicitly with --ignored --nocapture"]
fn filter_editor_wide_columns_frame_benchmark() {
    println!(
        "filter-editor frame benchmark: 4 filter rows, {:?} window, forced view rebuild each frame",
        WINDOW
    );
    println!("columns |   p50 ms |   p95 ms | allocations/frame");
    for columns in [60usize, 200, 500] {
        let (p50, p95, allocations) = measure_filter_editor(columns, 4);
        println!("{columns:>7} | {p50:>8.3} | {p95:>8.3} | {allocations:>17}");
    }
}

#[test]
#[ignore = "reports frame timings; run explicitly with --ignored --nocapture"]
fn table_sidebar_catalog_frame_benchmark() {
    println!(
        "table-sidebar frame benchmark: {:?} window, forced view rebuild each frame",
        WINDOW
    );
    println!("tables | samples |   p50 ms |   p95 ms | 120Hz budget 8.33ms");
    let (p50, p95, samples) = measure_sidebar(5_000);
    println!(
        "{:>6} | {samples:>7} | {p50:>8.3} | {p95:>8.3} | {}",
        5_000,
        if p95 <= 8.33 { "within" } else { "MISSED" }
    );
}

#[test]
#[ignore = "reports frame timings; run explicitly with --ignored --nocapture"]
fn wide_table_build_layout_frame_benchmark() {
    println!(
        "wide-table build+layout frame benchmark: {ROWS} rows, {:?} window, forced view rebuild each frame",
        WINDOW
    );
    println!("columns | samples |   p50 ms |   p95 ms | 120Hz budget 8.33ms");
    for columns in [60usize, 200, 500, 1000] {
        let (p50, p95, samples) = measure(columns);
        println!(
            "{columns:>7} | {samples:>7} | {p50:>8.3} | {p95:>8.3} | {}",
            if p95 <= 8.33 { "within" } else { "MISSED" }
        );
    }
}
