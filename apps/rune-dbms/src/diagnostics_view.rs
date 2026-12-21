//! Rune rendering for the Swift Diagnostics workspace. The host passes a
//! narrow set of typed callbacks; this module has no dependency on app State.
use crate::ai_context::{build_prompt, PromptContext};
use crate::diagnostics::{
    cache_detail, cache_explorer_text, outcomes_detail, CaptureState, Event, Metrics, Model,
    PlanLabPhase, PlanLabState, OPERATION_KIND_LABELS,
};
use crate::explain_learning::InsightTone;
use rune::{col, icon, row, spacer, text, El, TextEdit, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, TextInput};
use rune_theme_opencode::icons;

/// Reusable application-log workflow adapter. The diagnostics owner mounts
/// `application_logs_host::view` and drains its effects alongside recorder work.
#[path = "application_logs.rs"]
pub mod application_logs;
#[path = "application_logs_host.rs"]
pub mod application_logs_host;

pub const CAPTURE_WARNING_TITLE: &str = "Capture can include sensitive SQL";
pub const CAPTURE_WARNING: &str = "Statements and bound parameter values remain in bounded memory only and are cleared with the session trace. Endpoints, credentials, and result rows are never captured.";
pub const REVEAL_WARNING_TITLE: &str = "Reveal parameter values?";
pub const REVEAL_WARNING: &str = "Parameter values may contain personal data, tokens, or credentials. They are not exported automatically and will be hidden again when capture is turned off or the trace is cleared.";
pub const RAW_SQL_WARNING_TITLE: &str = "Copy raw SQL?";
pub const RAW_SQL_WARNING: &str = "This copies the exact captured statement text. SQL may contain sensitive literals or identifiers. Continue only if it is safe to place this text on the clipboard.";
pub const CLEAR_WARNING_TITLE: &str = "Clear Diagnostics Trace?";
pub const CLEAR_WARNING: &str =
    "The in-memory timeline and its counters will be removed. Capture state is unchanged.";
#[derive(Clone, Copy, Default)]
pub struct Actions<H: 'static> {
    /// Confirmation-sensitive callbacks are intent requests. The host must
    /// show the corresponding Swift confirmation before performing any action.
    pub start_after_warning: Option<fn(&mut H)>,
    pub stop: Option<fn(&mut H)>,
    pub pause: Option<fn(&mut H)>,
    pub resume: Option<fn(&mut H)>,
    pub clear_after_confirmation: Option<fn(&mut H)>,
    pub reveal_after_confirmation: Option<fn(&mut H)>,
    pub hide: Option<fn(&mut H)>,
    pub copy_sql_after_confirmation: Option<fn(&mut H)>,
    pub select: Option<fn(&mut H, u64)>,
    /// Must return the same TextEdit passed as `search_editor` to `view`.
    pub search_edit: Option<fn(&mut H) -> &mut TextEdit>,
    /// Sync the edited text into the host's diagnostics filter.
    pub search_changed: Option<fn(&mut H, &mut Tx)>,
    pub toggle_failures: Option<fn(&mut H)>,
    pub toggle_slow: Option<fn(&mut H)>,
    pub reset_filters: Option<fn(&mut H)>,
    pub set_operation: Option<fn(&mut H, String)>,
    pub copy_parameters: Option<fn(&mut H, u64)>,
    pub plan_lab_explain: Option<fn(&mut H)>,
    pub plan_lab_analyze: Option<fn(&mut H)>,
    pub plan_lab_cancel: Option<fn(&mut H)>,
    pub plan_lab_toggle_raw: Option<fn(&mut H)>,
    pub plan_lab_copy_prompt: Option<fn(&mut H, &mut Tx)>,
}

