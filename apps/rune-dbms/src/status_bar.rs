//! High-signal browse status bar.
//!
//! Pure helpers own every wording decision so the footer can be tested without
//! a mounted app; [`view`] only turns an already-decided snapshot into elements.
//! No state, no I/O, and no new dependency live in this module.

use crate::row_count_host::CountValue;
use my_dbms_ffi::TableSortDirection;
use rune::{row, text, El, Tx};
use rune_kit::{Button, ButtonVariant, Kit};

const JUST_NOW: &str = "Updated just now";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortScope {
    Database,
    Page,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SortSummary {
    pub column: String,
    pub direction: TableSortDirection,
    pub scope: SortScope,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum BarState {
    #[default]
    Ready,
    Loading,
    Cancelled,
    Error(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StatusBarSnapshot {
    /// 1-based number of the first row on the current page, when rows exist.
    pub first_row: Option<u64>,
    pub rows_on_page: usize,
    /// The server's row count, exact or estimated. `None` before it resolves.
    pub total: Option<CountValue>,
    pub enabled_filters: usize,
    pub sort: Option<SortSummary>,
    /// Precomputed relative label; `Updated just now` is filtered out as noise.
    pub freshness: Option<String>,
    pub exact_count_loading: bool,
    pub state: BarState,
    /// Transient success confirmation, e.g. "current-view SQL copied".
    pub notice: Option<String>,
}

/// Grouped integer with separators, without the app's Rust version-sensitive
/// `is_multiple_of`.
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Row range with an honest exact/estimated total. An estimate of zero is not
/// a total: it contradicts the loaded page, so the total is omitted instead.
pub fn row_count_text(
    first_row: Option<u64>,
    rows_on_page: usize,
    total: Option<CountValue>,
) -> String {
    let Some(first) = first_row.filter(|_| rows_on_page > 0) else {
        return "No matching rows".to_owned();
    };
    let last = first + rows_on_page as u64 - 1;
    let range = if rows_on_page == 1 {
        first.to_string()
    } else {
        format!("{first}–{last}")
    };
    match total {
        Some(CountValue {
            value,
            is_exact: true,
        }) if value >= last => format!("{range} of {}", grouped(value)),
        Some(CountValue {
            value,
            is_exact: false,
        }) if value > 0 => format!("{range} of ≈{}", grouped(value)),
        _ => range,
    }
}

/// The exact-count action is only offered while the total is an estimate.
pub fn exact_action_label(total: Option<CountValue>, loading: bool) -> Option<&'static str> {
    match total {
        Some(CountValue {
            is_exact: false, ..
        }) if loading => Some("Counting…"),
        Some(CountValue {
            is_exact: false, ..
        }) => Some("Count exact"),
        _ => None,
    }
}

pub fn filter_text(enabled_filters: usize) -> Option<String> {
    match enabled_filters {
        0 => None,
        1 => Some("1 filter".to_owned()),
        count => Some(format!("{count} filters")),
    }
}

pub fn sort_text(sort: &SortSummary) -> String {
    let arrow = match sort.direction {
        TableSortDirection::Ascending => "↑",
        TableSortDirection::Descending => "↓",
    };
    let scope = match sort.scope {
        SortScope::Database => String::new(),
        SortScope::Page => " (page)".to_owned(),
    };
    format!("sorted: {} {}{}", sort.column, arrow, scope)
}

/// Freshness is signal only once the page has actually aged. "Updated just now"
/// repeats what the page install already means, so it is dropped.
pub fn freshness_text(label: Option<&str>) -> Option<String> {
    match label {
        None | Some(JUST_NOW) | Some("") => None,
        Some(value) => Some(value.to_owned()),
    }
}

pub fn state_text(state: &BarState) -> Option<String> {
    match state {
        BarState::Ready => None,
        BarState::Loading => Some("Loading…".to_owned()),
        BarState::Cancelled => Some("Cancelled".to_owned()),
        BarState::Error(message) => Some(message.clone()),
    }
}

/// One flat description of everything the bar currently shows, used as help
/// text and as the single assertion surface for state tests.
pub fn summary_text(bar: &StatusBarSnapshot) -> String {
    let mut parts = Vec::new();
    if let Some(state) = state_text(&bar.state) {
        parts.push(state);
    }
    parts.push(row_count_text(bar.first_row, bar.rows_on_page, bar.total));
    if let Some(filters) = filter_text(bar.enabled_filters) {
        parts.push(filters);
    }
    if let Some(sort) = bar.sort.as_ref() {
        parts.push(sort_text(sort));
    }
    if let Some(freshness) = freshness_text(bar.freshness.as_deref()) {
        parts.push(freshness);
    }
    if let Some(notice) = bar.notice.as_deref() {
        parts.push(notice.to_owned());
    }
    parts.join(" · ")
}

pub trait Host: 'static {
    /// Open the existing filter editor for review.
    fn show_filters(&mut self, tx: &mut Tx);
    /// Dispatch the existing exact-count request.
    fn request_exact_count(&mut self, tx: &mut Tx);
}

/// Renders the decided snapshot. Owns no state; the host supplies only the two
/// actions that already exist elsewhere in the app.
pub fn view<H: Host>(bar: &StatusBarSnapshot, _host: &H, kit: &Kit) -> El {
    let is_error = matches!(bar.state, BarState::Error(_));
    let mut content = row()
        .center_y()
        .gap(6.0)
        .key("status-bar")
        .w_full()
        .min_h(28.0);
    if let Some(state) = state_text(&bar.state) {
        content = content.child(
            text(state)
                .font(kit.ty.caption())
                .color(if is_error {
                    kit.c.danger.fg
                } else {
                    kit.c.text_muted
                })
                .key("status-bar-state"),
        );
    }
    content = content.child(
        text(row_count_text(bar.first_row, bar.rows_on_page, bar.total))
            .font(kit.ty.caption())
            .color(kit.c.text_muted)
            .help(summary_text(bar))
            .key("status-bar-count"),
    );
    if let Some(label) = filter_text(bar.enabled_filters) {
        content = content.child(
            Button::new(label)
                .variant(ButtonVariant::Neutral)
                .control_size(rune_kit::ControlSize::Mini)
                .help("Review the active filters")
                .on_press_tx(|host: &mut H, tx| host.show_filters(tx))
                .build(kit)
                .key("status-bar-filter-chip"),
        );
    }
    if let Some(sort) = bar.sort.as_ref() {
        content = content.child(
            text(sort_text(sort))
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .key("status-bar-sort"),
        );
    }
    if let Some(notice) = bar.notice.as_deref() {
        content = content.child(
            text(notice.to_owned())
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .key("browse-status-detail"),
        );
    }
    if let Some(freshness) = freshness_text(bar.freshness.as_deref()) {
        content = content.child(
            text(freshness)
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .key("status-bar-freshness"),
        );
    }
    if let Some(label) = exact_action_label(bar.total, bar.exact_count_loading) {
        content = content.child(
            Button::new(label)
                .variant(ButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Mini)
                .help("Measure the exact rows these filters match")
                .disabled(bar.exact_count_loading)
                .on_press_tx(|host: &mut H, tx| host.request_exact_count(tx))
                .build(kit)
                .key("status-bar-exact-count"),
        );
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> StatusBarSnapshot {
        StatusBarSnapshot {
            first_row: Some(1),
            rows_on_page: 16,
            total: Some(CountValue {
                value: 1_240,
                is_exact: false,
            }),
            enabled_filters: 1,
            sort: Some(SortSummary {
                column: "event_time".to_owned(),
                direction: TableSortDirection::Descending,
                scope: SortScope::Database,
            }),
            freshness: Some("Updated 2m ago".to_owned()),
            ..StatusBarSnapshot::default()
        }
    }

    #[test]
    fn estimated_total_is_marked_without_the_old_tilde_or_zero() {
        let text = row_count_text(Some(1), 16, bar().total);
        assert_eq!(text, "1–16 of ≈1,240");
        assert!(!text.contains("of ~"));
        assert!(!text.contains("≈0"));
    }

    #[test]
    fn exact_total_has_no_action_or_estimate_marker() {
        let total = CountValue {
            value: 1_240,
            is_exact: true,
        };
        assert_eq!(row_count_text(Some(1), 16, Some(total)), "1–16 of 1,240");
        assert_eq!(exact_action_label(Some(total), false), None);
    }

    #[test]
    fn zero_estimate_is_not_reported_as_a_total() {
        let zero = CountValue {
            value: 0,
            is_exact: false,
        };
        assert_eq!(row_count_text(Some(1), 16, Some(zero)), "1–16");
        assert_eq!(exact_action_label(Some(zero), false), Some("Count exact"));
    }

    #[test]
    fn empty_page_says_no_matching_rows() {
        assert_eq!(row_count_text(None, 0, bar().total), "No matching rows");
    }

    #[test]
    fn filtered_sorted_and_fresh_facts_are_all_present() {
        let summary = summary_text(&bar());
        assert!(summary.contains("1–16 of ≈1,240"));
        assert!(summary.contains("1 filter"));
        assert!(summary.contains("sorted: event_time ↓"));
        assert!(summary.contains("Updated 2m ago"));
        assert!(!summary.contains("Rows 1–16 loaded"));
        assert!(!summary.contains("Get exact count"));
    }

    #[test]
    fn just_now_freshness_and_absent_facts_are_dropped() {
        let mut bar = bar();
        bar.freshness = Some("Updated just now".to_owned());
        bar.enabled_filters = 0;
        bar.sort = None;
        let summary = summary_text(&bar);
        assert!(!summary.contains("Updated just now"));
        assert!(!summary.contains("filter"));
        assert!(!summary.contains("sorted:"));
        assert_eq!(
            freshness_text(Some("Updated 5m ago")).as_deref(),
            Some("Updated 5m ago")
        );
    }

    #[test]
    fn loading_cancelled_and_error_states_are_explicit() {
        let mut bar = bar();
        bar.state = BarState::Loading;
        assert!(summary_text(&bar).contains("Loading…"));
        bar.state = BarState::Cancelled;
        assert!(summary_text(&bar).contains("Cancelled"));
        bar.state = BarState::Error("Count failed".to_owned());
        assert!(summary_text(&bar).contains("Count failed"));
        assert_eq!(state_text(&BarState::Ready), None);
    }

    #[test]
    fn exact_action_is_labelled_and_only_while_resolving() {
        let estimate = CountValue {
            value: 1_240,
            is_exact: false,
        };
        assert_eq!(
            exact_action_label(Some(estimate), false),
            Some("Count exact")
        );
        assert_eq!(exact_action_label(Some(estimate), true), Some("Counting…"));
    }

    #[test]
    fn page_sort_scope_and_ascending_direction_are_shown() {
        let sort = SortSummary {
            column: "status".to_owned(),
            direction: TableSortDirection::Ascending,
            scope: SortScope::Page,
        };
        assert_eq!(sort_text(&sort), "sorted: status ↑ (page)");
    }
}
