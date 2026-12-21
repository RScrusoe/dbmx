//! High-signal browse status bar.
//!
//! Pure helpers own every wording decision so the footer can be tested without
//! a mounted app; [`view`] only turns an already-decided snapshot into elements.
//! No state, no I/O, and no new dependency live in this module.

use crate::row_count_host::{abbreviated, CountValue, EXACT_HELP};
use my_dbms_ffi::TableSortDirection;
use rune::{row, text, El, Tx};
use rune_kit::{Button, ButtonVariant, Kit};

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
    /// Tooltip for the count, decided by `RowCountState::help_text()`. Optional
    /// so hosts that have not wired it yet keep the older summary tooltip.
    pub count_help: Option<String>,
    /// Retained only because `main.rs` still constructs these fields; the bar
    /// no longer renders filter/sort summaries. Owner can drop them together
    /// with the snapshot construction in `main.rs`.
    #[allow(dead_code)]
    pub enabled_filters: usize,
    #[allow(dead_code)]
    pub sort: Option<SortSummary>,
    /// Retained because `main.rs` still constructs this field; the bar no longer
    /// renders freshness. The owner can drop it with the snapshot construction.
    pub freshness: Option<String>,
    pub exact_count_loading: bool,
    pub state: BarState,
    /// Transient success confirmation, e.g. "current-view SQL copied".
    pub notice: Option<String>,
    /// The footer's overflow menu already offers Diagnostics.
    pub hide_diagnostics: bool,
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
    let range = format!("Rows {first}–{last}");
    match total {
        Some(CountValue {
            value,
            is_exact: true,
        }) if value >= last => format!("{range} of {}", grouped(value)),
        Some(CountValue {
            value,
            is_exact: false,
        }) if value > 0 => format!("{range} of ~{}", abbreviated(value)),
        // The live snapshot exposes only resolved totals, so a loaded page
        // without one is the pending estimate. Swift marks that "of …".
        None => format!("{range} of …"),
        _ => range,
    }
}

/// The action stays available after an exact measurement so it can be bounded
/// and re-issued for the same filters/context.
pub fn exact_action_label(total: Option<CountValue>, loading: bool) -> Option<&'static str> {
    match total {
        Some(CountValue { .. }) if loading => Some("Counting…"),
        Some(CountValue {
            is_exact: false, ..
        }) => Some("Get exact count"),
        Some(CountValue { is_exact: true, .. }) => Some("Recount"),
        None => None,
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
    /// Label for the diagnostics entry point, or `None` to hide it.
    fn diagnostics_label(&self) -> Option<&'static str> {
        None
    }
    /// Open the diagnostics window (same action as the global chord).
    fn show_diagnostics(&mut self, _tx: &mut Tx) {}
}

