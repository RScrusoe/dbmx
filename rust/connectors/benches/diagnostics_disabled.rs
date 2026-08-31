//! Release-mode measurement of the diagnostics gate when capture is disabled.
//!
//! This is intentionally a dependency-free, `harness = false` benchmark. It
//! compares the disabled recorder call with the same argument/control loop so
//! the result reports both absolute cost and a relative delta where the
//! control loop is large enough to make that comparison meaningful.

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use my_dbms_connectors::diagnostics::DiagnosticsRecorder;

const ITERATIONS: u32 = 5_000_000;
const SAMPLES: usize = 7;

fn measure_control() -> Duration {
    let started = Instant::now();
    let mut checksum = 0_u64;
    for index in 0..ITERATIONS {
        let operation = black_box("run query");
        let sql = black_box("SELECT 1");
        let parameter_count = black_box(index as usize);
        checksum = checksum
            .wrapping_add(operation.len() as u64)
            .wrapping_add(sql.len() as u64)
            .wrapping_add(parameter_count as u64);
    }
    black_box(checksum);
    started.elapsed()
}

fn measure_disabled(recorder: &DiagnosticsRecorder) -> (Duration, u64) {
    assert!(
        !recorder.is_enabled(),
        "control recorder must start disabled"
    );
    let started = Instant::now();
    let mut unexpected_events = 0_u64;
    for index in 0..ITERATIONS {
        let operation = black_box("run query");
        let sql = black_box("SELECT 1");
        let parameter_count = black_box(index as usize);
        if recorder
            .begin_statement(operation, None, None, sql, parameter_count)
            .is_some()
        {
            unexpected_events = unexpected_events.saturating_add(1);
        }
    }
    black_box(unexpected_events);
    (started.elapsed(), unexpected_events)
}

fn nanos_per_operation(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000_000_000.0 / f64::from(ITERATIONS)
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn bounds(values: &[f64]) -> (f64, f64) {
    values.iter().copied().fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(minimum, maximum), value| (minimum.min(value), maximum.max(value)),
    )
}

fn main() {
    let recorder = DiagnosticsRecorder::new();
    let mut control = Vec::with_capacity(SAMPLES);
    let mut disabled = Vec::with_capacity(SAMPLES);
    let mut unexpected_events = 0_u64;

    // Warm the instruction/data paths once, then use matched sample counts.
    let _ = measure_control();
    let _ = measure_disabled(&recorder);
    for _ in 0..SAMPLES {
        control.push(nanos_per_operation(measure_control()));
        let (duration, events) = measure_disabled(&recorder);
        disabled.push(nanos_per_operation(duration));
        unexpected_events = unexpected_events.saturating_add(events);
    }

    let control_median = median(&mut control);
    let disabled_median = median(&mut disabled);
    let delta = disabled_median - control_median;
    let relative = if control_median > 0.0 {
        delta / control_median * 100.0
    } else {
        f64::NAN
    };
    let (control_min, control_max) = bounds(&control);
    let (disabled_min, disabled_max) = bounds(&disabled);

    println!("diagnostics_disabled_bench");
    println!("iterations={ITERATIONS} samples={SAMPLES}");
    println!("control_ns_per_op_median={control_median:.3}");
    println!("control_ns_per_op_min={control_min:.3}");
    println!("control_ns_per_op_max={control_max:.3}");
    println!("disabled_ns_per_op_median={disabled_median:.3}");
    println!("disabled_ns_per_op_min={disabled_min:.3}");
    println!("disabled_ns_per_op_max={disabled_max:.3}");
    println!("delta_ns_per_op_median={delta:.3}");
    println!("relative_delta_percent={relative:.3}");
    println!("unexpected_events={unexpected_events}");
    assert_eq!(unexpected_events, 0, "disabled capture recorded an event");
}