/// Render the host's diagnostics snapshot and editor. Pass the same
/// `search_editor` that `Actions::search_edit` returns so Rune preserves input
/// identity and pointer focus and keyboard edits reach the host.
pub fn view<H: 'static>(
    model: &Model,
    search_editor: &TextEdit,
    k: &rune_kit::Kit,
    actions: Actions<H>,
    application_logs: El,
    plan_lab: &PlanLabState,
) -> El {
    let mut root = col().w_full().h_full().gap(0.0);
    let mut head = row()
        .w_full()
        .center_y()
        .flex_wrap()
        .gap(10.0)
        .padding(14.0);
    head = head.child(
        col()
            .grow(1.0)
            .min_w(260.0)
            .min_h(48.0)
            .gap(3.0)
            .child(
                text("Diagnostics")
                    .font(TextStyle::new(21.0, 650.0))
                    .color(k.c.text_base),
            )
            .child(
                text(
                    "Session-only query and performance trace · app logs use macOS Unified Logging",
                )
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
            ),
    );
    let (label, button, tint, capture_icon) = match model.state {
        CaptureState::Off => (
            "Capture Off",
            actions.start_after_warning,
            k.c.text_muted,
            &icons::WAVEFORM,
        ),
        CaptureState::Capturing => (
            "Capture On",
            actions.stop,
            k.c.warning.icon,
            &icons::STATUS_ACTIVE,
        ),
        CaptureState::Paused => (
            "Capture Paused",
            actions.stop,
            k.c.warning.fg,
            &icons::STATUS_ACTIVE,
        ),
    };
    let capture = Button::new(format!("Diagnostics ({label})"))
        .variant(ButtonVariant::Neutral)
        .help("Toggle session capture of SQL and bound parameters")
        .label_with(move |font, _ink| {
            row()
                .gap(6.0)
                .center_y()
                .child(icon(capture_icon, 14.0).color(tint))
                .child(text(label).font(font).color(tint))
        });
    head = head.child(if let Some(f) = button {
        capture.on_press(f).build(k)
    } else {
        capture.disabled(true).build(k)
    });
    if model.state != CaptureState::Off {
        let (label, action) = if model.state == CaptureState::Paused {
            ("Resume", actions.resume)
        } else {
            ("Pause", actions.pause)
        };
        let b = Button::new(label)
            .variant(ButtonVariant::Neutral)
            .help("Pause or resume recording database operations");
        head = head.child(if let Some(f) = action {
            b.on_press(f).build(k)
        } else {
            b.disabled(true).build(k)
        });
    }
    let clear = Button::new("Clear Trace").variant(ButtonVariant::Neutral);
    head = head.child(if let Some(f) = actions.clear_after_confirmation {
        clear.on_press(f).build(k)
    } else {
        clear.disabled(true).build(k)
    });
    let (label, action) = if model.reveal_parameters {
        ("Hide Parameter Values", actions.hide)
    } else {
        ("Reveal Parameter Values", actions.reveal_after_confirmation)
    };
    let b = Button::new(label).variant(ButtonVariant::Neutral);
    head = head.child(
        if let Some(f) = action.filter(|_| any_event_has_parameters(model)) {
            b.on_press(f).build(k)
        } else {
            b.disabled(true).build(k)
        },
    );
    head = head.child(application_logs);
    root = root.child(head).child(metric_strip(model, k));
    // Always mount the lab so an unavailable browse context is explained
    // instead of collapsing into a section with no geometry.
    root = root.child(plan_lab_view::<H>(plan_lab, k, &actions));
    if model.loading {
        root = root.child(
            text("Loading diagnostics…")
                .key("diagnostics-loading-status")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .padding(10.0),
        );
    }
    if let Some(error) = &model.error {
        let retry = Button::new("Retry")
            .variant(ButtonVariant::Neutral)
            .help("Reissue the capture command and retry the snapshot read");
        let retry = if let Some(f) = actions.start_after_warning {
            retry.on_press(f).build(k)
        } else {
            retry.disabled(true).build(k)
        };
        root = root.child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .padding(10.0)
                .fill(k.alpha(k.c.danger.fg, 0.12))
                .border(1.0, k.alpha(k.c.danger.fg, 0.35))
                .clip_rounded(6.0)
                .child(
                    text(error)
                        .key("diagnostics-error")
                        .color(k.c.danger.fg)
                        .wrap_anywhere()
                        .grow(1.0),
                )
                .child(retry.key("diagnostics-error-retry")),
        );
    }
    let selected = model
        .selected
        .and_then(|id| model.events.iter().find(|e| e.id == id));
    let mut split = row().w_full().grow(1.0).min_h(0.0).gap(0.0);
    let mut timeline = col()
        .w(440.0)
        .max_w(600.0)
        .min_w(300.0)
        .h_full()
        .gap(4.0)
        .padding(12.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });
    let mut filter_bar = row().w_full().flex_wrap().gap(6.0).center_y();
    let mut search = TextInput::new(search_editor)
        .placeholder("Search SQL or context")
        .label("Search diagnostics")
        .width(Some(240.0));
    if let Some(edit) = actions.search_edit {
        search = search.on_edit(edit);
    }
    if let Some(changed) = actions.search_changed {
        search = search.on_change(changed);
    }
    filter_bar = filter_bar.child(search.build(k).key("diagnostics-search"));
    for (label, callback, active) in [
        (
            "Failures",
            actions.toggle_failures,
            model.filter.failures_only,
        ),
        ("Slow ≥ 500 ms", actions.toggle_slow, model.filter.slow_only),
    ] {
        let label = if active {
            format!("✓ {label}")
        } else {
            label.into()
        };
        let b = Button::new(label.clone()).variant(ButtonVariant::Ghost);
        let b = if active {
            b.label_with(filter_pill_label(label, k.c.text_accent))
        } else {
            b
        };
        let built = if let Some(f) = callback {
            b.on_press(f).build(k)
        } else {
            b.disabled(true).build(k)
        };
        filter_bar = filter_bar.child(filter_pill(built, active, k));
    }
    let reset = Button::new("Reset filters").variant(ButtonVariant::Ghost);
    filter_bar = filter_bar.child(if let Some(f) = actions.reset_filters {
        reset.on_press(f).build(k)
    } else {
        reset.disabled(true).build(k)
    });
    timeline = timeline.child(filter_bar);
    let mut operation_filters = row().w_full().flex_wrap().gap(4.0);
    let all_active = model.filter.operation.is_none();
    let all_label = if all_active {
        "✓ All operations"
    } else {
        "All operations"
    };
    let all = Button::new(all_label.to_owned()).variant(ButtonVariant::Ghost);
    let all = if all_active {
        all.label_with(filter_pill_label(all_label.to_owned(), k.c.text_accent))
    } else {
        all
    };
    let all_built = if let Some(f) = actions.set_operation {
        all.on_press(move |s: &mut H| f(s, String::new())).build(k)
    } else {
        all.disabled(true).build(k)
    };
    operation_filters = operation_filters.child(filter_pill(all_built, all_active, k));
    for name in operation_filter_names(model) {
        let chosen = model.filter.operation.as_deref() == Some(name.as_str());
        let label = if chosen {
            format!("✓ {name}")
        } else {
            name.clone()
        };
        let b = Button::new(label.clone()).variant(ButtonVariant::Ghost);
        let b = if chosen {
            b.label_with(filter_pill_label(label, k.c.text_accent))
        } else {
            b
        };
        let built = if let Some(f) = actions.set_operation {
            b.on_press(move |s: &mut H| f(s, name.clone())).build(k)
        } else {
            b.disabled(true).build(k)
        };
        operation_filters = operation_filters.child(filter_pill(built, chosen, k));
    }
    timeline = timeline.child(operation_filters);
    let rows = model.filtered();
    let filter_active = !model.filter.text.trim().is_empty()
        || model.filter.operation.is_some()
        || model.filter.failures_only
        || model.filter.slow_only;
    if filter_active {
        timeline = timeline.child(
            text(format!(
                "showing {} of {} · filters active",
                rows.len(),
                model.events.len()
            ))
            .key("diagnostics-filter-summary")
            .font(k.ty.small)
            .color(k.c.text_muted),
        );
    }
    if model.loading {
        timeline = timeline.child(
            text("Loading operations…")
                .key("diagnostics-timeline-loading")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else if rows.is_empty() {
        timeline = timeline.child(empty_timeline_view(model, k, &actions));
    }
    let mut event_list = col()
        .w_full()
        .gap(4.0)
        .role("listbox")
        .label("Diagnostics event timeline")
        // One roving group: the timeline is one Tab stop, Up/Down walk events.
        .focus_group()
        .focus_follows();
    for event in rows.into_iter().rev().take(500) {
        let id = event.id;
        let duration_text = model.cached_duration(event);
        let context_text = model.cached_context(event);
        let sql_one_line = model.cached_sql_one_line(event);
        let triage = event_triage(event, model.filter.slow_threshold_us);
        let mut item = col()
            .w_full()
            .gap(3.0)
            .padding(8.0)
            .key(format!("diag-event-{id}"))
            .role("option")
            .label(format!("Event {id}: {} {}", event.operation, event.outcome))
            .focusable(true)
            .focus_selected(model.selected == Some(id))
            .focus_ring(2.0, -2.0, k.c.border_focus);
        if let Some(select) = actions.select {
            // Selection follows focus, so Up/Down both move and open the event.
            item = item.on_press(move |host: &mut H| select(host, id));
        }
        item = item.child(
            row()
                .w_full()
                .gap(8.0)
                .child(triage_badge(triage, k, format!("diag-event-{id}-triage")))
                .child(text(&event.operation).font(k.ty.body).color(k.c.text_base))
                .child(
                    text(duration_text.as_ref())
                        .font(k.ty.small)
                        .color(k.c.text_muted),
                )
                .child(spacer())
                .child(text(&event.outcome).font(k.ty.small).color(
                    if event.outcome == "Success" {
                        k.c.text_muted
                    } else {
                        k.c.danger.fg
                    },
                )),
        );
        item = item.child(
            text(context_text.as_ref())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );
        item = item.child(
            text(sql_one_line.as_ref())
                .font(TextStyle::new(11.0, 400.0))
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );
        let selector = if model.selected == Some(id) {
            row()
                .self_start()
                .gap(4.0)
                .padding(4.0)
                .radius(5.0)
                .fill(k.alpha(k.c.bg_accent, 0.15))
                .child(
                    text("✓ Selected event")
                        .font(k.ty.small)
                        .color(k.c.text_accent),
                )
        } else {
            let b = Button::new("Select event").variant(ButtonVariant::Ghost);
            if let Some(f) = actions.select {
                // Pointer-only: the event row itself is the keyboard stop.
                b.on_press(move |s: &mut H| f(s, id))
                    .build(k)
                    .self_start()
                    .focusable(false)
            } else {
                b.disabled(true).build(k).self_start().focusable(false)
            }
        };
        event_list = event_list.child(item.child(selector));
    }
    timeline = timeline.child(event_list);
    split = split.child(timeline);
    split = split.child(text("│").color(k.c.border_muted));
    let detail = if model.loading {
        col()
            .grow(1.0)
            .min_w(0.0)
            .w_full()
            .h_full()
            .gap(6.0)
            .padding(20.0)
            .child(
                text("Loading event detail…")
                    .key("diagnostics-detail-loading")
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            )
    } else if let Some(e) = selected {
        detail_view(model, e, k, actions)
            .role("region")
            .label(format!("Detail for event {}: {}", e.id, e.operation))
    } else {
        col().grow(1.0).min_w(0.0).w_full().h_full().center().gap(8.0).padding(22.0)
        .child(text("Select an operation").font(TextStyle::new(18.0,600.0)).color(k.c.text_base))
        .child(text("Choose a timeline entry to inspect SQL, parameters, total duration, cache, and errors.").font(k.ty.small).color(k.c.text_muted).wrap_anywhere())
    };
    split = split.child(detail);
    root.child(split)
}

fn empty_timeline_view<H: 'static>(model: &Model, k: &rune_kit::Kit, actions: &Actions<H>) -> El {
    let (title, icon_tint) = if model.error.is_some() {
        ("No operations available", k.c.danger.fg)
    } else if !model.events.is_empty() {
        ("No matching operations", k.c.text_accent)
    } else {
        match model.state {
            CaptureState::Off => ("Your timeline is ready", k.c.text_accent),
            CaptureState::Capturing => ("Waiting for the next operation", k.c.text_accent),
            CaptureState::Paused => ("Capture is paused", k.c.warning.fg),
        }
    };
    let mut card = col()
        .key("diagnostics-empty-state")
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(8.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .role("status")
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(icon(&icons::WAVEFORM, 16.0).color(icon_tint))
                .child(
                    text(title)
                        .font(TextStyle::new(14.0, 650.0))
                        .color(k.c.text_base),
                ),
        )
        .child(
            text(empty_timeline_message(model))
                .key("diagnostics-empty-message")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );

    let action = if model.error.is_some() {
        None
    } else if !model.events.is_empty() {
        actions.reset_filters.map(|f| ("Clear filters", f))
    } else {
        match model.state {
            CaptureState::Off => actions.start_after_warning.map(|f| ("Start capture", f)),
            CaptureState::Paused => actions.resume.map(|f| ("Resume capture", f)),
            CaptureState::Capturing => None,
        }
    };
    if let Some((label, callback)) = action {
        card = card.child(
            Button::new(label)
                .variant(ButtonVariant::Neutral)
                .on_press(callback)
                .build(k)
                .key("diagnostics-empty-action")
                .self_start(),
        );
    }
    card
}

fn event_triage(event: &Event, slow_threshold_us: u64) -> Option<(&'static str, bool)> {
    if event.outcome.eq_ignore_ascii_case("cancelled")
        || event.outcome.eq_ignore_ascii_case("canceled")
    {
        Some(("Cancelled", false))
    } else if event.error.is_some() || !event.outcome.eq_ignore_ascii_case("success") {
        Some(("Error", false))
    } else if event.duration_us >= slow_threshold_us {
        Some(("Slow", true))
    } else {
        None
    }
}

