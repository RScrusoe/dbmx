//! Centered state view for the browse pane when no page is available.
//!
//! Keeps the existing element keys so the runtime tests and visual-QA captures
//! stay meaningful; only the composition and visual weight change.

use rune::{col, icon, row, text, El, Icon, TextStyle};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::{
    cancel_and_load_without_filters, request_table_page, retry_without_filters, State,
    SLOW_LOAD_ESCAPE_SECS,
};

const CARD_MAX_WIDTH: f32 = 520.0;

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

    let mut card = col()
        .gap(16.0)
        .padding(28.0)
        .max_w(CARD_MAX_WIDTH)
        .radius(14.0)
        .fill(k.c.layer_02)
        .border(1.0, k.c.border_base)
        .child(
            row()
                .gap(14.0)
                .center_y()
                .child(
                    row()
                        .w(48.0)
                        .h(48.0)
                        .center()
                        .radius(12.0)
                        .fill(k.alpha(marker_color, 0.12))
                        .child(icon(marker, 24.0).color(marker_color)),
                )
                .child(
                    text(title)
                        .role("heading")
                        .level(2)
                        .font(TextStyle::new(18.0, 650.0))
                        .color(k.c.text_base)
                        .wrap()
                        .key("browse-page-state-title"),
                ),
        )
        .child(
            text(detail)
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .key("browse-page-detail"),
        );

    if let Some(error) = s.error.as_deref() {
        card = card.child(
            row()
                .w_full()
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

    let mut actions = row().gap(8.0).flex_wrap().pt(2.0);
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
    card = card.child(actions);

    col()
        .key("browse-page-unavailable")
        .w_full()
        .grow(1.0)
        .center()
        .padding(24.0)
        .child(card)
}
