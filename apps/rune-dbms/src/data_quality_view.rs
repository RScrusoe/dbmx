//! Bounded column picker and read-only results for data-quality profiling.
//!
//! Mounted only while `State::overview.data_quality.open` is set by the user's
//! palette action. Every metric exposes its exact SQL as copy-only text; this
//! view has no execution path, no retained-cache write, and no durable state.

use crate::overview::data_quality;
use crate::*;
use my_dbms_ffi::data_quality::{ColumnDataQualityProfile, MAX_PROFILE_SAMPLE_ROWS};
use rune::ScrollSpec;
use rune_kit::{Button, ButtonVariant, Kit, TextInput};

/// The picker is bounded even when a table has very many columns.
pub(crate) const MAX_VISIBLE_COLUMNS: usize = 100;

fn modal_key(state: &mut State, event: &rune::KeyEvent, _tx: &mut Tx) -> bool {
    if matches!(event.key, rune::Key::Escape) {
        data_quality::close(state);
        true
    } else {
        false
    }
}

/// Exactness text is derived from the engine's conservative flag, never from a
/// row count the UI guesses.
pub(crate) fn result_notice(profile: &ColumnDataQualityProfile) -> &'static str {
    if profile.cancelled {
        "Cancelled — no complete profile was produced."
    } else if profile.exact {
        "Exact — fewer than the sample cap matched, so all matching rows were read."
    } else {
        "Sampled — at most 100,000 rows matching the current filters were read."
    }
}

/// Stable copy-button keys, one per available metric plus the sample statement.
pub(crate) fn copy_keys(profile: &ColumnDataQualityProfile) -> Vec<String> {
    let mut keys = vec!["data-quality-copy-sample".to_owned()];
    keys.extend(
        profile
            .metrics
            .iter()
            .enumerate()
            .filter(|(_, metric)| metric.available)
            .map(|(index, metric)| format!("data-quality-copy-{}-{index}", metric.kind.id())),
    );
    keys
}