fn triage_badge(triage: Option<(&'static str, bool)>, k: &rune_kit::Kit, key: String) -> El {
    let Some((label, is_slow)) = triage else {
        return text("");
    };
    let tint = if is_slow {
        k.c.warning.fg
    } else if label == "Cancelled" {
        k.c.warning.fg
    } else {
        k.c.danger.fg
    };
    text(label)
        .key(key)
        .font(k.ty.small)
        .color(tint)
        .padding(3.0)
        .radius(4.0)
        .fill(k.alpha(tint, 0.14))
}

/// The full fixed operation-kind set in a stable order, plus the active filter
/// when it is outside that set so it can always be seen and deselected. Bounded
/// by the fixed-kind count plus at most one active filter.
fn operation_filter_names(model: &Model) -> Vec<String> {
    let mut names: Vec<String> = OPERATION_KIND_LABELS
        .iter()
        .map(|s| s.to_string())
        .collect();
    if let Some(selected) = model.filter.operation.as_ref() {
        if !names.iter().any(|n| n == selected) {
            names.push(selected.clone());
        }
    }
    names
}

fn any_event_has_parameters(model: &Model) -> bool {
    model.events.iter().any(|e| !e.parameters.is_empty())
}

/// Ghost buttons paint a transparent surface, so a tinted wrapper gives an
/// active filter a filled pill without changing its hit target or label.
fn filter_pill(e: El, active: bool, k: &rune_kit::Kit) -> El {
    if active {
        col()
            .fill(k.alpha(k.c.bg_accent, 0.15))
            .clip_rounded(6.0)
            .child(e)
    } else {
        e
    }
}

fn filter_pill_label(label: String, ink: rune::Color) -> impl FnOnce(TextStyle, rune::Color) -> El {
    move |font, _| text(label).font(font).color(ink).key("label")
}

fn metric_strip(m: &Model, k: &rune_kit::Kit) -> El {
    let x = &m.metrics;
    let mix = operation_mix(m, x);
    let cards = [
        (
            "Retained events",
            format!("{}", x.event_count),
            format!("{} lifetime SQL statements", x.statements),
        ),
        (
            "Total latency p50 / p95",
            format!("{} / {}", opt_duration(x.p50_us), opt_duration(x.p95_us)),
            format!("max {}", opt_duration(x.max_us)),
        ),
        (
            "Rows / columns",
            format!("{} / {}", x.rows, x.columns),
            format!("{} total", x.bytes.map(bytes).unwrap_or_else(|| "—".into())),
        ),
        (
            "Outcomes",
            if x.successes == 1 {
                "1 success".into()
            } else {
                format!("{} successes", x.successes)
            },
            outcomes_detail(x),
        ),
        (
            "Operation mix",
            if mix.len() == 1 {
                "1 kind".into()
            } else if mix.is_empty() {
                "no mix data".into()
            } else {
                format!("{} kinds", mix.len())
            },
            {
                let visible = mix
                    .iter()
                    .take(3)
                    .map(|(name, count)| format!("{name} {count}"))
                    .collect::<Vec<_>>()
                    .join(" · ");
                let remaining = mix.len().saturating_sub(3);
                if remaining > 0 {
                    format!("{visible} · +{remaining} more")
                } else {
                    visible
                }
            },
        ),
        (
            "Cache",
            format!("{} hits · {} misses", x.cache_hits, x.cache_misses),
            cache_detail(x),
        ),
        (
            "Explorer pool",
            if x.explorer_reused + x.explorer_new == 0 {
                "—".into()
            } else {
                format!("{} reused", x.explorer_reused)
            },
            if x.explorer_reused + x.explorer_new == 0 {
                "reuse telemetry unavailable".into()
            } else {
                format!("{} acquisition signals", x.explorer_reused + x.explorer_new)
            },
        ),
        (
            "Health",
            format!("{} failures", x.errors),
            format!("{} dropped events", x.dropped),
        ),
    ];
    let status_tint = if x.errors > 0 {
        k.c.danger.fg
    } else {
        k.c.success.fg
    };
    let mut strip = row()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .scroll_x()
        .scroll_edge_fade(12.0);
    for (title, value, sub) in cards {
        let (value_color, sub_color) = match title {
            "Health" => (status_tint, k.c.text_muted),
            "Outcomes" => (k.c.text_base, status_tint),
            _ => (k.c.text_base, k.c.text_muted),
        };
        let help = match title {
            "Total latency p50 / p95" => Some(
                "p50: half of operations took no longer than this. p95: 19 in 20 took no longer than this.",
            ),
            "Cache" => Some("a miss means data was fetched from MySQL"),
            "Health" => Some("dropped = the bounded trace reached its limit"),
            _ => None,
        };
        let card = col()
            .min_w(150.0)
            .gap(3.0)
            .padding(9.0)
            .border(1.0, k.c.border_muted)
            .clip_rounded(6.0)
            .child(text(title).font(k.ty.small).color(k.c.text_muted))
            .child(text(value).font(k.ty.body).color(value_color))
            .child(text(sub).font(k.ty.small).color(sub_color).wrap_anywhere());
        strip = strip.child(if let Some(help) = help {
            card.help(help)
        } else {
            card
        });
    }
    strip
}

/// Imported snapshots carry operation counts, but a freshly built model can
/// hold one retained event with empty metrics. Derive the mix from the bounded
/// timeline in that case instead of rendering a meaningless dash.
fn operation_mix(model: &Model, metrics: &Metrics) -> Vec<(String, u64)> {
    if !metrics.operation_counts.is_empty() {
        return metrics.operation_counts.clone();
    }
    let mut counts: Vec<(String, u64)> = Vec::new();
    for event in &model.events {
        match counts.iter_mut().find(|(name, _)| name == &event.operation) {
            Some((_, count)) => *count += 1,
            None => counts.push((event.operation.clone(), 1)),
        }
    }
    counts
}

fn plan_button<H: 'static>(
    button: Button,
    callback: Option<fn(&mut H)>,
    enabled: bool,
    k: &rune_kit::Kit,
    key: &'static str,
) -> El {
    let active = enabled && callback.is_some();
    let button = button.disabled(!active);
    let button = if active {
        button.on_press(callback.expect("checked above"))
    } else {
        button
    };
    button.build(k).key(key)
}

