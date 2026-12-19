//! Results and selection sheet for the explicit cross-database comparison.
//!
//! The sheet is mounted only while `State::compare_open` is set by the user's
//! "Compare databases…" action. It renders bounded records from the engine; it
//! never generates, copies, or offers a statement that would synchronize data.

use crate::overview::cross_tenant_compare;
use crate::*;
use my_dbms_ffi::cross_tenant_compare::{
    ComparedRowSample, RowComparison, RowDifferenceKind, StructureDifferenceKind,
    MAX_COMPARE_SAMPLES,
};
use rune::ScrollSpec;
use rune_kit::{Button, ButtonVariant, Kit, TextInput};

/// Databases are a bounded catalog, but the sheet shows only a bounded slice
/// per side so a multi-tenant cluster cannot flood the panel.
const MAX_VISIBLE_DATABASES: usize = 100;
const CANCELLED_BANNER: &str =
    "Comparison cancelled — no complete result was produced. Choose the databases again and retry.";

fn modal_key(state: &mut State, event: &rune::KeyEvent, _tx: &mut Tx) -> bool {
    if matches!(event.key, rune::Key::Escape) {
        cross_tenant_compare::close(state);
        true
    } else {
        false
    }
}

fn database_selector(
    s: &State,
    k: &Kit,
    filter: &rune::TextEdit,
    filter_field: fn(&mut State) -> &mut rune::TextEdit,
    selected: Option<&str>,
    right: bool,
    label: &str,
) -> El {
    let search = TextInput::new(filter)
        .label(format!("Filter {label} databases"))
        .placeholder("Filter databases")
        .width(None)
        .on_edit(filter_field)
        .build(k)
        .key(if right {
            "compare-right-filter"
        } else {
            "compare-left-filter"
        });
    let mut list = col().w_full().min_h(0.0).gap(2.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    let mut shown = 0usize;
    for name in browse::filter_catalog(&s.databases, &filter.text)
        .into_iter()
        .take(MAX_VISIBLE_DATABASES)
    {
        shown += 1;
        let name = name.to_owned();
        let is_selected = selected == Some(name.as_str());
        let mut button = Button::new(name.clone())
            .variant(if is_selected {
                ButtonVariant::Submit
            } else {
                ButtonVariant::Ghost
            })
            .disabled(s.compare.loading);
        if right {
            button = button
                .on_press(move |s: &mut State| cross_tenant_compare::select_right(s, name.clone()));
        } else {
            button = button
                .on_press(move |s: &mut State| cross_tenant_compare::select_left(s, name.clone()));
        }
        list = list.child(button.build(k));
    }
    if s.databases.len() > shown {
        list = list.child(
            text(format!(
                "Showing {shown} of {} databases — filter to narrow the list.",
                s.databases.len()
            ))
            .font(k.ty.small)
            .color(k.c.text_muted)
            .wrap(),
        );
    }
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(text(label).font(k.ty.ui_medium).color(k.c.text_base))
        .child(search)
        .child(list.h(240.0))
}

fn structure_section(
    result: &my_dbms_ffi::cross_tenant_compare::DatabaseComparison,
    k: &Kit,
) -> El {
    let structure = &result.structure;
    let mut section = col().w_full().gap(6.0).child(
        text(format!(
            "Structure — {} left · {} right · {} in both",
            structure.tables_left, structure.tables_right, structure.tables_common
        ))
        .font(k.ty.ui_medium)
        .color(k.c.text_base),
    );
    if structure.differences.is_empty() {
        section = section.child(
            text("No structure differences found in the bounded metadata read.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    for finding in &structure.differences {
        let label = match finding.kind {
            StructureDifferenceKind::TableOnlyInLeft => "Only in left",
            StructureDifferenceKind::TableOnlyInRight => "Only in right",
            StructureDifferenceKind::ColumnsDiffer => "Columns differ",
        };
        section = section.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(text(label).w(96.0).font(k.ty.small).color(k.c.text_accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(&finding.table)
                                .font(k.ty.small)
                                .color(k.c.text_base)
                                .wrap_anywhere(),
                        )
                        .child(
                            text(&finding.detail)
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .wrap_anywhere(),
                        ),
                ),
        );
    }
    if structure.cancelled || structure.truncated {
        section = section.child(
            text(format!(
                "Structure read {} (bounded result{}).",
                if structure.cancelled {
                    "cancelled"
                } else {
                    "limited"
                },
                if structure.truncated {
                    ", truncated"
                } else {
                    ""
                }
            ))
            .font(k.ty.small)
            .color(k.c.text_muted),
        );
    }
    section
}

const COUNTS_ONLY_NOTICE: &str = "counts only — no deterministic key";

struct DataDiffPlan<'a> {
    show_counts_only_notice: bool,
    show_key_fallback_notice: bool,
    show_empty_samples_notice: bool,
    samples: &'a [ComparedRowSample],
}

fn data_diff_plan(rows: &RowComparison) -> DataDiffPlan<'_> {
    if rows.counts_only {
        DataDiffPlan {
            show_counts_only_notice: true,
            show_key_fallback_notice: false,
            show_empty_samples_notice: false,
            samples: &[],
        }
    } else {
        DataDiffPlan {
            show_counts_only_notice: false,
            show_key_fallback_notice: rows.key_fallback_used,
            show_empty_samples_notice: rows.samples.is_empty(),
            samples: &rows.samples,
        }
    }
}

