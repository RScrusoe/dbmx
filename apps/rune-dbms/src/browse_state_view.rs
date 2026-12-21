//! Centered state view for the browse pane when no page is available.
//!
//! Keeps the existing element keys so the runtime tests and visual-QA captures
//! stay meaningful; only the composition and visual weight change.

use my_dbms_ffi::{TableFilterInput, TableFilterOperator};
use rune::{col, icon, row, spacer, text, El, Icon, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};

use crate::{
    cancel_and_load_without_filters, profile_actions_host, request_table_page,
    retry_without_filters, ConnectionStatus, State, SLOW_LOAD_ESCAPE_SECS,
};

const CARD_MAX_WIDTH: f32 = 560.0;
const MAX_FILTER_LINES: usize = 4;
const MAX_VALUE_CHARS: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryAction {
    StopWithoutFilters,
    Retry,
    RetryWithoutFilters,
    Reconnect,
}

/// The card's recovery actions, each with its button weight. Exactly one is
/// primary (`Submit`): a dead connection makes Reconnect primary and demotes
/// the retries, which cannot succeed until the connection is back.
fn recovery_plan(
    slow: bool,
    failed: bool,
    connection_down: bool,
    has_applied_filters: bool,
) -> Vec<(RecoveryAction, ButtonVariant)> {
    if slow {
        let mut plan = vec![(RecoveryAction::StopWithoutFilters, ButtonVariant::Submit)];
        if connection_down {
            plan.push((RecoveryAction::Reconnect, ButtonVariant::Neutral));
        }
        return plan;
    }
    let retry_weight = if connection_down {
        ButtonVariant::Neutral
    } else {
        ButtonVariant::Submit
    };
    let mut plan = vec![(RecoveryAction::Retry, retry_weight)];
    if failed && has_applied_filters {
        plan.push((RecoveryAction::RetryWithoutFilters, ButtonVariant::Neutral));
    }
    if connection_down {
        plan.insert(0, (RecoveryAction::Reconnect, ButtonVariant::Submit));
    }
    plan
}