/// Query plan lab for the current browse context. All plan text is precomputed
/// by the host; this function only lays out bounded, immutable presentation
/// data and wires explicit intent callbacks.
fn plan_lab_view<H: 'static>(lab: &PlanLabState, k: &rune_kit::Kit, a: &Actions<H>) -> El {
    let t = &k.c;
    let has_context = lab.context.is_some();
    let actions_enabled = has_context && !lab.cancel_pending;

    let mut section = col()
        .key("plan-lab-section")
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .radius(9.0)
        .fill(t.layer_01)
        .border(1.0, t.border_muted);

    let mut title = row().w_full().center_y().gap(8.0).child(
        text("Query plan lab")
            .font(TextStyle::new(15.0, 650.0))
            .color(t.text_base),
    );
    if let Some(context) = lab.context.as_ref() {
        if !context.database.is_empty() || !context.table.is_empty() {
            title = title.child(
                text(format!("{} · {}", context.database, context.table))
                    .font(k.ty.small)
                    .color(t.text_muted),
            );
        }
    }
    section = section.child(title);

    if !has_context {
        return col()
            .key("plan-lab-section")
            .w_full()
            .gap(6.0)
            .py(7.0)
            .px(12.0)
            .radius(9.0)
            .fill(t.layer_01)
            .border(1.0, t.border_muted)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(
                        text("Query plan lab")
                            .font(TextStyle::new(14.0, 650.0))
                            .color(t.text_base),
                    )
                    .child(
                        text("Load a table page to enable Explain")
                            .key("plan-lab-no-context")
                            .font(k.ty.small)
                            .color(t.text_muted),
                    ),
            );
    }

    section = section.child(
        col()
            .w_full()
            .gap(2.0)
            .child(
                text("EXPLAIN uses stored statistics, which can be stale. ANALYZE runs the SELECT, so it costs real time.")
                    .font(k.ty.small)
                    .color(t.text_muted)
                    .wrap_anywhere(),
            )
            .child(
                text("It compares the optimizer's guess with the rows the plan actually produced. With LIMIT, a gap can simply mean execution stopped early.")
                    .font(k.ty.small)
                    .color(t.text_muted)
                    .wrap_anywhere(),
            ),
    );

    let mut buttons = row().w_full().flex_wrap().center_y().gap(8.0);
    buttons = buttons.child(plan_button(
        Button::new("Explain")
            .variant(ButtonVariant::Neutral)
            .help("Estimate the plan for this table's current view without running it"),
        a.plan_lab_explain,
        actions_enabled,
        k,
        "plan-lab-explain",
    ));
    buttons = buttons.child(plan_button(
        Button::new("Explain analyze (runs the SELECT)")
            .variant(ButtonVariant::Neutral)
            .help("Execute the SELECT and compare estimates with actual rows"),
        a.plan_lab_analyze,
        actions_enabled,
        k,
        "plan-lab-analyze",
    ));
    if lab.phase == PlanLabPhase::Running || lab.cancel_pending {
        let (status, key) = if lab.cancel_pending {
            (
                "Stopping — the SELECT may still be running until the worker returns.",
                "plan-lab-stopping",
            )
        } else if lab.running_analyze {
            (
                "EXPLAIN ANALYZE is executing the SELECT…",
                "plan-lab-running",
            )
        } else {
            ("Building query plan…", "plan-lab-running")
        };
        section = section.child(
            text(status)
                .key(key)
                .font(TextStyle::new(12.0, 600.0))
                .color(t.warning.fg)
                .wrap_anywhere(),
        );
        buttons = buttons.child(plan_button(
            Button::new("Cancel").variant(ButtonVariant::Neutral),
            a.plan_lab_cancel,
            lab.phase == PlanLabPhase::Running,
            k,
            "plan-lab-cancel",
        ));
    }
    section = section.child(buttons);

    if let Some(error) = &lab.error {
        section = section.child(
            text(error)
                .key("plan-lab-error")
                .color(t.danger.fg)
                .wrap_anywhere(),
        );
    }

    if let Some(result) = &lab.result {
        // The result is the only part that can grow without bound: keep it in
        // its own scroll viewport so the timeline and detail below stay on
        // screen even with several insights and the raw plan expanded.
        let mut body = col()
            .key("plan-lab-result")
            .w_full()
            .gap(10.0)
            .max_h(240.0)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            });
        body = body
            .child(
                text(&result.summary.headline)
                    .key("plan-lab-summary")
                    .font(TextStyle::new(13.0, 600.0))
                    .color(t.text_base)
                    .wrap_anywhere(),
            )
            .child(
                text(result.summary.evidence.note())
                    .key("plan-lab-evidence")
                    .font(k.ty.small)
                    .color(t.text_muted)
                    .wrap_anywhere(),
            );
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .items_start()
                .child(text("SQL").font(k.ty.small).color(t.text_faint))
                .child(
                    text(&result.sql)
                        .key("plan-lab-sql")
                        .font(k.ty.small)
                        .color(t.text_muted)
                        .wrap_anywhere(),
                ),
        );
        if let Some(gap) = result.summary.estimate_vs_actual.as_deref() {
            body = body.child(
                text(gap)
                    .key("plan-lab-estimate-gap")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.warning.fg)
                    .wrap_anywhere(),
            );
        }
        if result.plan_truncated {
            body = body.child(
                text("The engine truncated the plan; details may be incomplete.")
                    .font(k.ty.small)
                    .color(t.warning.fg),
            );
        }
        for (index, insight) in result.insights.iter().enumerate() {
            let (label, tint) = match insight.tone {
                InsightTone::Good => ("good", t.success.fg),
                InsightTone::Info => ("info", t.text_accent),
                InsightTone::Warn => ("warn", t.warning.fg),
                InsightTone::Bad => ("bad", t.danger.fg),
            };
            let guidance = match insight.diagnostic.as_deref() {
                Some(check) => check.to_owned(),
                None => format!("Try: {}", insight.next_step),
            };
            body = body.child(
                col()
                    .key(format!("plan-lab-insight-{index}"))
                    .w_full()
                    .gap(3.0)
                    .padding(8.0)
                    .radius(6.0)
                    .fill(t.layer_02)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(6.0)
                            .child(
                                text(label.to_uppercase())
                                    .font(TextStyle::new(10.0, 650.0))
                                    .color(tint),
                            )
                            .child(
                                text(&insight.title)
                                    .font(TextStyle::new(12.0, 600.0))
                                    .color(t.text_base),
                            ),
                    )
                    .child(
                        text(&insight.meaning)
                            .font(k.ty.small)
                            .color(t.text_muted)
                            .wrap_anywhere(),
                    )
                    .child(
                        text(guidance)
                            .font(k.ty.small)
                            .color(t.text_accent)
                            .wrap_anywhere(),
                    ),
            );
        }
        if !result.glossary.is_empty() {
            let mut glossary = col().key("plan-lab-glossary").w_full().gap(4.0).child(
                text("Signals in this plan")
                    .font(k.ty.body)
                    .color(t.text_base),
            );
            for (term, definition) in &result.glossary {
                glossary = glossary.child(
                    text(format!("{term}: {definition}"))
                        .font(k.ty.small)
                        .color(t.text_muted)
                        .wrap_anywhere(),
                );
            }
            body = body.child(glossary);
        }
        let mut footer = row().gap(8.0).flex_wrap().center_y();
        if result.raw.is_some() {
            let (label, help) = if lab.raw_expanded {
                ("Hide plan JSON", "Collapse the parsed plan data")
            } else {
                (
                    "View plan JSON",
                    "Show a bounded JSON projection of the parsed plan",
                )
            };
            let toggle = Button::new(label).variant(ButtonVariant::Ghost).help(help);
            footer = footer.child(if let Some(f) = a.plan_lab_toggle_raw {
                toggle.on_press(f).build(k).key("plan-lab-raw-toggle")
            } else {
                toggle.disabled(true).build(k).key("plan-lab-raw-toggle")
            });
        }
        let copy = Button::new("Copy prompt for AI")
            .variant(ButtonVariant::Neutral)
            .help("Copy the redacted SQL and parsed plan evidence for review");
        footer = footer.child(if let Some(f) = a.plan_lab_copy_prompt {
            copy.on_press_tx(f).build(k).key("plan-lab-copy-prompt")
        } else {
            copy.disabled(true).build(k).key("plan-lab-copy-prompt")
        });
        body = body.child(footer);
        if let Some(raw) = &result.raw {
            if lab.raw_expanded {
                body = body.child(
                    col()
                        .key("plan-lab-raw")
                        .w_full()
                        .max_h(220.0)
                        .padding(10.0)
                        .scroll(rune::ScrollSpec {
                            stick_bottom: false,
                        })
                        .border(1.0, t.border_muted)
                        .radius(6.0)
                        .fill(t.layer_02)
                        .child(
                            text(raw)
                                .font(TextStyle::new(11.0, 400.0))
                                .color(t.text_muted)
                                .wrap_anywhere(),
                        ),
                );
            }
        }
        section = section.child(body);
    } else if lab.phase != PlanLabPhase::Running && !lab.cancel_pending {
        section = section.child(
            text("Run Explain or Explain analyze to see the plan for this table's current view.")
                .key("plan-lab-empty")
                .font(k.ty.small)
                .color(t.text_muted)
                .wrap_anywhere(),
        );
    }
    section
}

fn detail_view<H: 'static>(m: &Model, e: &Event, k: &rune_kit::Kit, a: Actions<H>) -> El {
    let mut d = col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .gap(16.0)
        .padding(20.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });
    d = d.child(
        col()
            .key("diagnostics-detail-header")
            .w_full()
            .gap(6.0)
            .py(6.0)
            .sticky_top(0.0)
            .fill(k.c.layer_01)
            .stuck_shadow(rune::Shadow {
                y: 0.5,
                color: k.c.border_muted,
                ..Default::default()
            })
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(text(&e.operation).font(k.ty.small).color(k.c.text_base))
                    .child(triage_badge(
                        event_triage(e, m.filter.slow_threshold_us),
                        k,
                        "diagnostics-detail-triage".into(),
                    ))
                    .child(spacer())
                    .child(
                        text("Scroll for more")
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                    ),
            )
            .child(row().w_full().h(1.0).fill(k.c.border_muted)),
    );
    d = d.child(
        row()
            .w_full()
            .gap(8.0)
            .child(
                col()
                    .grow(1.0)
                    .gap(3.0)
                    .child(
                        text(&e.operation)
                            .font(TextStyle::new(18.0, 600.0))
                            .color(k.c.text_base),
                    )
                    .child(text(context(e)).font(k.ty.body).color(k.c.text_muted)),
            )
            .child(
                text(format_event_time(e.timestamp_ms))
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            ),
    );
    d = d.child(
        col()
            .gap(6.0)
            .child(
                text(format!(
                    "Outcome    {}      Total duration    {}",
                    e.outcome,
                    duration(e.duration_us)
                ))
                .font(k.ty.body)
                .color(k.c.text_base),
            )
            .child(
                text(format!(
                    "Rows    {}      Columns    {}      Bytes    {}",
                    opt_count(e.rows),
                    opt_count(e.columns),
                    e.bytes.map(bytes).unwrap_or_else(|| "—".into())
                ))
                .font(k.ty.body)
                .color(k.c.text_muted),
            ),
    );
    d = d.child(section("What this event means", &explanation(e), k));
    d = d.child(section(
        if is_engine_signal(e) {
            "Engine signal"
        } else {
            "SQL statement · captured as-is"
        },
        &e.sql,
        k,
    ));
    if !is_engine_signal(e) {
        let copy = Button::new("Copy Raw SQL…").variant(ButtonVariant::Neutral);
        d = d.child(if let Some(f) = a.copy_sql_after_confirmation {
            copy.on_press(f).build(k).self_start()
        } else {
            copy.disabled(true).build(k).self_start()
        });
    }
    let mut parameter_value = row().w_full().gap(10.0).center_y().child(
        text(m.parameter_text(e))
            .font(TextStyle::new(12.0, 400.0))
            .color(k.c.text_muted)
            .wrap_anywhere()
            .grow(1.0)
            .min_w(0.0),
    );
    if !e.parameters.is_empty() && !m.reveal_parameters {
        let reveal = Button::new("Reveal…").variant(ButtonVariant::Neutral);
        parameter_value = parameter_value.child(if let Some(f) = a.reveal_after_confirmation {
            reveal.on_press(f).build(k)
        } else {
            reveal.disabled(true).build(k)
        });
    }
    d = d.child(
        col()
            .w_full()
            .gap(7.0)
            .child(text("Parameters").font(k.ty.body).color(k.c.text_base))
            .child(parameter_value),
    );
    let copy_parameters = Button::new("Copy Parameters").variant(ButtonVariant::Neutral);
    d = d.child(if let Some(f) = a.copy_parameters {
        let id = e.id;
        copy_parameters
            .on_press(move |s: &mut H| f(s, id))
            .build(k)
            .self_start()
    } else {
        copy_parameters.disabled(true).build(k).self_start()
    });
    let ai_prompt = event_ai_prompt(e);
    d = d.child(
        Button::new("Copy prompt for AI")
            .variant(ButtonVariant::Neutral)
            .help("Copy a redacted prompt with this event's context, outcome, and SQL")
            .on_press_tx(move |_: &mut H, tx: &mut Tx| tx.copy(ai_prompt.clone()))
            .build(k)
            .self_start()
            .key("diagnostics-event-ai-prompt"),
    );
    d = d.child(section(
        "Cache and explorer pool",
        &cache_explorer_text(e),
        k,
    ));
    if let Some(err) = &e.error {
        d = d.child(section(
            "Error",
            &format!("Stable error category: {err}"),
            k,
        ));
    }
    k.scroll_bar(d)
}
fn section(title: &str, value: &str, k: &rune_kit::Kit) -> El {
    col()
        .w_full()
        .gap(7.0)
        .child(text(title).font(k.ty.body).color(k.c.text_base))
        .child(
            text(value)
                .font(TextStyle::new(12.0, 400.0))
                .color(k.c.text_muted)
                .wrap_anywhere(),
        )
}
fn context(e: &Event) -> String {
    crate::diagnostics::context_text(e)
}
fn is_engine_signal(e: &Event) -> bool {
    e.sql.starts_with("(engine signal")
}