fn picker(s: &State, k: &Kit) -> El {
    let state = &s.overview.data_quality;
    let search = TextInput::new(&state.column_filter)
        .label("Filter columns")
        .placeholder("Filter columns")
        .width(None)
        .on_edit(|s: &mut State| &mut s.overview.data_quality.column_filter)
        .build(k)
        .key("data-quality-column-filter");
    let mut list = col().w_full().min_h(0.0).gap(2.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    let mut shown = 0usize;
    for name in crate::browse::filter_catalog(&state.columns, &state.column_filter.text)
        .into_iter()
        .take(MAX_VISIBLE_COLUMNS)
    {
        shown += 1;
        let selected = state.selected_column.as_deref() == Some(name);
        let name = name.to_owned();
        let key_name = name.clone();
        list = list.child(
            Button::new(name.clone())
                .variant(if selected {
                    ButtonVariant::Submit
                } else {
                    ButtonVariant::Ghost
                })
                .disabled(state.loading)
                .on_press(move |s: &mut State| {
                    data_quality::select_column(s, name.clone());
                })
                .build(k)
                .key(format!("data-quality-column-{key_name}")),
        );
    }
    if state.columns.len() > shown {
        list = list.child(
            text(format!(
                "Showing {shown} of {} columns — filter to narrow the list.",
                state.columns.len()
            ))
            .font(k.ty.small)
            .color(k.c.text_muted)
            .wrap(),
        );
    }
    col()
        .w_full()
        .gap(6.0)
        .child(text("Column").font(k.ty.ui_medium).color(k.c.text_base))
        .child(search)
        .child(list.h(180.0))
}

/// Stable copy-button keys for orphan SQL rows.
pub(crate) fn orphan_copy_keys(
    counts: &[my_dbms_ffi::data_quality::OrphanForeignKeyCount],
) -> Vec<String> {
    counts
        .iter()
        .enumerate()
        .map(|(index, count)| format!("data-quality-orphan-copy-{}-{index}", count.column))
        .collect()
}

fn orphan_section(s: &State, k: &Kit) -> El {
    let state = &s.overview.data_quality;
    let mut section = col().w_full().gap(8.0).child(
        text("Orphan foreign keys")
            .font(rune::TextStyle::new(14.0, 650.0))
            .color(k.c.text_base),
    );
    if let Some(error) = &state.orphan_error {
        section = section.child(text(error).color(k.c.danger.fg).wrap_anywhere());
    }
    if state.orphan_loading {
        section = section.child(
            text("Counting orphans over the same bounded sample…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if let Some(counts) = &state.orphan_result {
        let keys = orphan_copy_keys(counts);
        if counts.is_empty() {
            section = section.child(
                text("No eligible single-column FK relations were found.")
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            );
        }
        for (index, count) in counts.iter().enumerate() {
            section = section.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .padding(8.0)
                    .radius(6.0)
                    .fill(k.c.layer_02)
                    .child(
                        text(format!(
                            "{} → {}.{} — {} orphans · {} rows read · {}",
                            count.column,
                            count.referenced_table,
                            count.referenced_column,
                            count.orphans,
                            count.sampled_rows,
                            if count.exact { "exact" } else { "sampled" }
                        ))
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .wrap_anywhere(),
                    )
                    .child(
                        text(&count.sql)
                            .font(k.ty.mono)
                            .color(k.c.text_muted)
                            .w_full()
                            .wrap_anywhere(),
                    )
                    .child(copy_button(
                        count.sql.clone(),
                        "Copy SQL",
                        keys.get(index).cloned().unwrap_or_default(),
                        k,
                    )),
            );
        }
    }
    let mut actions = row().w_full().gap(8.0).child(
        Button::new("Check orphan FKs")
            .variant(ButtonVariant::Ghost)
            .disabled(state.orphan_loading || state.orphan_relations.is_empty())
            .on_press(|s: &mut State| {
                data_quality::request_orphans(
                    s,
                    data_quality::DataQualityIntent::from_user_action(),
                );
            })
            .build(k)
            .key("data-quality-orphans-run"),
    );
    if state.orphan_loading {
        actions = actions.child(
            Button::new("Cancel")
                .variant(ButtonVariant::Neutral)
                .on_press(data_quality::cancel_orphans)
                .build(k)
                .key("data-quality-orphans-cancel"),
        );
    }
    section.child(actions)
}

fn copy_button(sql: String, label: &str, key: String, k: &Kit) -> El {
    Button::new(label)
        .variant(ButtonVariant::Ghost)
        .on_press_tx(move |_: &mut State, tx: &mut Tx| {
            tx.copy(sql.clone());
        })
        .build(k)
        .key(key)
}

fn results(profile: &ColumnDataQualityProfile, k: &Kit) -> El {
    let notice = result_notice(profile);
    let keys = copy_keys(profile);
    let mut metric_key_index = 1usize;
    let mut body = col()
        .w_full()
        .gap(8.0)
        .child(
            text(format!(
                "{} · {} — {} rows read",
                profile.table, profile.column, profile.sampled_rows
            ))
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .wrap_anywhere(),
        )
        .child(
            text(notice)
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        )
        .child(copy_button(
            data_quality::sample_sql_text(profile).to_owned(),
            "Copy sample SQL",
            keys.first().cloned().unwrap_or_default(),
            k,
        ));
    for (index, metric) in profile.metrics.iter().enumerate() {
        if !metric.available {
            body = body.child(
                text(format!(
                    "{} — not applicable (table has a primary key)",
                    metric.label
                ))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
            );
            continue;
        }
        let sql = data_quality::metric_sql_text(profile, index)
            .unwrap_or_default()
            .to_owned();
        let key = keys.get(metric_key_index).cloned().unwrap_or_default();
        metric_key_index += 1;
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .padding(8.0)
                .radius(6.0)
                .fill(k.c.layer_02)
                .child(
                    text(format!("{}: {}", metric.label, metric.value))
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .wrap_anywhere(),
                )
                .child(
                    text(&sql)
                        .font(k.ty.mono)
                        .color(k.c.text_muted)
                        .w_full()
                        .wrap_anywhere(),
                )
                .child(copy_button(sql, "Copy SQL", key, k)),
        );
    }
    body
}

/// Mounts the modal. All content is bounded; results exist only in State.
pub(crate) fn view(s: &State, k: &Kit) -> El {
    let state = &s.overview.data_quality;
    let mut panel = col()
        .w(560.0)
        .max_w(560.0)
        .max_h(680.0)
        .gap(12.0)
        .padding(18.0)
        .radius(10.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
        .child(
            col()
                .w_full()
                .gap(3.0)
                .child(
                    text("Profile column data")
                        .font(rune::TextStyle::new(17.0, 650.0))
                        .color(k.c.text_base),
                )
                .child(
                    text(format!(
                        "Read-only sample of the current table and its filters · at most {MAX_PROFILE_SAMPLE_ROWS} rows"
                    ))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap_anywhere(),
                ),
        )
        .child(picker(s, k));

    if let Some(error) = &state.error {
        panel = panel.child(text(error).color(k.c.danger.fg).wrap_anywhere());
    }
    if state.loading {
        panel = panel.child(
            text("Profiling this column…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if let Some(profile) = &state.result {
        panel = panel.child(
            col()
                .w_full()
                .min_h(0.0)
                .gap(10.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(results(profile, k)),
        );
    }
    if !state.orphan_relations.is_empty() || state.orphan_result.is_some() {
        panel = panel
            .child(el().role("separator").h(1.0).w_full().fill(k.c.border_base))
            .child(orphan_section(s, k));
    }

    let mut actions = row().w_full().gap(8.0).child(
        Button::new("Profile column")
            .variant(ButtonVariant::Submit)
            .disabled(state.loading || state.selected_column.is_none())
            .on_press(|s: &mut State| {
                data_quality::request(s, data_quality::DataQualityIntent::from_user_action());
            })
            .build(k)
            .key("data-quality-run"),
    );
    if state.loading {
        actions = actions.child(
            Button::new("Cancel")
                .variant(ButtonVariant::Neutral)
                .on_press(data_quality::cancel)
                .build(k)
                .key("data-quality-cancel"),
        );
    }
    if state.result.is_some() || state.error.is_some() {
        actions = actions.child(
            Button::new("Clear")
                .variant(ButtonVariant::Ghost)
                .on_press(data_quality::clear)
                .build(k)
                .key("data-quality-clear"),
        );
    }
    panel = panel.child(actions).child(
        text("Read-only · SQL is copied, never executed.")
            .font(k.ty.small)
            .color(k.c.text_muted),
    );

    el().key("data-quality-modal-layer")
        .w_full()
        .h_full()
        .fill(k.c.scrim.alpha(0.42))
        .center()
        .child(panel)
        .modal(true, data_quality::close)
        .on_key(modal_key)
        .focus_return("profile-column-data-trigger")
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::data_quality::{
        ColumnDataQualityProfile, DataQualityMetric, DataQualityMetricKind,
    };

    fn profile(exact: bool, cancelled: bool) -> ColumnDataQualityProfile {
        ColumnDataQualityProfile {
            database: "tenant_a".into(),
            table: "events".into(),
            column: "email".into(),
            exact,
            sampled_rows: 12,
            sample_sql: "SELECT `email` AS dq_value FROM `tenant_a`.`events` LIMIT 100000".into(),
            metrics: vec![
                DataQualityMetric {
                    kind: DataQualityMetricKind::NullPercent,
                    label: "NULL %".into(),
                    value: "0.00%".into(),
                    sql: "SELECT 1".into(),
                    available: true,
                },
                DataQualityMetric {
                    kind: DataQualityMetricKind::DuplicateKey,
                    label: "Duplicate key candidates".into(),
                    value: String::new(),
                    sql: "SELECT 2".into(),
                    available: false,
                },
            ],
            cancelled,
            truncated: false,
        }
    }

    #[test]
    fn notice_never_claims_exact_for_a_sample_or_cancelled_run() {
        assert!(result_notice(&profile(true, false)).contains("Exact"));
        assert!(result_notice(&profile(false, false)).contains("Sampled"));
        assert!(result_notice(&profile(true, true)).contains("Cancelled"));
    }

    #[test]
    fn copy_keys_cover_sample_and_available_metrics_only() {
        let keys = copy_keys(&profile(true, false));
        assert_eq!(
            keys,
            vec![
                "data-quality-copy-sample".to_owned(),
                "data-quality-copy-nullPercent-0".to_owned()
            ]
        );
        assert_eq!(
            keys.iter().collect::<std::collections::HashSet<_>>().len(),
            keys.len()
        );
    }

    #[test]
    fn picker_slice_is_bounded() {
        assert!(MAX_VISIBLE_COLUMNS <= 100);
    }

    #[test]
    fn orphan_copy_keys_are_stable_and_unique() {
        use my_dbms_ffi::data_quality::OrphanForeignKeyCount;
        let counts = vec![
            OrphanForeignKeyCount {
                column: "customer_id".into(),
                referenced_table: "customers".into(),
                referenced_column: "id".into(),
                orphans: 1,
                exact: true,
                sampled_rows: 10,
                sql: "SELECT 1".into(),
            },
            OrphanForeignKeyCount {
                column: "job_id".into(),
                referenced_table: "jobs".into(),
                referenced_column: "id".into(),
                orphans: 0,
                exact: false,
                sampled_rows: 100_000,
                sql: "SELECT 2".into(),
            },
        ];
        let keys = orphan_copy_keys(&counts);
        assert_eq!(
            keys,
            vec![
                "data-quality-orphan-copy-customer_id-0".to_owned(),
                "data-quality-orphan-copy-job_id-1".to_owned()
            ]
        );
        assert_eq!(
            keys.iter().collect::<std::collections::HashSet<_>>().len(),
            keys.len()
        );
    }
}