pub(crate) fn view(s: &State, k: &Kit) -> El {
    let loading = s.loading;
    let failed = !loading && s.error.is_some();
    let slow = loading && s.table_load_elapsed_secs >= SLOW_LOAD_ESCAPE_SECS;
    let table = s.table.as_deref().unwrap_or("this table");

    let title = if failed {
        "Couldn't load table".to_owned()
    } else {
        format!("{table} · No page loaded")
    };
    let detail = if slow {
        format!(
            "Still running after {}s. The saved filters may be slow — you can stop and load without them.",
            s.table_load_elapsed_secs
        )
    } else if loading {
        "Loading the first page of this table…".to_owned()
    } else if failed {
        "Check the connection or saved filters, then try again.".to_owned()
    } else if !s.status.trim().is_empty() {
        s.status.clone()
    } else {
        "No page has been loaded for this table.".to_owned()
    };

    let marker: &'static Icon = if failed {
        &rune_theme_opencode::icons::CIRCLE_EXCLAMATION
    } else {
        &rune_theme_opencode::icons::INFO
    };
    let marker_color = if failed { k.c.danger.fg } else { k.c.bg_accent };

    let mut body = col().gap(12.0).grow(1.0).min_w(0.0).child(
        text(title)
            .role("heading")
            .level(2)
            .font(TextStyle::new(17.0, 650.0))
            .color(k.c.text_base)
            .wrap()
            .key("browse-page-state-title"),
    );

    if !loading && !failed && !s.status.trim().is_empty() && detail != s.status {
        body = body.child(
            text(s.status.clone())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap(),
        );
    }

    body = body.child(
        text(detail)
            .font(k.ty.body)
            .color(k.c.text_muted)
            .wrap()
            .key("browse-page-detail"),
    );
    // The status is a breadcrumb, not a second title: keep it small and faint.
    if failed && !s.status.trim().is_empty() {
        body = body.child(
            text(s.status.clone())
                .key("browse-page-status")
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap(),
        );
    }

    if let Some(error) = s.error.as_deref() {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(10.0)
                .padding(12.0)
                .radius(9.0)
                .fill(k.alpha(k.c.danger.fg, 0.10))
                .role("alert")
                .child(
                    icon(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION, 16.0)
                        .color(k.c.danger.fg),
                )
                .child(
                    text(error)
                        .font(k.ty.body)
                        .color(k.c.text_base)
                        .wrap()
                        .selectable(true)
                        .selection_color(crate::theme::selection(k))
                        .key("browse-page-error"),
                )
                .child(spacer())
                .child(
                    IconButton::new(&rune_theme_opencode::icons::COPY)
                        .label("Copy error")
                        .help("Copy the error text")
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press_tx(|state: &mut State, tx: &mut Tx| {
                            if let Some(error) = state.error.clone() {
                                tx.copy(error);
                                state.status = "Error copied".into();
                            }
                        })
                        .build(k)
                        .key("browse-page-copy-error"),
                ),
        );
    }

    if (slow || failed) && (!s.browse.filters.is_empty() || s.browse.sort.is_some()) {
        body = body.child(applied_filters(s, k, slow));
    }

    let connection_down = matches!(
        s.connection_status,
        ConnectionStatus::Disconnected | ConnectionStatus::Failed
    );
    let reconnect = |variant: ButtonVariant| {
        Button::new("Reconnect")
            .variant(variant)
            .help("Reconnect this profile")
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                if let Some(profile) = state.profile.clone() {
                    profile_actions_host::request_reconnect(state, &profile, tx);
                }
            })
            .build(k)
            .key("browse-page-reconnect")
    };
    let mut actions = row().gap(8.0).flex_wrap();
    for (action, variant) in recovery_plan(
        slow,
        failed,
        connection_down,
        !s.browse.filters.is_empty() || s.browse.sort.is_some(),
    ) {
        let button = match action {
            RecoveryAction::StopWithoutFilters => Button::new("Stop and load without filters")
                .variant(variant)
                .on_press(cancel_and_load_without_filters)
                .build(k)
                .key("load-without-filters"),
            RecoveryAction::Retry => Button::new("Retry loading table")
                .variant(variant)
                .disabled(loading)
                .on_press(|state: &mut State| {
                    request_table_page(state, false, state.browse.sort.clone())
                })
                .build(k)
                .key("browse-page-retry"),
            RecoveryAction::RetryWithoutFilters => Button::new("Retry without filters")
                .variant(variant)
                .on_press(retry_without_filters)
                .build(k)
                .key("browse-page-retry-without-filters"),
            RecoveryAction::Reconnect => reconnect(variant),
        };
        actions = actions.child(button);
    }
    body = body.child(actions);

    if slow {
        body = body.child(
            text("You can keep waiting — the current request is still running.")
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap(),
        );
    }

    col()
        .key("browse-page-unavailable")
        .w_full()
        .grow(1.0)
        .center()
        .padding(24.0)
        .child(
            col()
                .gap(0.0)
                .w_full()
                .padding(24.0)
                .max_w(CARD_MAX_WIDTH)
                .radius(14.0)
                .fill(k.c.layer_02)
                .border(1.0, k.c.border_base)
                .child(
                    row()
                        .w_full()
                        .gap(14.0)
                        .items_start()
                        .child(
                            row()
                                .w(44.0)
                                .h(44.0)
                                .center()
                                .radius(11.0)
                                .fill(k.alpha(marker_color, 0.12))
                                .child(icon(marker, 22.0).color(marker_color)),
                        )
                        .child(body),
                ),
        )
}