fn event_ai_prompt(e: &Event) -> String {
    let mut details = vec![
        ("operation", e.operation.clone()),
        ("context", context(e)),
        ("outcome", e.outcome.clone()),
        ("duration", duration(e.duration_us)),
        (
            "rows / columns / bytes",
            format!(
                "{} / {} / {}",
                opt_count(e.rows),
                opt_count(e.columns),
                e.bytes.map(bytes).unwrap_or_else(|| "—".into()),
            ),
        ),
        ("meaning", explanation(e)),
        ("cache and pool", cache_explorer_text(e)),
        (
            "parameters",
            if e.parameters.is_empty() {
                "(none)".to_owned()
            } else {
                format!("{} bound parameter(s), values masked", e.parameters.len())
            },
        ),
    ];
    if let Some(err) = &e.error {
        details.push(("error category", err.clone()));
    }
    build_prompt(&PromptContext {
        title: "Diagnostics event review",
        sql: Some(&e.sql),
        mode: None,
        details,
        raw: None,
        ask: "Explain what happened here in beginner terms, whether this outcome looks expected, and 2-3 concrete checks I should run next. Do not invent schema details.",
    })
}

fn explanation(e: &Event) -> String {
    let text = match e.operation.as_str() {
        "table_page_cache" => "Rust served this table page from its retained browse-session cache. The UI asked for the page, but no SQL statement was sent to MySQL. A hit means faster navigation back to recently viewed data.",
        "schema_cache" | "table_catalog_cache" | "database_catalog_cache" => "Rust resolved schema or catalog data from a bounded cache instead of fetching it again. The UI requested metadata; MySQL is involved only on a cache miss or explicit refresh.",
        "explorer_pool_acquire" => "The Swift UI requested database work and Rust acquired or reused its per-profile explorer object. This describes engine-level reuse; it does not prove whether the MySQL driver reused a physical network connection.",
        "fetch table page" => "Rust built and executed the paginated SELECT shown below, then decoded a bounded result page for the UI. UI → Rust → MySQL are all involved; filters, limit, and offset appear as ordered bound values.",
        "prepare query" => "Rust asked MySQL to prepare and validate the statement before execution. This can expose invalid SQL early and lets the driver reuse its prepared-statement machinery.",
        "run query" => "Rust sent this user-entered statement to MySQL and decoded its bounded result for the UI. The duration shown is end-to-end connector time, not server execution time alone.",
        "list databases" | "resolve database" | "list tables" => "Rust queried MySQL's information_schema to resolve navigation data for the UI. The SQL template and its ordered bound values are shown below.",
        "describe table" | "describe table indexes" | "describe table statistics" | "describe primary key" | "show create table" => "Rust queried MySQL metadata needed to describe this table, its keys, or storage details. The UI uses this information for columns, browsing, and safe row actions.",
        "read table cell" => "Rust executed a primary-key-bounded SELECT to load one complete cell value for the detail panel. The ordered values identify the selected row without interpolating them into SQL.",
        "update table cell" => "Rust executed a primary-key-bounded UPDATE after client policy checks. The first bound value is the new cell value; the remaining values identify the target row.",
        "select database" => "Rust selected the active MySQL database on a connection before preparing or running the requested statement. This is connector setup work, not a result-producing query.",
        "test connection" => "Rust sent a minimal SELECT 1 through the MySQL driver to verify that the profile can connect and execute a statement.",
        _ => {
            if is_engine_signal(e) {
                "This is an internal Rust engine signal recorded while serving a UI request. It describes cache, lifecycle, or coordination work and does not necessarily represent a SQL statement sent to MySQL."
            } else {
                "The UI requested database work, Rust executed this bounded SQL operation through the MySQL driver, and returned typed data or an error. SQL and ordered bound values below show exactly what the client supplied."
            }
        }
    };
    text.to_string()
}
fn duration(us: u64) -> String {
    crate::diagnostics::duration_text(us)
}
fn opt_duration(v: Option<u64>) -> String {
    v.map(duration).unwrap_or_else(|| "—".into())
}
fn opt_count(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "—".into())
}
fn bytes(v: u64) -> String {
    if v < 1000 {
        format!("{v} bytes")
    } else if v < 1_000_000 {
        format!("{:.1} kB", v as f64 / 1000.0)
    } else {
        format!("{:.1} MB", v as f64 / 1_000_000.0)
    }
}

fn empty_timeline_message(model: &Model) -> &'static str {
    if model.loading {
        "Loading operations…"
    } else if model.error.is_some() {
        "No operations available. See the error above."
    } else if !model.events.is_empty() {
        "No matching operations. Clear a filter or search phrase."
    } else {
        match model.state {
            CaptureState::Off => "Start capture, then use the database workspace.",
            CaptureState::Capturing => {
                "Capture is on. Use the database workspace to record operations."
            }
            CaptureState::Paused => {
                "Capture is paused. Resume capture, then use the database workspace."
            }
        }
    }
}