/// Renders the decided snapshot. Owns no state; the host supplies only the
/// actions that already exist elsewhere in the app.
pub fn view<H: Host>(bar: &StatusBarSnapshot, host: &H, kit: &Kit) -> El {
    let is_error = matches!(bar.state, BarState::Error(_));
    // Natural width: the footer pins this on the left so the count is never
    // squeezed by the action cluster.
    let mut content = row().center_y().gap(8.0).key("status-bar").min_h(28.0);
    if let Some(state) = state_text(&bar.state) {
        content = content.child(
            text(state)
                .font(kit.ty.caption())
                .color(if is_error {
                    kit.c.danger.fg
                } else {
                    kit.c.text_muted
                })
                .role(if is_error { "alert" } else { "status" })
                .key("status-bar-state"),
        );
    }
    content = content.child(
        text(row_count_text(bar.first_row, bar.rows_on_page, bar.total))
            .font(kit.ty.caption())
            .color(kit.c.text_muted)
            .help(bar.count_help.clone().unwrap_or_else(|| summary_text(bar)))
            .key("status-bar-count"),
    );
    if let Some(notice) = bar.notice.as_deref() {
        content = content.child(
            text(notice.to_owned())
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .role("status")
                .key("browse-status-detail"),
        );
    }
    if let Some(label) = exact_action_label(bar.total, bar.exact_count_loading) {
        content = content.child(
            Button::new(label)
                .variant(ButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Mini)
                .help(EXACT_HELP)
                .disabled(bar.exact_count_loading)
                .on_press_tx(|host: &mut H, tx| host.request_exact_count(tx))
                .build(kit)
                .key("status-bar-exact-count"),
        );
    }
    if !bar.hide_diagnostics {
        if let Some(label) = host.diagnostics_label() {
            content = content.child(
                Button::new(label)
                    .variant(ButtonVariant::Ghost)
                    .control_size(rune_kit::ControlSize::Mini)
                    .help("Open the session diagnostics window.")
                    .on_press_tx(|host: &mut H, tx| host.show_diagnostics(tx))
                    .build(kit)
                    .help_keys(crate::keybind_catalog::Chord::cmd_shift("d").keycaps())
                    .key("status-bar-diagnostics"),
            );
        }
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, Env, Runtime};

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

    #[derive(Default)]
    struct BarHost {
        snapshot: StatusBarSnapshot,
        filter_reviews: usize,
        exact_requests: usize,
    }

    impl Host for BarHost {
        fn show_filters(&mut self, _tx: &mut Tx) {
            self.filter_reviews += 1;
        }
        fn request_exact_count(&mut self, _tx: &mut Tx) {
            self.exact_requests += 1;
        }
    }

    fn bar_view(state: &BarHost, cx: &mut Cx<BarHost>) -> El {
        view(
            &state.snapshot,
            state,
            crate::settings_view::appearance::base_kit_for_cx(cx),
        )
    }

    fn render(snapshot: StatusBarSnapshot) -> Runtime<BarHost> {
        let mut runtime = Runtime::new(
            BarHost {
                snapshot,
                ..BarHost::default()
            },
            bar_view,
            (900.0, 80.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
    }

    #[test]
    fn estimated_total_is_abbreviated_without_the_old_symbol() {
        let text = row_count_text(Some(1), 16, bar().total);
        assert_eq!(text, "Rows 1–16 of ~1.2K");
        assert!(!text.contains("≈"));
        assert!(!text.contains("of ~0"));
    }

    #[test]
    fn pending_total_uses_the_swift_ellipsis_marker() {
        assert_eq!(row_count_text(Some(1), 16, None), "Rows 1–16 of …");
    }

    #[test]
    fn single_row_range_keeps_the_rows_prefix() {
        assert_eq!(
            row_count_text(
                Some(7),
                1,
                Some(CountValue {
                    value: 7,
                    is_exact: true,
                })
            ),
            "Rows 7–7 of 7"
        );
    }

    #[test]
    fn exact_total_has_no_estimate_marker_but_keeps_a_recount_action() {
        let total = CountValue {
            value: 1_240,
            is_exact: true,
        };
        assert_eq!(
            row_count_text(Some(1), 16, Some(total)),
            "Rows 1–16 of 1,240"
        );
        assert_eq!(exact_action_label(Some(total), false), Some("Recount"));
    }

    #[test]
    fn zero_estimate_is_not_reported_as_a_total() {
        let zero = CountValue {
            value: 0,
            is_exact: false,
        };
        assert_eq!(row_count_text(Some(1), 16, Some(zero)), "Rows 1–16");
        assert_eq!(
            exact_action_label(Some(zero), false),
            Some("Get exact count")
        );
    }

    #[test]
    fn empty_page_says_no_matching_rows() {
        assert_eq!(row_count_text(None, 0, bar().total), "No matching rows");
    }

    #[test]
    fn count_is_present_without_freshness_filter_or_sort_summaries() {
        let summary = summary_text(&bar());
        assert!(summary.contains("Rows 1–16 of ~1.2K"));
        assert!(!summary.contains("Updated"));
        assert!(!summary.contains("1 filter"));
        assert!(!summary.contains("sorted:"));
        assert!(!summary.contains("Rows 1–16 loaded"));
        assert!(!summary.contains("Get exact count"));
    }

    #[test]
    fn freshness_is_absent_from_the_summary_for_every_label() {
        for label in [None, Some("Updated just now"), Some("Updated 5m ago")] {
            let mut bar = bar();
            bar.freshness = label.map(str::to_owned);
            let summary = summary_text(&bar);
            assert!(!summary.contains("Updated"), "label: {label:?}");
            assert!(!summary.contains("filter"), "label: {label:?}");
            assert!(!summary.contains("sorted:"), "label: {label:?}");
        }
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
    fn exact_action_labels_each_phase_including_recount() {
        let estimate = CountValue {
            value: 1_240,
            is_exact: false,
        };
        let exact = CountValue {
            value: 1_240,
            is_exact: true,
        };
        assert_eq!(
            exact_action_label(Some(estimate), false),
            Some("Get exact count")
        );
        assert_eq!(exact_action_label(Some(estimate), true), Some("Counting…"));
        assert_eq!(exact_action_label(Some(exact), false), Some("Recount"));
        assert_eq!(exact_action_label(Some(exact), true), Some("Counting…"));
        assert_eq!(exact_action_label(None, false), None);
    }

    #[test]
    fn rendered_bar_omits_filter_sort_and_freshness_but_keeps_count() {
        let runtime = render(bar());
        let elements = runtime.elements();
        assert!(!elements.iter().any(|element| matches!(
            element.key.as_deref(),
            Some("status-bar-filter-chip") | Some("status-bar-sort")
        )));
        assert!(!elements.iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("filter") || text.contains("sorted:"))));
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("status-bar-count")));
        assert!(!elements
            .iter()
            .any(|element| element.key.as_deref() == Some("status-bar-freshness")));
        assert!(!elements.iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Updated"))));
    }

    #[test]
    fn freshness_ring_and_label_are_never_rendered() {
        for label in ["Updated just now", "Updated 1m ago", "Updated 25m ago"] {
            let mut aged = bar();
            aged.freshness = Some(label.to_owned());
            let elements = render(aged).elements();
            assert!(!elements
                .iter()
                .any(|element| element.key.as_deref() == Some("status-bar-freshness-ring")));
            assert!(!elements
                .iter()
                .any(|element| element.key.as_deref() == Some("status-bar-freshness")));
            assert!(!elements.iter().any(|element| element
                .text
                .as_deref()
                .is_some_and(|text| text.contains("Updated"))));
        }
    }

    #[test]
    fn rendered_exact_action_switches_from_count_to_recount() {
        let elements = render(bar()).elements();
        assert!(elements.iter().any(|element| {
            element.key.as_deref() == Some("status-bar-exact-count")
                && element.label.as_deref() == Some("Get exact count")
        }));

        let mut exact = bar();
        exact.total = Some(CountValue {
            value: 1_240,
            is_exact: true,
        });
        let elements = render(exact).elements();
        assert!(elements.iter().any(|element| {
            element.key.as_deref() == Some("status-bar-exact-count")
                && element.label.as_deref() == Some("Recount")
        }));
    }

    #[test]
    fn count_help_from_the_row_count_state_is_mounted_as_the_tooltip() {
        let help = "Approximately 1.2K rows match the current filters. This is the server's estimate: use Get exact count to measure the matching set.";
        let mut bar = bar();
        bar.count_help = Some(help.to_owned());
        let count = render(bar)
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("status-bar-count"))
            .expect("count element");
        assert_eq!(count.help.as_deref(), Some(help));
    }

    #[test]
    fn exact_count_button_help_is_specific_for_both_labels() {
        for total in [
            bar().total.expect("estimate"),
            CountValue {
                value: 1_240,
                is_exact: true,
            },
        ] {
            let mut bar = bar();
            bar.total = Some(total);
            let button = render(bar)
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("status-bar-exact-count"))
                .expect("exact count button");
            assert_eq!(button.help.as_deref(), Some(EXACT_HELP));
        }
    }

    fn a11y_role(runtime: &Runtime<BarHost>, key: &str) -> Option<String> {
        fn find(node: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
            if node.get("key").and_then(|value| value.as_str()) == Some(key) {
                return node.get("role").cloned();
            }
            node.get("children")
                .and_then(|children| children.as_array())
                .and_then(|children| children.iter().find_map(|child| find(child, key)))
        }
        find(&runtime.accessibility_json(), key).and_then(|role| role.as_str().map(str::to_owned))
    }

    #[test]
    fn footer_status_is_a_polite_status_and_an_error_is_an_alert() {
        let mut loading = bar();
        loading.state = BarState::Loading;
        let runtime = render(loading);
        assert_eq!(
            a11y_role(&runtime, "status-bar-state").as_deref(),
            Some("status")
        );
        assert_eq!(
            a11y_role(&runtime, "status-bar-count").as_deref(),
            Some("label"),
            "the row count is plain text, not a live status"
        );

        let mut failed = bar();
        failed.state = BarState::Error("The page could not load.".into());
        let runtime = render(failed);
        assert_eq!(
            a11y_role(&runtime, "status-bar-state").as_deref(),
            Some("alert")
        );
    }
}
