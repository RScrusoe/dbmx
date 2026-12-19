//! Bounded column picker and read-only results for data-quality profiling.
//!
//! Mounted only while `State::overview.data_quality.open` is set by the user's
//! palette action. Every metric exposes its exact SQL as copy-only text; this
//! view has no execution path, no retained-cache write, and no durable state.

use crate::ai_context::{build_prompt, PromptContext};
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

const AI_PROMPT_HELP: &str = "Copy a focused explanation prompt for these data-quality numbers";

/// Bounded, secret-free prompt for every number currently on screen.
fn data_quality_ai_prompt(s: &State) -> String {
    let state = &s.overview.data_quality;
    let mut details: Vec<(&str, String)> = Vec::new();
    let mut lines = Vec::<String>::new();
    if let Some(profile) = &state.result {
        details.push(("Database", profile.database.clone()));
        details.push(("Table", profile.table.clone()));
        details.push(("Column", profile.column.clone()));
        details.push(("Rows sampled", profile.sampled_rows.to_string()));
        let status = if profile.cancelled {
            "Cancelled"
        } else if profile.exact {
            "Exact"
        } else {
            "Sampled"
        };
        details.push(("Status", status.to_owned()));
        lines.push(format!("Sample SQL: {}", profile.sample_sql));
        lines.extend(
            profile
                .metrics
                .iter()
                .filter(|metric| metric.available)
                .map(|metric| format!("{}: {} | SQL: {}", metric.label, metric.value, metric.sql)),
        );
    } else {
        if let Some(database) = &s.database {
            details.push(("Database", database.clone()));
        }
        if let Some(table) = &s.table {
            details.push(("Table", table.clone()));
        }
        if let Some(column) = &state.selected_column {
            details.push(("Column", column.clone()));
        }
    }
    if let Some(counts) = &state.orphan_result {
        for count in counts {
            lines.push(format!(
                "{} → {}.{} — {} orphans · {} rows read · {} | SQL: {}",
                count.column,
                count.referenced_table,
                count.referenced_column,
                count.orphans,
                count.sampled_rows,
                if count.exact { "exact" } else { "sampled" },
                count.sql
            ));
        }
    }
    let raw = lines.join("\n");
    let ctx = PromptContext {
        title: "Understand data-quality numbers",
        sql: None,
        mode: None,
        details,
        raw: Some(&raw),
        ask: "Explain what each number means in beginner terms, which are real problems, and 2-3 concrete checks.",
    };
    build_prompt(&ctx)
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
    if state.result.is_some() || state.orphan_result.is_some() {
        let prompt = data_quality_ai_prompt(s);
        actions = actions.child(
            Button::new("Copy prompt for AI")
                .variant(ButtonVariant::Ghost)
                .help(AI_PROMPT_HELP)
                .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                    tx.copy(prompt.clone());
                })
                .build(k)
                .key("data-quality-ai-prompt"),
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
        ColumnDataQualityProfile, DataQualityMetric, DataQualityMetricKind, OrphanForeignKeyCount,
    };
    use rune::{Cx, Env, Runtime};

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

    fn mounted_ai_prompt() -> String {
        fn view_fn(state: &State, _: &mut Cx<State>) -> El {
            view(state, &Kit::neutral(true))
        }
        let pii = "jane.doe@example.com";
        let mut sample = profile(false, false);
        sample.metrics[0].sql = format!("SELECT COUNT(*) FROM sample WHERE email = '{pii}'");
        let orphan = OrphanForeignKeyCount {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
            orphans: 3,
            exact: true,
            sampled_rows: 40,
            sql: format!("SELECT * FROM events WHERE owner = '{pii}'"),
        };
        let mut s = State::default();
        s.database = Some("tenant_a".into());
        s.table = Some("events".into());
        s.overview.data_quality.open = true;
        s.overview.data_quality.result = Some(sample);
        s.overview.data_quality.orphan_result = Some(vec![orphan]);
        let mut runtime = Runtime::new(s, view_fn, (900.0, 760.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("data-quality-ai-prompt"))
            .expect("mounted data-quality AI prompt button")
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(x, y);
        runtime.frame(0.1);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        clipboard.text().unwrap_or_default().to_string()
    }

    #[test]
    fn data_quality_ai_prompt_button_mounts_with_bounded_redacted_context() {
        let prompt = mounted_ai_prompt();
        assert!(prompt.starts_with("# Understand data-quality numbers\n"));
        assert!(prompt.contains("Database: tenant_a"));
        assert!(prompt.contains("Table: events"));
        assert!(prompt.contains("Column: email"));
        assert!(prompt.contains("Rows sampled: 12"));
        assert!(prompt.contains("Status: Sampled"));
        assert!(prompt.contains("NULL %: 0.00%"));
        assert!(prompt.contains("customer_id → customers.id"));
        assert!(prompt.contains("40 rows read"));
        assert!(prompt.contains("Explain what each number means in beginner terms"));
        assert!(prompt.contains("2-3 concrete checks"));
        assert!(prompt.contains("[redacted]"));
        assert!(!prompt.contains("jane.doe@example.com"));
    }

    fn base_state() -> State {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.database = Some("tenant_a".into());
        state.table = Some("events".into());
        state.overview.data_quality.open = true;
        state.overview.data_quality.columns =
            vec!["email".into(), "phone".into(), "display_name".into()];
        state.overview.data_quality.selected_column = Some("email".into());
        state
    }

    fn view_fn(state: &State, _: &mut Cx<State>) -> El {
        view(state, &Kit::neutral(true))
    }

    fn mount(state: State) -> Runtime<State> {
        Runtime::new(state, view_fn, (900.0, 760.0), Env::new(true, 1.0))
    }

    fn click_key(rt: &mut Runtime<State>, key: &str) {
        rt.frame(0.0);
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing mounted key {key}"))
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn has_text(rt: &Runtime<State>, expected: &str) -> bool {
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some(expected))
    }

    fn has_key(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|element| element.key.as_deref() == Some(key))
    }

    #[test]
    fn mounted_picker_filters_the_column_catalog_and_commits_a_selection() {
        let mut state = base_state();
        state.overview.data_quality.selected_column = None;
        state.overview.data_quality.column_filter = TextEdit::new("ph");
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_key(&rt, "data-quality-column-filter"));
        assert!(has_key(&rt, "data-quality-column-phone"));
        assert!(!has_key(&rt, "data-quality-column-email"));
        assert!(
            !rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("data-quality-run"))
                .unwrap()
                .focusable
        );
        click_key(&mut rt, "data-quality-column-phone");
        assert_eq!(
            rt.state.overview.data_quality.selected_column.as_deref(),
            Some("phone")
        );
        click_key(&mut rt, "data-quality-run");
        assert!(rt.state.overview.data_quality.result.is_none());
    }

    #[test]
    fn mounted_results_render_every_notice_and_copy_only_metrics() {
        let clipboard = rune::clipboard::memory();
        for (exact, cancelled, expected) in [
            (
                true,
                false,
                "Exact — fewer than the sample cap matched, so all matching rows were read.",
            ),
            (
                false,
                false,
                "Sampled — at most 100,000 rows matching the current filters were read.",
            ),
            (true, true, "Cancelled — no complete profile was produced."),
        ] {
            let mut state = base_state();
            state.overview.data_quality.result = Some(profile(exact, cancelled));
            let mut rt = mount(state);
            rt.use_clipboard(&clipboard);
            rt.frame(0.0);
            assert!(has_text(&rt, expected), "missing notice {expected}");
            assert!(has_text(&rt, "events · email — 12 rows read"));
            assert!(has_text(&rt, "NULL %: 0.00%"));
            assert!(has_text(
                &rt,
                "Duplicate key candidates — not applicable (table has a primary key)"
            ));
            assert!(has_key(&rt, "data-quality-copy-sample"));
            assert!(has_key(&rt, "data-quality-copy-nullPercent-0"));
            assert!(!has_key(&rt, "data-quality-copy-duplicateKey-1"));
            assert!(has_key(&rt, "data-quality-clear"));
            assert!(has_key(&rt, "data-quality-ai-prompt"));
            click_key(&mut rt, "data-quality-copy-sample");
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some("SELECT `email` AS dq_value FROM `tenant_a`.`events` LIMIT 100000")
            );
            click_key(&mut rt, "data-quality-copy-nullPercent-0");
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some("SELECT 1")
            );
        }
    }

    #[test]
    fn mounted_loading_error_and_escape_paths_expose_actions_and_state() {
        let mut state = base_state();
        state.overview.data_quality.loading = true;
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_text(&rt, "Profiling this column…"));
        assert!(has_key(&rt, "data-quality-cancel"));
        assert!(
            !rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("data-quality-run"))
                .unwrap()
                .focusable
        );
        click_key(&mut rt, "data-quality-cancel");

        let mut state = rt.state;
        state.overview.data_quality.loading = false;
        state.overview.data_quality.error = Some("Profile could not be read.".into());
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_text(&rt, "Profile could not be read."));
        assert!(has_key(&rt, "data-quality-clear"));
        assert!(!modal_key(
            &mut rt.state,
            &rune::KeyEvent {
                key: rune::Key::Text("a".into()),
                mods: rune::Mods::default()
            },
            &mut Tx::default()
        ));
        assert!(rt.state.overview.data_quality.open);
        click_key(&mut rt, "data-quality-clear");
        assert!(rt.state.overview.data_quality.error.is_none());
        rt.invalidate();
        rt.frame(0.0);
        rt.frame(1.0);
        rt.frame(2.0);
        assert!(!rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("data-quality-clear") && !element.exiting
        }));
        assert!(modal_key(
            &mut rt.state,
            &rune::KeyEvent {
                key: rune::Key::Escape,
                mods: rune::Mods::default()
            },
            &mut Tx::default()
        ));
        assert!(!rt.state.overview.data_quality.open);
    }

    #[test]
    fn mounted_orphan_section_renders_error_loading_empty_and_exact_counts() {
        let clipboard = rune::clipboard::memory();
        let relation = my_dbms_ffi::data_quality::ForeignKeyDescription {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
        };
        let mut state = base_state();
        state.overview.data_quality.orphan_relations = vec![relation];
        state.overview.data_quality.orphan_error = Some("Orphan count timed out.".into());
        state.overview.data_quality.orphan_loading = true;
        let mut rt = mount(state);
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        assert!(has_text(&rt, "Orphan foreign keys"));
        assert!(has_text(&rt, "Orphan count timed out."));
        assert!(has_text(
            &rt,
            "Counting orphans over the same bounded sample…"
        ));
        assert!(has_key(&rt, "data-quality-orphans-cancel"));
        assert!(
            !rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("data-quality-orphans-run"))
                .unwrap()
                .focusable
        );
        click_key(&mut rt, "data-quality-orphans-cancel");

        let mut state = rt.state;
        state.overview.data_quality.orphan_loading = false;
        state.overview.data_quality.orphan_error = None;
        state.overview.data_quality.orphan_result = Some(Vec::new());
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "No eligible single-column FK relations were found."
        ));
        assert!(
            rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("data-quality-orphans-run"))
                .unwrap()
                .focusable
        );

        let mut state = rt.state;
        state.overview.data_quality.orphan_result = Some(vec![
            OrphanForeignKeyCount {
                column: "customer_id".into(),
                referenced_table: "customers".into(),
                referenced_column: "id".into(),
                orphans: 3,
                exact: true,
                sampled_rows: 40,
                sql: "SELECT 3".into(),
            },
            OrphanForeignKeyCount {
                column: "job_id".into(),
                referenced_table: "jobs".into(),
                referenced_column: "id".into(),
                orphans: 0,
                exact: false,
                sampled_rows: 100_000,
                sql: "SELECT 4".into(),
            },
        ]);
        let mut rt = mount(state);
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "customer_id → customers.id — 3 orphans · 40 rows read · exact"
        ));
        assert!(has_text(
            &rt,
            "job_id → jobs.id — 0 orphans · 100000 rows read · sampled"
        ));
        assert!(has_key(&rt, "data-quality-orphan-copy-customer_id-0"));
        assert!(has_key(&rt, "data-quality-orphan-copy-job_id-1"));
        click_key(&mut rt, "data-quality-orphan-copy-job_id-1");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("SELECT 4")
        );
        assert!(!has_text(
            &rt,
            "No eligible single-column FK relations were found."
        ));
    }

    #[test]
    fn mounted_picker_bounds_a_large_column_catalog() {
        let mut state = base_state();
        state.overview.data_quality.columns =
            (0..101).map(|index| format!("column_{index:03}")).collect();
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "Showing 100 of 101 columns — filter to narrow the list."
        ));
        assert!(has_key(&rt, "data-quality-column-column_000"));
        assert!(!has_key(&rt, "data-quality-column-column_100"));
    }
}