fn data_section(result: &my_dbms_ffi::cross_tenant_compare::DatabaseComparison, k: &Kit) -> El {
    let Some(rows) = &result.rows else {
        return col().w_full().gap(6.0).child(
            text("Data — no table selected; structure only.")
                .font(k.ty.ui_medium)
                .color(k.c.text_muted),
        );
    };
    let mut section = col()
        .w_full()
        .gap(6.0)
        .child(
            text(format!(
                "Data · {} — {} added · {} missing · {} changed",
                rows.table, rows.added, rows.missing, rows.changed
            ))
            .font(k.ty.ui_medium)
            .color(k.c.text_base),
        )
        .child(
            text(format!(
                "Bounded page read: {} rows per side (at most {MAX_COMPARE_SAMPLES} samples).",
                rows.left_rows.max(rows.right_rows)
            ))
            .font(k.ty.small)
            .color(k.c.text_muted),
        );
    let plan = data_diff_plan(rows);
    if plan.show_counts_only_notice {
        section = section.child(
            text(COUNTS_ONLY_NOTICE)
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if plan.show_key_fallback_notice {
        section = section.child(
            text("No shared primary key: rows were compared by their full values.")
                .font(k.ty.small)
                .color(k.c.warning.fg),
        );
    }
    if plan.show_empty_samples_notice {
        section = section.child(
            text("No row differences found in the bounded pages.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    for sample in plan.samples {
        let label = match sample.kind {
            RowDifferenceKind::Added => "Added",
            RowDifferenceKind::Missing => "Missing",
            RowDifferenceKind::Changed => "Changed",
        };
        section = section.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(text(label).w(64.0).font(k.ty.small).color(k.c.text_accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(&sample.key)
                                .font(k.ty.small)
                                .color(k.c.text_base)
                                .wrap_anywhere(),
                        )
                        .child(
                            text(&sample.detail)
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .wrap_anywhere(),
                        ),
                ),
        );
    }
    if rows.cancelled || rows.truncated {
        section = section.child(
            text(format!(
                "Data read {} (bounded result{}).",
                if rows.cancelled {
                    "cancelled"
                } else {
                    "limited"
                },
                if rows.truncated { ", truncated" } else { "" }
            ))
            .font(k.ty.small)
            .color(k.c.text_muted),
        );
    }
    section
}

pub(crate) fn view(s: &State, cx: &mut Cx<State>, k: &Kit) -> El {
    let profile_name = s
        .profiles
        .iter()
        .find(|profile| Some(&profile.id) == s.profile.as_ref())
        .map(|profile| profile.name.as_str())
        .unwrap_or("current connection");
    let mut panel = col()
        .key("compare-panel")
        .role("dialog")
        .label("Compare databases")
        .description("Read-only comparison of two databases on one connection.")
        .w(720.0)
        .max_w(760.0)
        .h(620.0)
        .max_h(680.0)
        .min_h(0.0)
        .gap(12.0)
        .padding(18.0)
        .radius(10.0)
        .border(1.0, k.c.border_muted)
        .fill(k.c.layer_01)
        .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("Compare databases")
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base),
                        )
                        .child(
                            text(format!(
                                "{profile_name} · table: {} · read-only, same profile only",
                                s.table.as_deref().unwrap_or("none (structure only)")
                            ))
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                        ),
                )
                .child(
                    Button::new("Close")
                        .variant(ButtonVariant::Ghost)
                        .on_press(cross_tenant_compare::close)
                        .build(k)
                        .key("compare-close"),
                ),
        );
    if s.compare.loading {
        panel = panel.child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(crate::query::query_view::activity_spinner(
                    k,
                    cx.is_reduced_motion(),
                    "compare-spinner",
                ))
                .child(text("Comparing bounded metadata and pages…").color(k.c.text_muted)),
        );
    }
    if s.compare.cancelled {
        panel = panel.child(
            text(CANCELLED_BANNER)
                .font(k.ty.small)
                .color(k.c.warning.fg)
                .w_full()
                .min_w(0.0)
                .wrap_anywhere()
                .key("compare-cancelled-banner"),
        );
    }
    if let Some(error) = &s.compare.error {
        panel = panel.child(
            text(error)
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .w_full()
                .min_w(0.0)
                .wrap_anywhere()
                .key("compare-error-banner"),
        );
    }
    let selectors = row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(database_selector(
            s,
            k,
            &s.compare_left_filter,
            |state| &mut state.compare_left_filter,
            s.compare.left.as_deref(),
            false,
            "Left",
        ))
        .child(database_selector(
            s,
            k,
            &s.compare_right_filter,
            |state| &mut state.compare_right_filter,
            s.compare.right.as_deref(),
            true,
            "Right",
        ));
    panel = panel.child(selectors);
    let can_compare = cross_tenant_compare::selection_identity(s).is_some() && !s.compare.loading;
    let actions = row()
        .w_full()
        .gap(8.0)
        .child(
            Button::new("Compare")
                .variant(ButtonVariant::Submit)
                .disabled(!can_compare)
                .on_press(|s: &mut State| {
                    cross_tenant_compare::request(
                        s,
                        cross_tenant_compare::CompareIntent::from_user_action(),
                    )
                })
                .build(k)
                .key("compare-start"),
        )
        .child(if s.compare.loading {
            Button::new("Cancel")
                .variant(ButtonVariant::Neutral)
                .on_press(cross_tenant_compare::request_cancel)
                .build(k)
                .key("compare-cancel")
        } else {
            el()
        })
        .child(
            text("Read-only · no sync SQL is generated or offered.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    panel = panel.child(actions);
    if let Some(result) = &s.compare.result {
        panel = panel
            .child(el().role("separator").h(1.0).w_full().fill(k.c.border_base))
            .child(
                col()
                    .w_full()
                    .min_h(0.0)
                    .gap(14.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(structure_section(result, k))
                    .child(data_section(result, k)),
            );
    }
    panel
        .modal(true, cross_tenant_compare::close)
        .on_key(modal_key)
        .focus_return("compare-databases-trigger")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_database_slice_is_bounded() {
        assert!(MAX_VISIBLE_DATABASES <= 100);
    }

    #[test]
    fn cancelled_banner_asks_for_an_explicit_retry() {
        assert!(CANCELLED_BANNER.contains("cancelled"));
        assert!(CANCELLED_BANNER.contains("retry"));
        assert!(!CANCELLED_BANNER.contains("SELECT"));
    }

    fn rows(counts_only: bool) -> RowComparison {
        RowComparison {
            table: "events".into(),
            left_rows: 4,
            right_rows: 4,
            added: 1,
            missing: 1,
            changed: 1,
            samples: vec![ComparedRowSample {
                kind: RowDifferenceKind::Added,
                key: "42".into(),
                detail: "id: 42".into(),
            }],
            key_fallback_used: true,
            counts_only,
            truncated: false,
            cancelled: false,
        }
    }

    #[test]
    fn counts_only_result_shows_notice_and_suppresses_row_diff() {
        let result = rows(true);
        let plan = data_diff_plan(&result);
        assert!(plan.show_counts_only_notice);
        assert_eq!(COUNTS_ONLY_NOTICE, "counts only — no deterministic key");
        assert!(!plan.show_key_fallback_notice);
        assert!(!plan.show_empty_samples_notice);
        assert!(plan.samples.is_empty());
    }

    #[test]
    fn normal_result_keeps_key_fallback_text_and_row_samples() {
        let result = rows(false);
        let plan = data_diff_plan(&result);
        assert!(!plan.show_counts_only_notice);
        assert!(plan.show_key_fallback_notice);
        assert!(!plan.show_empty_samples_notice);
        assert_eq!(plan.samples.len(), 1);
    }

    use my_dbms_ffi::cross_tenant_compare::{
        DatabaseComparison, StructureComparison, StructureDifference,
    };
    use rune::{Cx, Env, Runtime};

    fn profile() -> my_dbms_ffi::ConnectionProfileRecord {
        my_dbms_ffi::ConnectionProfileRecord {
            id: "p".into(),
            name: "Primary profile".into(),
            host: "db.example.invalid".into(),
            port: 3306,
            username: "u".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: my_dbms_ffi::ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    fn idle_state() -> State {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.profiles = vec![profile()];
        state.databases = vec!["tenant_alpha".into(), "tenant_beta".into()];
        state.table = Some("events".into());
        state.compare_open = true;
        state
    }

    fn render(s: &State, _cx: &mut Cx<State>) -> El {
        view(s, _cx, &Kit::neutral(true))
    }

    fn mount(state: State) -> Runtime<State> {
        Runtime::new(state, render, (960.0, 780.0), Env::new(true, 1.0))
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

    fn click_database(rt: &mut Runtime<State>, name: &str, side: usize) {
        rt.frame(0.0);
        let mut matches: Vec<[f32; 4]> = rt
            .elements()
            .into_iter()
            .filter(|element| element.text.as_deref() == Some(name))
            .map(|element| element.rect)
            .collect();
        matches.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let rect = matches
            .get(side)
            .copied()
            .unwrap_or_else(|| panic!("missing {name} button"));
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
    fn idle_sheet_mounts_catalog_selectors_and_closes_from_the_keyed_button() {
        let mut state = idle_state();
        state.profile = None;
        let mut rt = mount(state);
        rt.frame(0.0);
        for key in [
            "compare-panel",
            "compare-close",
            "compare-start",
            "compare-left-filter",
            "compare-right-filter",
        ] {
            assert!(has_key(&rt, key), "missing idle key {key}");
        }
        assert!(!has_key(&rt, "compare-spinner"));
        assert!(!has_key(&rt, "compare-cancel"));
        assert!(!has_key(&rt, "compare-error-banner"));
        assert!(!has_key(&rt, "compare-cancelled-banner"));
        assert!(has_text(
            &rt,
            "current connection · table: events · read-only, same profile only"
        ));
        assert!(rt.elements().iter().any(|element| element.role == "dialog"));
        click_key(&mut rt, "compare-close");
        assert!(!rt.state.compare_open);
    }

    #[test]
    fn mounted_selectors_commit_left_and_right_and_cancel_button_stops_loading() {
        let mut rt = mount(idle_state());
        rt.frame(0.0);
        assert!(
            !rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("compare-start"))
                .unwrap()
                .focusable
        );
        click_database(&mut rt, "tenant_alpha", 0);
        click_database(&mut rt, "tenant_beta", 1);
        assert_eq!(rt.state.compare.left.as_deref(), Some("tenant_alpha"));
        assert_eq!(rt.state.compare.right.as_deref(), Some("tenant_beta"));
        assert!(
            rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("compare-start"))
                .unwrap()
                .focusable
        );
        assert!(has_text(
            &rt,
            "Primary profile · table: events · read-only, same profile only"
        ));

        rt.state.compare.loading = true;
        rt.invalidate();
        rt.frame(0.0);
        rt.frame(0.1);
        rt.frame(0.2);
        assert!(has_key(&rt, "compare-spinner"));
        assert!(has_key(&rt, "compare-cancel"));
        assert!(
            !rt.elements()
                .iter()
                .find(|element| element.key.as_deref() == Some("compare-start"))
                .unwrap()
                .focusable
        );
        click_key(&mut rt, "compare-cancel");
        assert!(rt.state.compare.cancelled);
        assert!(!rt.state.compare.loading);
        click_key(&mut rt, "compare-start");
        assert!(rt.state.compare_open);
    }

    #[test]
    fn error_and_cancelled_banners_render_and_escape_closes_the_modal() {
        let mut state = idle_state();
        state.compare.error =
            Some("Comparison metadata could not be decoded. Retry the comparison.".into());
        state.compare.cancelled = true;
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_key(&rt, "compare-error-banner"));
        assert!(has_key(&rt, "compare-cancelled-banner"));
        assert!(has_text(&rt, CANCELLED_BANNER));
        assert!(has_text(
            &rt,
            "Comparison metadata could not be decoded. Retry the comparison."
        ));
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("x".into()),
            mods: rune::Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.compare_open,
            "unrelated keys do not consume the modal"
        );
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.compare_open);
    }

    fn result(structure: StructureComparison, rows: Option<RowComparison>) -> DatabaseComparison {
        DatabaseComparison { structure, rows }
    }

    #[test]
    fn mounted_diff_renders_every_structure_and_row_kind_with_limit_notices() {
        let structure = StructureComparison {
            tables_left: 3,
            tables_right: 2,
            tables_common: 1,
            differences: vec![
                StructureDifference {
                    kind: StructureDifferenceKind::TableOnlyInLeft,
                    table: "only_left".into(),
                    detail: "present on the left".into(),
                },
                StructureDifference {
                    kind: StructureDifferenceKind::TableOnlyInRight,
                    table: "only_right".into(),
                    detail: "present on the right".into(),
                },
                StructureDifference {
                    kind: StructureDifferenceKind::ColumnsDiffer,
                    table: "events".into(),
                    detail: "email is missing on the right".into(),
                },
            ],
            rows_examined: 18,
            truncated: true,
            cancelled: true,
        };
        let mut row_comparison = rows(false);
        row_comparison.samples = vec![
            ComparedRowSample {
                kind: RowDifferenceKind::Added,
                key: "1".into(),
                detail: "right only".into(),
            },
            ComparedRowSample {
                kind: RowDifferenceKind::Missing,
                key: "2".into(),
                detail: "left only".into(),
            },
            ComparedRowSample {
                kind: RowDifferenceKind::Changed,
                key: "3".into(),
                detail: "email differs".into(),
            },
        ];
        row_comparison.truncated = true;
        row_comparison.cancelled = true;
        let mut state = idle_state();
        state.compare.result = Some(result(structure, Some(row_comparison)));
        let mut rt = mount(state);
        rt.frame(0.0);
        for expected in [
            "Structure — 3 left · 2 right · 1 in both",
            "Only in left",
            "only_left",
            "present on the left",
            "Only in right",
            "only_right",
            "present on the right",
            "Columns differ",
            "email is missing on the right",
            "Structure read cancelled (bounded result, truncated).",
            "Data · events — 1 added · 1 missing · 1 changed",
            "Bounded page read: 4 rows per side (at most 8 samples).",
            "No shared primary key: rows were compared by their full values.",
            "Added",
            "Missing",
            "Changed",
            "email differs",
            "Data read cancelled (bounded result, truncated).",
        ] {
            assert!(has_text(&rt, expected), "missing result text {expected}");
        }
        assert!(rt
            .elements()
            .iter()
            .any(|element| element.role == "separator"));
        assert!(!has_text(&rt, COUNTS_ONLY_NOTICE));
        assert!(!has_text(
            &rt,
            "No row differences found in the bounded pages."
        ));
    }

    #[test]
    fn structure_only_counts_only_and_empty_states_render_distinct_copy() {
        let mut empty_rows = rows(false);
        empty_rows.samples.clear();
        let cases = [
            (
                StructureComparison {
                    truncated: true,
                    ..StructureComparison::default()
                },
                None,
                "Data — no table selected; structure only.",
            ),
            (
                StructureComparison::default(),
                Some(rows(true)),
                COUNTS_ONLY_NOTICE,
            ),
            (
                StructureComparison::default(),
                Some(empty_rows),
                "No row differences found in the bounded pages.",
            ),
        ];
        for (structure, rows, expected) in cases {
            let mut state = idle_state();
            state.compare.result = Some(result(structure, rows));
            let mut rt = mount(state);
            rt.frame(0.0);
            assert!(has_text(&rt, expected), "missing state copy {expected}");
        }
        let mut truncated_structure = StructureComparison::default();
        truncated_structure.truncated = true;
        let mut truncated_empty_rows = rows(false);
        truncated_empty_rows.samples.clear();
        truncated_empty_rows.truncated = true;
        let mut empty = idle_state();
        empty.compare.result = Some(result(truncated_structure, Some(truncated_empty_rows)));
        let mut rt = mount(empty);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "No structure differences found in the bounded metadata read."
        ));
        assert!(has_text(
            &rt,
            "Structure read limited (bounded result, truncated)."
        ));
        assert!(has_text(
            &rt,
            "Data read limited (bounded result, truncated)."
        ));
        let mut limited = idle_state();
        let mut structure_only = StructureComparison::default();
        structure_only.truncated = true;
        limited.compare.result = Some(result(structure_only, Some(rows(true))));
        let mut rt = mount(limited);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "Structure read limited (bounded result, truncated)."
        ));
    }

    #[test]
    fn catalog_slice_notice_and_filter_are_mounted_and_editable() {
        let mut state = idle_state();
        state.databases = (0..101).map(|index| format!("tenant_{index:03}")).collect();
        let mut rt = mount(state);
        rt.frame(0.0);
        assert!(has_text(
            &rt,
            "Showing 100 of 101 databases — filter to narrow the list."
        ));
        click_key(&mut rt, "compare-left-filter");
        for character in "tenant_001".chars() {
            rt.key(rune::KeyEvent {
                key: rune::Key::Text(character.to_string()),
                mods: rune::Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.compare_left_filter.text, "tenant_001");
        let left_filter_rect = rt
            .elements()
            .iter()
            .find(|element| element.key.as_deref() == Some("compare-left-filter"))
            .unwrap()
            .rect;
        let left_matches = rt
            .elements()
            .iter()
            .filter(|element| element.text.as_deref() == Some("tenant_001"))
            .filter(|element| !element.path.contains("compare-left-filter"))
            .filter(|element| element.rect[0] < left_filter_rect[0] + left_filter_rect[2])
            .count();
        assert_eq!(
            left_matches, 1,
            "only the left catalog applies the left filter"
        );
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|element| element.text.as_deref() == Some("tenant_000"))
                .count(),
            1,
            "the unfiltered right catalog still lists the first database"
        );
    }
}