// Timestamp's UTC representation is deterministic and does not load a local time zone.
fn format_event_time(timestamp_ms: u64) -> String {
    i64::try_from(timestamp_ms)
        .ok()
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
        .map(|time| time.to_string().replace('T', " ").replace('Z', " UTC"))
        .unwrap_or_else(|| format!("{timestamp_ms} ms since epoch"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{build_plan_lab_result, PlanLabContext, PlanLabPhase};

    fn lab_with_context(result: bool) -> PlanLabState {
        use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
        let mut lab = PlanLabState::default();
        lab.context = Some(PlanLabContext {
            database: "tenant".into(),
            table: "orders".into(),
            ..Default::default()
        });
        if result {
            let plan = ExplainPlan {
                root: Some(ExplainPlanNode {
                    id: 1,
                    operation: "TABLE".into(),
                    detail: Some("orders · ALL · NULL · Using filesort".into()),
                    ..Default::default()
                }),
                node_count: 1,
                truncated: false,
                analyze: false,
            };
            lab.result = Some(build_plan_lab_result(
                &plan,
                "SELECT * FROM orders".into(),
                false,
                "tenant".into(),
                "orders".into(),
                "MySql".into(),
            ));
            lab.phase = PlanLabPhase::Done;
        }
        lab
    }

    fn render_lab(lab: &PlanLabState, cx: &mut rune::Cx<PlanLabState>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        plan_lab_view::<PlanLabState>(lab, &kit, &Actions::<PlanLabState>::default())
    }

    #[test]
    fn plan_lab_view_renders_bounded_result_keys() {
        use rune::{Env, Runtime};
        let mut rt = Runtime::new(
            lab_with_context(true),
            render_lab,
            (900.0, 700.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        for key in [
            "plan-lab-section",
            "plan-lab-explain",
            "plan-lab-analyze",
            "plan-lab-summary",
            "plan-lab-insight-0",
            "plan-lab-glossary",
            "plan-lab-raw-toggle",
            "plan-lab-copy-prompt",
        ] {
            assert!(keys.iter().any(|k| k == key), "missing key {key}");
        }
        assert!(!keys.iter().any(|k| k == "plan-lab-raw"));
    }

    #[test]
    fn plan_lab_view_shows_empty_state_and_running_label() {
        use rune::{Env, Runtime};
        let mut empty = Runtime::new(
            lab_with_context(false),
            render_lab,
            (900.0, 400.0),
            Env::new(true, 1.0),
        );
        empty.frame(0.0);
        assert!(empty
            .elements()
            .into_iter()
            .any(|e| e.key.as_deref() == Some("plan-lab-empty")));

        let mut running_state = lab_with_context(false);
        running_state.phase = PlanLabPhase::Running;
        running_state.running_analyze = true;
        let mut running = Runtime::new(
            running_state,
            render_lab,
            (900.0, 400.0),
            Env::new(true, 1.0),
        );
        running.frame(0.0);
        let elements = running.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("plan-lab-running")));
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref() == Some("EXPLAIN ANALYZE is executing the SELECT…")));
    }

    fn noop_explain(_: &mut PlanLabState) {}
    fn noop_analyze(_: &mut PlanLabState) {}
    fn noop_cancel(_: &mut PlanLabState) {}

    fn render_enabled_lab(lab: &PlanLabState, cx: &mut rune::Cx<PlanLabState>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        let actions = Actions::<PlanLabState> {
            plan_lab_explain: Some(noop_explain),
            plan_lab_analyze: Some(noop_analyze),
            plan_lab_cancel: Some(noop_cancel),
            ..Default::default()
        };
        plan_lab_view::<PlanLabState>(lab, &kit, &actions)
    }

    #[test]
    fn plan_lab_cancel_pending_disables_actions_and_reports_stopping() {
        use rune::{Env, Runtime};
        let mut lab = lab_with_context(false);
        lab.phase = PlanLabPhase::Running;
        lab.running_analyze = true;
        lab.cancel();
        assert!(lab.cancel_pending);

        let mut rt = Runtime::new(lab, render_enabled_lab, (900.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let stopping = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("plan-lab-stopping"))
            .expect("honest stopping status");
        assert_eq!(
            stopping.text.as_deref(),
            Some("Stopping — the SELECT may still be running until the worker returns.")
        );
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("plan-lab-running")));
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("plan-lab-empty")));

        let focusable = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .focusable
        };
        assert!(
            !focusable("plan-lab-explain"),
            "Explain must stay disabled while the worker is stopping"
        );
        assert!(
            !focusable("plan-lab-analyze"),
            "Analyze must stay disabled while the worker is stopping"
        );
        assert!(
            !focusable("plan-lab-cancel"),
            "Cancel was already requested"
        );
    }

    #[test]
    fn plan_lab_no_context_mounts_compact_reason_without_actions() {
        use rune::{Env, Runtime};
        let mut rt = Runtime::new(
            PlanLabState::default(),
            render_enabled_lab,
            (900.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("plan-lab-section")));
        let reason = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("plan-lab-no-context"))
            .expect("no-context reason");
        assert_eq!(
            reason.text.as_deref(),
            Some("Load a table page to enable Explain")
        );
        for key in ["plan-lab-explain", "plan-lab-analyze"] {
            assert!(
                !elements.iter().any(|e| e.key.as_deref() == Some(key)),
                "{key} must not be mounted without a context"
            );
        }
    }

    #[test]
    fn narrow_metric_strip_wheel_reveals_final_metric() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            metric_strip(
                model,
                &crate::settings_view::appearance::base_kit_for_cx(cx),
            )
        }
        let mut rt = Runtime::new(
            Model::default(),
            render,
            (900.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let rect = |rt: &Runtime<Model>| {
            rt.elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some("Operation mix"))
                .expect("final metric")
                .rect
        };
        let before = rect(&rt);
        rt.wheel_xy(800.0, 50.0, -1000.0, 0.0);
        for frame in 1..12 {
            rt.frame(frame as f64 / 60.0);
        }
        let after = rect(&rt);
        assert!(
            after[0] < before[0],
            "metric strip did not move: {before:?} / {after:?}"
        );
        assert!(
            after[0] >= 0.0 && after[0] + after[2] <= 900.0,
            "final metric not fully visible: {after:?}"
        );
    }

    #[test]
    fn health_and_outcomes_cards_signal_error_status() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            metric_strip(
                model,
                &crate::settings_view::appearance::base_kit_for_cx(cx),
            )
        }
        let kit = rune_theme_opencode::kit(false);
        let color_of = |rt: &Runtime<Model>, label: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing metric label {label}"))
                .text_color
                .expect("metric label has a color")
        };
        let mut healthy = Model::default();
        healthy.metrics.errors = 0;
        let mut rt = Runtime::new(healthy, render, (1280.0, 100.0), Env::new(false, 1.0));
        rt.frame(0.0);
        assert_eq!(color_of(&rt, "0 failures"), kit.c.success.fg);
        assert_eq!(color_of(&rt, "0 failed · 0 timed out"), kit.c.success.fg);

        let mut failing = Model::default();
        failing.metrics.errors = 3;
        let mut rt = Runtime::new(failing, render, (1280.0, 100.0), Env::new(false, 1.0));
        rt.frame(0.0);
        assert_eq!(color_of(&rt, "3 failures"), kit.c.danger.fg);
        assert_eq!(color_of(&rt, "3 failed · 0 timed out"), kit.c.danger.fg);
    }

    #[test]
    fn outcomes_and_cache_cards_show_cancellations_and_cache_bytes() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            metric_strip(
                model,
                &crate::settings_view::appearance::base_kit_for_cx(cx),
            )
        }
        let mut model = Model::default();
        model.metrics.errors = 2;
        model.metrics.timeouts = 1;
        model.metrics.cancellations = 3;
        model.metrics.cache_hits = 4;
        model.metrics.cache_misses = 5;
        model.metrics.cache_evictions = 6;
        model.metrics.cache_bytes = Some(864);
        let mut rt = Runtime::new(model, render, (1280.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts
            .iter()
            .any(|t| t == "2 failed · 1 timed out · 3 cancelled"));
        assert!(texts.iter().any(|t| t == "864 bytes · 6 evictions"));
        assert!(!texts.iter().any(|t| t == "2 failed · 1 timed out"));
    }

    #[test]
    fn empty_timeline_instructions_follow_capture_and_loading_state() {
        let mut model = Model::default();
        assert!(empty_timeline_message(&model).starts_with("Start capture"));
        model.state = CaptureState::Capturing;
        assert!(empty_timeline_message(&model).starts_with("Capture is on"));
        model.state = CaptureState::Paused;
        assert!(empty_timeline_message(&model).starts_with("Capture is paused"));
        model.events.push(Event {
            id: 1,
            timestamp_ms: 0,
            operation: "query".into(),
            database: None,
            table: None,
            sql: String::new(),
            parameters: vec![],
            outcome: "ok".into(),
            duration_us: 0,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        });
        assert!(empty_timeline_message(&model).starts_with("No matching operations"));
        model.error = Some("failed".into());
        assert!(empty_timeline_message(&model).contains("error above"));
        model.loading = true;
        assert_eq!(empty_timeline_message(&model), "Loading operations…");
    }

    #[test]
    fn event_times_use_readable_utc_without_overflow() {
        assert_eq!(format_event_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            format_event_time(1_794_147_600_123),
            "2026-11-08 14:20:00.123 UTC"
        );
        assert_eq!(
            format_event_time(u64::MAX),
            format!("{} ms since epoch", u64::MAX)
        );
    }

    #[test]
    fn event_triage_prioritizes_cancelled_error_then_slow() {
        let mut event = test_event("run query", "SELECT 1");
        assert_eq!(event_triage(&event, 500_000), None);

        event.duration_us = 500_000;
        assert_eq!(event_triage(&event, 500_000), Some(("Slow", true)));

        event.outcome = "Cancelled".into();
        assert_eq!(event_triage(&event, 500_000), Some(("Cancelled", false)));

        event.outcome = "Failure".into();
        assert_eq!(event_triage(&event, 500_000), Some(("Error", false)));

        event.outcome = "Success".into();
        event.error = Some("Timeout".into());
        assert_eq!(event_triage(&event, 500_000), Some(("Error", false)));
    }

    fn test_event(operation: &str, sql: &str) -> Event {
        Event {
            id: 1,
            timestamp_ms: 0,
            operation: operation.into(),
            database: None,
            table: None,
            sql: sql.into(),
            parameters: vec!["1".into()],
            outcome: "Success".into(),
            duration_us: 0,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        }
    }

    #[test]
    fn explanation_is_keyed_on_the_operation_name() {
        let cases = [
            ("table_page_cache", "Rust served this table page from its retained browse-session cache."),
            ("schema_cache", "Rust resolved schema or catalog data from a bounded cache instead of fetching it again."),
            ("table_catalog_cache", "Rust resolved schema or catalog data from a bounded cache instead of fetching it again."),
            ("database_catalog_cache", "Rust resolved schema or catalog data from a bounded cache instead of fetching it again."),
            ("explorer_pool_acquire", "The Swift UI requested database work and Rust acquired or reused its per-profile explorer object."),
            ("fetch table page", "Rust built and executed the paginated SELECT shown below"),
            ("prepare query", "Rust asked MySQL to prepare and validate the statement before execution."),
            ("run query", "Rust sent this user-entered statement to MySQL and decoded its bounded result for the UI."),
            ("list databases", "Rust queried MySQL's information_schema to resolve navigation data for the UI."),
            ("resolve database", "Rust queried MySQL's information_schema to resolve navigation data for the UI."),
            ("list tables", "Rust queried MySQL's information_schema to resolve navigation data for the UI."),
            ("describe table", "Rust queried MySQL metadata needed to describe this table"),
            ("describe table indexes", "Rust queried MySQL metadata needed to describe this table"),
            ("describe table statistics", "Rust queried MySQL metadata needed to describe this table"),
            ("describe primary key", "Rust queried MySQL metadata needed to describe this table"),
            ("show create table", "Rust queried MySQL metadata needed to describe this table"),
            ("read table cell", "Rust executed a primary-key-bounded SELECT to load one complete cell value"),
            ("update table cell", "Rust executed a primary-key-bounded UPDATE after client policy checks."),
            ("select database", "Rust selected the active MySQL database on a connection"),
            ("test connection", "Rust sent a minimal SELECT 1 through the MySQL driver"),
        ];
        for (operation, expected) in cases {
            let got = explanation(&test_event(operation, "SELECT 1"));
            assert!(
                got.starts_with(expected),
                "unexpected explanation for {operation}: {got}"
            );
        }
    }

    #[test]
    fn explanation_default_distinguishes_sql_from_engine_signals() {
        let sql = explanation(&test_event("custom_operation", "SELECT 1"));
        assert!(
            sql.starts_with(
                "The UI requested database work, Rust executed this bounded SQL operation"
            ),
            "{sql}"
        );
        let signal = explanation(&test_event(
            "custom_operation",
            "(engine signal: custom_operation)",
        ));
        assert!(
            signal.starts_with("This is an internal Rust engine signal"),
            "{signal}"
        );
    }

    fn render_detail_with_text(model: &Model, needle: &str) -> bool {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            let k = crate::settings_view::appearance::base_kit_for_cx(cx);
            let e = model
                .selected
                .and_then(|id| model.events.iter().find(|x| x.id == id))
                .expect("selected event");
            detail_view(model, e, &k, Actions::<Model>::default())
        }
        let mut model = model.clone();
        model.selected = Some(1);
        let mut rt = Runtime::new(model, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .any(|e| e.text.as_deref() == Some(needle))
    }

    #[test]
    fn explain_copy_uses_two_accurate_wrapped_lines() {
        use rune::{Env, Runtime};
        let mut rt = Runtime::new(
            lab_with_context(false),
            render_lab,
            (900.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "EXPLAIN uses stored statistics, which can be stale. ANALYZE runs the SELECT, so it costs real time."));
        assert!(texts.iter().any(|t| t == "It compares the optimizer's guess with the rows the plan actually produced. With LIMIT, a gap can simply mean execution stopped early."));
        assert!(!texts
            .iter()
            .any(|t| t.contains("estimates a plan without running")));
    }

    #[test]
    fn event_ai_prompt_button_copies_bounded_redacted_context() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        let mut e = test_event(
            "run query",
            "SELECT * FROM users WHERE note = 'password=supersecret123xyz'",
        );
        e.outcome = "Failure".into();
        e.duration_us = 12_000;
        e.rows = Some(2);
        e.columns = Some(3);
        e.bytes = Some(1024);
        e.error = Some("Timeout".into());
        e.cache = Some("Miss".into());
        e.explorer_reused = Some(true);
        model.events.push(e);
        model.selected = Some(1);
        fn render(model: &Model, cx: &mut rune::Cx<Model>) -> El {
            let k = crate::settings_view::appearance::base_kit_for_cx(cx);
            let e = model
                .selected
                .and_then(|id| model.events.iter().find(|x| x.id == id))
                .expect("selected event");
            detail_view(model, e, &k, Actions::<Model>::default())
        }
        let mut rt = Runtime::new(model, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        let rect = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("diagnostics-event-ai-prompt"))
            .expect("mounted event AI prompt button")
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_move(x, y);
        rt.frame(0.1);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let prompt = clipboard.text().unwrap_or_default();
        assert!(prompt.starts_with("# Diagnostics event review\n"));
        for expected in [
            "SQL:\n",
            "operation: run query",
            "outcome: Failure",
            "error category: Timeout",
            "values masked",
            "concrete checks",
            "[redacted]",
        ] {
            assert!(
                prompt.contains(expected),
                "missing {expected}: {}",
                prompt.as_str()
            );
        }
        assert!(!prompt.contains("supersecret123xyz"));
    }

    #[test]
    fn metric_cards_gloss_p95_cache_misses_and_dropped_events() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            metric_strip(
                model,
                &crate::settings_view::appearance::base_kit_for_cx(cx),
            )
        }
        let mut rt = Runtime::new(
            Model::default(),
            render,
            (1280.0, 100.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let help: Vec<String> = rt.elements().into_iter().filter_map(|e| e.help).collect();
        assert!(help.iter().any(
            |h| h.contains("half of operations took no longer than this")
                && h.contains("19 in 20 took no longer than this")
        ));
        assert!(help
            .iter()
            .any(|h| h.contains("a miss means data was fetched from MySQL")));
        assert!(help
            .iter()
            .any(|h| h.contains("dropped = the bounded trace reached its limit")));
    }

    #[test]
    fn copy_raw_sql_is_hidden_for_engine_signals() {
        let mut sql_model = Model::default();
        sql_model.events.push(test_event("run query", "SELECT 1"));
        assert!(render_detail_with_text(&sql_model, "Copy Raw SQL…"));

        let mut signal_model = Model::default();
        signal_model.events.push(test_event(
            "table_page_cache",
            "(engine signal: table_page_cache)",
        ));
        assert!(!render_detail_with_text(&signal_model, "Copy Raw SQL…"));
    }

    #[test]
    fn inline_reveal_appears_only_while_parameters_are_hidden() {
        let mut model = Model::default();
        model.events.push(test_event("run query", "SELECT ?"));
        assert!(render_detail_with_text(&model, "Reveal…"));
        model.reveal_parameters = true;
        assert!(!render_detail_with_text(&model, "Reveal…"));
    }

    #[test]
    fn operation_filter_lists_the_full_fixed_kind_set_with_active_filter_visible() {
        let mut model = Model::default();
        for i in 0..15 {
            model
                .events
                .push(test_event(&format!("op-{i:02}"), "SELECT 1"));
        }
        let fixed: Vec<String> = OPERATION_KIND_LABELS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let names = operation_filter_names(&model);
        assert_eq!(
            names, fixed,
            "stable, bounded order regardless of seen events"
        );
        assert!(!names.iter().any(|n| n.starts_with("op-")));

        model.filter.operation = Some("op-14".into());
        let names = operation_filter_names(&model);
        assert_eq!(names[..fixed.len()], fixed);
        assert_eq!(names.last().map(String::as_str), Some("op-14"));
        assert_eq!(names.len(), 11);

        model.filter.operation = Some("Query".into());
        let names = operation_filter_names(&model);
        assert_eq!(names.iter().filter(|n| *n == "Query").count(), 1);
        assert_eq!(names.len(), 10, "a fixed kind is never duplicated");
    }

    #[test]
    fn reveal_button_gate_tracks_any_event_with_parameters() {
        let mut model = Model::default();
        assert!(!any_event_has_parameters(&model));

        model.events.push({
            let mut e = test_event("run query", "SELECT ?");
            e.parameters.clear();
            e
        });
        assert!(!any_event_has_parameters(&model));

        model.events.push(test_event("run query", "SELECT ?"));
        assert!(any_event_has_parameters(&model));
    }

    #[test]
    fn cache_section_states_cache_without_a_fabricated_eviction_count() {
        let mut e = test_event("fetch table page", "SELECT 1");
        e.cache = Some("Eviction".into());
        let text = cache_explorer_text(&e);
        assert!(text.contains("Cache state: Eviction"), "{text}");
        assert!(text.contains("Cache evictions: 1"), "{text}");
        assert!(!text.contains("Evictions"), "{text}");

        e.cache = Some("Hit".into());
        let text = cache_explorer_text(&e);
        assert!(text.contains("Cache evictions: 0"), "{text}");

        e.cache = None;
        let text = cache_explorer_text(&e);
        assert!(text.contains("Cache state: Not applicable"), "{text}");
    }

    fn render_full(model: &Model, cx: &mut rune::Cx<Model>) -> El {
        let k = crate::settings_view::appearance::base_kit_for_cx(cx);
        let editor = TextEdit::new("");
        view::<Model>(
            model,
            &editor,
            &k,
            Actions::<Model>::default(),
            text(""),
            &PlanLabState::default(),
        )
    }

    fn render_full_with_retry(model: &Model, cx: &mut rune::Cx<Model>) -> El {
        let k = crate::settings_view::appearance::base_kit_for_cx(cx);
        let editor = TextEdit::new("");
        let actions = Actions::<Model> {
            start_after_warning: Some(|_: &mut Model| {}),
            ..Default::default()
        };
        view::<Model>(
            model,
            &editor,
            &k,
            actions,
            text(""),
            &PlanLabState::default(),
        )
    }

    fn render_full_with_empty_actions(model: &Model, cx: &mut rune::Cx<Model>) -> El {
        let k = crate::settings_view::appearance::base_kit_for_cx(cx);
        let editor = TextEdit::new("");
        let actions = Actions::<Model> {
            start_after_warning: Some(|model| model.state = CaptureState::Capturing),
            resume: Some(|model| model.state = CaptureState::Capturing),
            reset_filters: Some(|model| model.filter.text.clear()),
            ..Default::default()
        };
        view::<Model>(
            model,
            &editor,
            &k,
            actions,
            text(""),
            &PlanLabState::default(),
        )
    }

    #[test]
    fn full_view_compacts_the_no_context_plan_lab() {
        use rune::{Env, Runtime};
        let mut rt = Runtime::new(
            Model::default(),
            render_full,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let section = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("plan-lab-section"))
            .expect("plan lab section");
        assert!(
            section.rect[3] <= 60.0,
            "no-context card is not compact: {:?}",
            section.rect
        );
        for key in ["plan-lab-explain", "plan-lab-analyze"] {
            assert!(!elements.iter().any(|e| e.key.as_deref() == Some(key)));
        }
    }

    #[test]
    fn active_filter_pills_use_accent_fill_and_ink() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        model.filter.failures_only = true;
        let mut rt = Runtime::new(model, render_full, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let kit = rune_theme_opencode::kit(true);
        let active = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("✓ Failures"))
            .expect("active filter label");
        assert_eq!(active.text_color, Some(kit.c.text_accent));
        let accent = kit.c.bg_accent;
        assert!(
            elements.iter().any(|e| {
                e.fill.r == accent.r
                    && e.fill.g == accent.g
                    && e.fill.b == accent.b
                    && e.fill.a > 0.0
                    && e.fill.a <= 0.15
            }),
            "active filter must have a filled accent pill"
        );
        let inactive = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Slow ≥ 500 ms"))
            .expect("inactive filter label");
        assert_ne!(inactive.text_color, Some(kit.c.text_accent));
    }

    #[test]
    fn filter_summary_counts_filtered_and_retained_events() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        let mut ok = test_event("run query", "SELECT 1");
        ok.id = 1;
        let mut bad = test_event("run query", "SELECT 2");
        bad.id = 2;
        bad.outcome = "Failure".into();
        model.events.push(ok);
        model.events.push(bad);
        model.filter.failures_only = true;
        let mut rt = Runtime::new(model, render_full, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let summary = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("diagnostics-filter-summary"))
            .expect("filter summary");
        assert_eq!(
            summary.text.as_deref(),
            Some("showing 1 of 2 · filters active")
        );

        let mut plain = Runtime::new(
            Model::default(),
            render_full,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        plain.frame(0.0);
        assert!(!plain
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("diagnostics-filter-summary")));
    }

    #[test]
    fn empty_timeline_card_offers_the_next_relevant_action() {
        use rune::{Env, Runtime};

        fn press_empty_action(runtime: &mut Runtime<Model>, label: &str) {
            let action = runtime
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-empty-action"))
                .expect("empty timeline action");
            assert_eq!(action.label.as_deref(), Some(label));
            assert!(action.focusable);
            let [x, y, width, height] = action.rect;
            let (x, y) = (x + width / 2.0, y + height / 2.0);
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 60.0);
        }

        let mut off = Runtime::new(
            Model::default(),
            render_full_with_empty_actions,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        off.frame(0.0);
        let elements = off.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("diagnostics-empty-state")));
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Your timeline is ready")));
        press_empty_action(&mut off, "Start capture");
        assert_eq!(off.state.state, CaptureState::Capturing);

        let mut paused_model = Model::default();
        paused_model.state = CaptureState::Paused;
        let mut paused = Runtime::new(
            paused_model,
            render_full_with_empty_actions,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        paused.frame(0.0);
        press_empty_action(&mut paused, "Resume capture");
        assert_eq!(paused.state.state, CaptureState::Capturing);

        let mut filtered_model = Model::default();
        filtered_model
            .events
            .push(test_event("run query", "SELECT 1"));
        filtered_model.filter.text = "never matches".into();
        let mut filtered = Runtime::new(
            filtered_model,
            render_full_with_empty_actions,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        filtered.frame(0.0);
        assert!(filtered
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("No matching operations")));
        press_empty_action(&mut filtered, "Clear filters");
        assert!(filtered.state.filter.text.is_empty());
    }

    #[test]
    fn loading_suppresses_both_empty_states() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        model.state = CaptureState::Capturing;
        model.loading = true;
        let mut rt = Runtime::new(model, render_full, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        assert!(!elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Select an operation")));
        for key in [
            "diagnostics-loading-status",
            "diagnostics-timeline-loading",
            "diagnostics-detail-loading",
        ] {
            assert!(
                elements.iter().any(|e| e.key.as_deref() == Some(key)),
                "missing {key}"
            );
        }
    }

    #[test]
    fn error_banner_keeps_text_and_mounts_retry() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        model.error = Some("Could not read diagnostics snapshot.".into());
        let mut rt = Runtime::new(
            model,
            render_full_with_retry,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let error = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("diagnostics-error"))
            .expect("error text");
        assert_eq!(
            error.text.as_deref(),
            Some("Could not read diagnostics snapshot.")
        );
        let retry = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("diagnostics-error-retry"))
            .expect("retry action");
        assert!(retry.focusable, "retry must be actionable");
    }

    #[test]
    fn event_timeline_is_one_roving_tab_stop_and_arrows_select() {
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        fn render_with_select(model: &Model, cx: &mut rune::Cx<Model>) -> El {
            let k = crate::settings_view::appearance::base_kit_for_cx(cx);
            let editor = TextEdit::new("");
            let actions = Actions::<Model> {
                select: Some(|model: &mut Model, id| model.selected = Some(id)),
                ..Default::default()
            };
            view::<Model>(
                model,
                &editor,
                &k,
                actions,
                text(""),
                &PlanLabState::default(),
            )
        }

        let mut model = Model::default();
        for index in 0..60 {
            let mut event = test_event("run query", "SELECT 1");
            event.id = index + 1;
            model.events.push(event);
        }
        let mut rt = Runtime::new(model, render_with_select, (900.0, 620.0), Env::new(true, 1.0));
        rt.set_full_keyboard_access(false);
        rt.frame(0.0);

        let mut stops: Vec<String> = Vec::new();
        for _ in 0..8 {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
            let Some(focused) = rt
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
            else {
                continue;
            };
            if !focused.starts_with("diag-event-") || focused.contains("-triage") {
                continue;
            }
            if stops.contains(&focused) {
                break;
            }
            stops.push(focused);
        }
        assert_eq!(
            stops.len(),
            1,
            "60 event rows and their actions are one Tab stop: {stops:?}"
        );

        let before = rt.state.selected;
        rt.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.selected.is_some() && rt.state.selected != before,
            "Down moves the roving focus and selects the event it reaches"
        );
    }

    #[test]
    fn metric_copy_uses_singular_and_true_totals() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            metric_strip(
                model,
                &crate::settings_view::appearance::base_kit_for_cx(cx),
            )
        }
        let mut model = Model::default();
        model.metrics.successes = 1;
        model.metrics.bytes = Some(864);
        model.events.push(test_event("run query", "SELECT 1"));
        let mut rt = Runtime::new(model, render, (1280.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "1 success"));
        assert!(!texts.iter().any(|t| t.contains("successes")));
        assert!(texts.iter().any(|t| t == "864 bytes total"));
        assert!(texts.iter().any(|t| t == "1 kind"));
        assert!(!texts.iter().any(|t| t.contains("total bytes")));
    }

    #[test]
    fn plan_lab_result_is_bounded_and_raw_keeps_its_scroll() {
        use rune::{Env, Runtime};
        let mut lab = lab_with_context(true);
        lab.raw_expanded = true;
        let mut rt = Runtime::new(lab, render_lab, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let body = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("plan-lab-result"))
            .expect("bounded result body");
        assert!(body.rect[3] <= 240.0, "result body: {:?}", body.rect);
        let raw = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("plan-lab-raw"))
            .expect("raw plan disclosure");
        assert!(raw.rect[3] <= 220.0, "raw plan: {:?}", raw.rect);
    }

    #[test]
    fn detail_pane_has_sticky_header_and_visible_scroll_bar() {
        use rune::{Cx, Env, Runtime};
        fn render(model: &Model, cx: &mut Cx<Model>) -> El {
            let k = crate::settings_view::appearance::base_kit_for_cx(cx);
            let e = model.events.first().expect("selected event");
            detail_view(model, e, &k, Actions::<Model>::default())
        }
        let mut model = Model::default();
        model.events.push(test_event("run query", "SELECT 1"));
        model.selected = Some(1);
        let mut rt = Runtime::new(model, render, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        for key in [
            "diagnostics-detail-header",
            "diagnostics-event-ai-prompt",
            "scroll-bar",
        ] {
            assert!(keys.iter().any(|k| k == key), "missing {key}");
        }
    }

    #[test]
    fn timeline_and_selected_detail_surface_triage_badges() {
        use rune::{Env, Runtime};
        let mut model = Model::default();
        let mut slow = test_event("run query", "SELECT 1");
        slow.id = 1;
        slow.duration_us = 500_000;
        let mut cancelled = test_event("run query", "SELECT 2");
        cancelled.id = 2;
        cancelled.outcome = "Cancelled".into();
        let mut failure = test_event("run query", "SELECT 3");
        failure.id = 3;
        failure.outcome = "Failure".into();
        model.events.extend([slow, cancelled, failure]);
        model.selected = Some(3);

        let mut rt = Runtime::new(model, render_full, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        for key in [
            "diag-event-1-triage",
            "diag-event-2-triage",
            "diag-event-3-triage",
            "diagnostics-detail-triage",
        ] {
            assert!(
                elements.iter().any(|e| e.key.as_deref() == Some(key)),
                "missing triage marker {key}"
            );
        }
        for label in ["Slow", "Cancelled", "Error"] {
            assert!(
                elements.iter().any(|e| e.text.as_deref() == Some(label)),
                "missing triage label {label}"
            );
        }
    }
}
