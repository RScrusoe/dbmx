//! Centered state view for the browse pane when no page is available.
//!
//! Keeps the existing element keys so the runtime tests and visual-QA captures
//! stay meaningful; only the composition and visual weight change.

use my_dbms_ffi::{TableFilterInput, TableFilterOperator};
use rune::{col, icon, row, text, El, Icon, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::{
    ai_context::{build_prompt, PromptContext},
    cancel_and_load_without_filters, request_table_page, retry_without_filters, State,
    SLOW_LOAD_ESCAPE_SECS,
};

const CARD_MAX_WIDTH: f32 = 560.0;
const MAX_FILTER_LINES: usize = 4;
const MAX_VALUE_CHARS: usize = 48;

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
    } else if !s.status.trim().is_empty() {
        s.status.clone()
    } else if failed {
        "Check the connection or saved filters, then try again.".to_owned()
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

    if !loading && !failed && !s.status.trim().is_empty() {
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

    if let Some(error) = s.error.as_deref() {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .padding(12.0)
                .radius(9.0)
                .fill(k.alpha(k.c.danger.fg, 0.10))
                .child(
                    icon(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION, 16.0)
                        .color(k.c.danger.fg),
                )
                .child(
                    text(error)
                        .font(k.ty.body)
                        .color(k.c.text_base)
                        .wrap()
                        .key("browse-page-error"),
                ),
        );
    }

    if (slow || failed) && (!s.browse.filters.is_empty() || s.browse.sort.is_some()) {
        body = body.child(applied_filters(s, k, slow));
    }

    let mut actions = row().gap(8.0).flex_wrap();
    if slow {
        actions = actions.child(
            Button::new("Stop and load without filters")
                .variant(ButtonVariant::Submit)
                .on_press(cancel_and_load_without_filters)
                .build(k)
                .key("load-without-filters"),
        );
    } else {
        actions = actions.child(
            Button::new("Retry loading table")
                .variant(ButtonVariant::Submit)
                .disabled(loading)
                .on_press(|state: &mut State| {
                    request_table_page(state, false, state.browse.sort.clone())
                })
                .build(k)
                .key("browse-page-retry"),
        );
        if failed && (!s.browse.filters.is_empty() || s.browse.sort.is_some()) {
            actions = actions.child(
                Button::new("Retry without filters")
                    .variant(ButtonVariant::Neutral)
                    .on_press(retry_without_filters)
                    .build(k)
                    .key("browse-page-retry-without-filters"),
            );
        }
    }
    if slow || failed {
        let prompt = browse_ai_prompt(s);
        actions = actions.child(
            Button::new("Copy prompt for AI")
                .variant(ButtonVariant::Neutral)
                .help("Copy a focused explanation prompt for this load")
                .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                    tx.copy(prompt.clone());
                })
                .build(k)
                .key("browse-page-copy-ai-prompt"),
        );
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

/// Builds a bounded, secret-free prompt for the slow/failed load card. The
/// generated browse SQL is rendered on demand by the engine and is not retained
/// in `State`, so no `raw` section is supplied here.
fn browse_ai_prompt(s: &State) -> String {
    let mut details: Vec<(&str, String)> = Vec::new();
    if let Some(profile) = s.profile.as_deref() {
        details.push(("Profile", profile.to_owned()));
    }
    if let Some(database) = s.database.as_deref() {
        details.push(("Database", database.to_owned()));
    }
    details.push((
        "Table",
        s.table.as_deref().unwrap_or("this table").to_owned(),
    ));
    details.push(("Elapsed seconds", s.table_load_elapsed_secs.to_string()));
    details.push((
        "Status",
        if s.status.trim().is_empty() {
            "none".to_owned()
        } else {
            s.status.trim().to_owned()
        },
    ));
    if let Some(error) = s.error.as_deref() {
        details.push(("Error", error.to_owned()));
    }
    let filters: Vec<String> = s
        .browse
        .filters
        .iter()
        .take(MAX_FILTER_LINES)
        .map(filter_line)
        .collect();
    if !filters.is_empty() {
        details.push(("Filters", filters.join(" | ")));
    }
    if let Some(sort) = s.browse.sort.as_ref() {
        details.push((
            "Sort",
            format!("{} {}", sort.column, sort_direction(sort.direction)),
        ));
    }
    let ctx = PromptContext {
        title: "Why this table load is slow (or failed)",
        sql: None,
        mode: None,
        details,
        raw: None,
        ask: "Given the table, filters, timing and error, explain the likely cause, what these filters mean for the query, and what I should try next. Be concrete and beginner friendly.",
    };
    build_prompt(&ctx)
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
    use rune::{Cx, Env, Runtime};

    fn mounted_prompt_text(state: State) -> String {
        fn test_view(state: &State, _: &mut Cx<State>) -> El {
            view(state, &Kit::neutral(true))
        }
        let mut runtime = Runtime::new(state, test_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-page-copy-ai-prompt"))
            .expect("mounted browse AI prompt button")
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
    fn slow_load_ai_prompt_button_mounts_with_bounded_redacted_context() {
        let secret = "password=supersecret123xyz";
        let state = State {
            profile: Some("profile-a".into()),
            database: Some("tenant_a".into()),
            table: Some("candidates".into()),
            table_load_elapsed_secs: SLOW_LOAD_ESCAPE_SECS,
            loading: true,
            browse: crate::browse::BrowseState {
                filters: vec![TableFilterInput {
                    column: "notes".into(),
                    operator: TableFilterOperator::Contains,
                    value: Some(secret.into()),
                    second_value: None,
                }],
                ..crate::browse::BrowseState::default()
            },
            ..State::default()
        };
        let prompt = mounted_prompt_text(state);
        assert!(prompt.starts_with("# Why this table load is slow (or failed)\n"));
        assert!(prompt.contains("Profile: profile-a"));
        assert!(prompt.contains("Database: tenant_a"));
        assert!(prompt.contains("Table: candidates"));
        assert!(prompt.contains("Filters:"));
        assert!(prompt.contains("notes"));
        assert!(prompt.contains("Given the table, filters, timing and error"));
        assert!(prompt.contains("[redacted]"));
        assert!(!prompt.contains("supersecret123xyz"));
    }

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
}