/// The browse pane with no table chosen: recent tables as one-press chips and
/// the shortcuts that reach the sidebar and the palette.
pub(crate) fn no_table_selected(s: &State, k: &Kit) -> El {
    let recents = crate::table_sidebar_navigation::recent_names(s);
    let mut body = col()
        .key("no-table-selected")
        .w_full()
        .grow(1.0)
        .center()
        .padding(24.0)
        .gap(10.0)
        .child(
            text("No table selected")
                .key("no-table-selected-title")
                .font(crate::theme::text::heading())
                .color(k.c.text_base),
        )
        .child(
            text("Pick a table from the sidebar, or use a shortcut below.")
                .key("no-table-selected-detail")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    if !recents.is_empty() {
        let mut chips = row().gap(6.0).flex_wrap().justify_center();
        for name in recents {
            let target = name.clone();
            chips = chips.child(
                Button::new(name.clone())
                    .variant(ButtonVariant::Neutral)
                    .control_size(rune_kit::ControlSize::Small)
                    .help(format!("Open {name}"))
                    .on_press(move |state: &mut State| {
                        crate::choose_table(state, target.clone(), true)
                    })
                    .build(k)
                    .key(format!("no-table-recent-{name}")),
            );
        }
        body = body.child(
            col()
                .gap(6.0)
                .child(text("Recent").font(k.ty.small).color(k.c.text_faint))
                .child(chips),
        );
    }
    let hints = [
        ("Command palette", "Every action"),
        ("Focus table search", "Search the sidebar"),
        ("Move table selection", "Move through tables"),
        ("Open highlighted table", "Open the highlighted table"),
    ];
    let mut hint_list = col().gap(4.0);
    for (action, label) in hints {
        let Some(chords) = crate::keybind_catalog::chord_labels(action) else {
            continue;
        };
        hint_list = hint_list.child(
            row()
                .gap(8.0)
                .center_y()
                .child(rune_kit::Keybind::new(&chords).build(k))
                .child(text(label).font(k.ty.small).color(k.c.text_muted)),
        );
    }
    body.child(hint_list)
}

fn applied_filters(s: &State, k: &Kit, slow: bool) -> El {
    let label = if slow {
        "Filters applied to this load"
    } else {
        "Filters applied"
    };
    let block = col().gap(6.0).w_full().min_w(0.0).child(
        text(label)
            .font(k.ty.small)
            .color(k.c.text_muted)
            .key("browse-page-filters-label"),
    );

    let mut list = col()
        .gap(4.0)
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .radius(8.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base);

    for filter in s.browse.filters.iter().take(MAX_FILTER_LINES) {
        list = list.child(
            text(filter_line(filter))
                .font(k.ty.small)
                .color(k.c.text_base)
                .wrap()
                .key(format!("browse-page-filter-{}", filter.column)),
        );
    }
    if s.browse.filters.len() > MAX_FILTER_LINES {
        list = list.child(
            text(format!(
                "… and {} more",
                s.browse.filters.len() - MAX_FILTER_LINES
            ))
            .font(k.ty.small)
            .color(k.c.text_faint),
        );
    }
    if let Some(sort) = s.browse.sort.as_ref() {
        list = list.child(
            text(format!(
                "Sort: {} {}",
                sort.column,
                sort_direction(sort.direction)
            ))
            .font(k.ty.small)
            .color(k.c.text_muted)
            .wrap()
            .key("browse-page-sort"),
        );
    }
    block.child(list)
}

fn filter_line(filter: &TableFilterInput) -> String {
    let mut line = format!("{}  {}", filter.column, operator_label(filter.operator));
    if let Some(value) = filter.value.as_deref() {
        line.push_str("  ");
        line.push_str(&truncate(value, MAX_VALUE_CHARS));
    }
    if let Some(second) = filter.second_value.as_deref() {
        line.push_str(" … ");
        line.push_str(&truncate(second, MAX_VALUE_CHARS));
    }
    line
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn sort_direction(direction: my_dbms_ffi::TableSortDirection) -> &'static str {
    use my_dbms_ffi::TableSortDirection;
    match direction {
        TableSortDirection::Ascending => "↑",
        TableSortDirection::Descending => "↓",
    }
}

fn operator_label(operator: TableFilterOperator) -> &'static str {
    use TableFilterOperator as Op;
    match operator {
        Op::Contains => "contains",
        Op::DoesNotContain => "does not contain",
        Op::StartsWith => "starts with",
        Op::DoesNotStartWith => "does not start with",
        Op::EndsWith => "ends with",
        Op::DoesNotEndWith => "does not end with",
        Op::MatchesRegex => "matches regex",
        Op::DoesNotMatchRegex => "does not match regex",
        Op::Equal => "=",
        Op::NotEqual => "≠",
        Op::In => "in",
        Op::NotIn => "not in",
        Op::GreaterThan => ">",
        Op::GreaterOrEqual => "≥",
        Op::LessThan => "<",
        Op::LessOrEqual => "≤",
        Op::Between => "between",
        Op::NotBetween => "not between",
        Op::IsEmpty => "is empty",
        Op::IsNotEmpty => "is not empty",
        Op::IsTrue => "is true",
        Op::IsFalse => "is false",
        Op::JsonContains => "json contains",
        Op::JsonDoesNotContain => "json does not contain",
        Op::HasJsonPath => "has json path",
        Op::DoesNotHaveJsonPath => "does not have json path",
        Op::IsNull => "is null",
        Op::IsNotNull => "is not null",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_line_shows_column_operator_and_value() {
        let filter = TableFilterInput {
            column: "tenant_id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("42".into()),
            second_value: None,
        };
        assert_eq!(filter_line(&filter), "tenant_id  =  42");
    }

    #[test]
    fn filter_line_truncates_long_values_at_a_char_boundary() {
        let filter = TableFilterInput {
            column: "notes".into(),
            operator: TableFilterOperator::Contains,
            value: Some("x".repeat(200)),
            second_value: None,
        };
        let line = filter_line(&filter);
        assert!(line.contains('…'));
        assert!(line.chars().count() < 100);
    }

    #[test]
    fn null_operator_and_between_values_are_represented() {
        assert_eq!(
            operator_label(TableFilterOperator::IsNotNull),
            "is not null"
        );
        let filter = TableFilterInput {
            column: "created_at".into(),
            operator: TableFilterOperator::Between,
            value: Some("2026-01-01".into()),
            second_value: Some("2026-12-31".into()),
        };
        assert_eq!(
            filter_line(&filter),
            "created_at  between  2026-01-01 … 2026-12-31"
        );
    }

    use rune::{Cx, Env, Runtime};

    #[derive(Default)]
    struct Host {
        state: State,
    }

    fn runtime_view(host: &Host, cx: &mut Cx<Host>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        view(&host.state, &kit)
    }

    fn scene(elapsed_secs: u64, error: Option<&str>) -> Host {
        let mut state = State::default();
        state.loading = error.is_none();
        state.error = error.map(str::to_owned);
        state.table = Some("events".into());
        state.table_load_elapsed_secs = elapsed_secs;
        state.browse.filters = vec![TableFilterInput {
            column: "tenant_id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("42".into()),
            second_value: None,
        }];
        state.browse.sort = Some(my_dbms_ffi::TableSortInput {
            column: "created_at".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        });
        Host { state }
    }

    #[test]
    fn empty_state_does_not_repeat_the_status_line() {
        let mut state = State::default();
        state.table = Some("events".into());
        state.status = "Not connected · choose a connection to continue".into();
        let mut runtime = Runtime::new(
            Host { state },
            runtime_view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let copies = runtime
            .elements()
            .iter()
            .filter(|element| {
                element.text.as_deref() == Some("Not connected · choose a connection to continue")
            })
            .count();
        assert_eq!(
            copies, 1,
            "status must appear once, not as subtitle and detail"
        );
    }

    #[test]
    fn applied_filters_strip_appears_only_for_a_slow_loading_state() {
        for (elapsed_secs, expected_label) in [
            (SLOW_LOAD_ESCAPE_SECS - 1, None),
            (SLOW_LOAD_ESCAPE_SECS, Some("Filters applied to this load")),
        ] {
            let mut runtime = Runtime::new(
                scene(elapsed_secs, None),
                runtime_view,
                (900.0, 620.0),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let label = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("browse-page-filters-label"));
            match expected_label {
                None => assert!(
                    label.is_none(),
                    "a normal loading state must not show the applied-filters strip"
                ),
                Some(expected) => {
                    assert_eq!(
                        label.and_then(|element| element.text.as_deref()),
                        Some(expected)
                    );
                    assert!(elements.iter().any(|element| {
                        element.key.as_deref() == Some("browse-page-filter-tenant_id")
                    }));
                    assert!(elements
                        .iter()
                        .any(|element| element.key.as_deref() == Some("browse-page-sort")));
                    assert!(elements
                        .iter()
                        .any(|element| element.key.as_deref() == Some("load-without-filters")));
                }
            }
        }
    }

    #[test]
    fn failed_state_uses_the_plain_filters_label_and_not_the_slow_escape() {
        let mut runtime = Runtime::new(
            scene(0, Some("connection refused")),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let label = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("browse-page-filters-label"))
            .expect("failed loads still disclose their filters");
        assert_eq!(label.text.as_deref(), Some("Filters applied"));
        assert!(!elements
            .iter()
            .any(|element| element.key.as_deref() == Some("load-without-filters")));
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-page-retry-without-filters")));
    }

    #[test]
    fn dead_connection_makes_reconnect_the_only_primary_recovery() {
        let plan = recovery_plan(false, true, true, true);
        assert_eq!(
            plan.first(),
            Some(&(RecoveryAction::Reconnect, ButtonVariant::Submit))
        );
        assert_eq!(
            plan.iter()
                .filter(|(_, variant)| *variant == ButtonVariant::Submit)
                .count(),
            1,
            "a dead connection offers exactly one primary action: {plan:?}"
        );
        assert!(plan
            .iter()
            .any(|(action, _)| *action == RecoveryAction::RetryWithoutFilters));
    }

    #[test]
    fn live_connection_keeps_retry_primary() {
        let plan = recovery_plan(false, true, false, true);
        assert_eq!(
            plan.first(),
            Some(&(RecoveryAction::Retry, ButtonVariant::Submit))
        );
        assert_eq!(
            plan.iter()
                .filter(|(_, variant)| *variant == ButtonVariant::Submit)
                .count(),
            1
        );
        assert!(!plan
            .iter()
            .any(|(action, _)| *action == RecoveryAction::Reconnect));
    }

    #[test]
    fn failed_state_puts_copy_error_on_the_error_row() {
        let mut host = scene(0, Some("connection refused"));
        host.state.connection_status = ConnectionStatus::Disconnected;
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let error = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("browse-page-error"))
            .expect("error text")
            .rect;
        let copy = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("browse-page-copy-error"))
            .expect("copy error icon")
            .rect;
        assert!(
            copy[1] >= error[1] - 1.0 && copy[1] <= error[1] + error[3] + 1.0,
            "copy error belongs to the error row: copy {copy:?} vs error {error:?}"
        );
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-page-reconnect")));
    }
}
