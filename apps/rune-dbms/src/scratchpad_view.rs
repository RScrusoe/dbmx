//! Rune presentation for the process-only captured-cell scratchpad.
//!
//! The host owns the scratchpad and all navigation state. This view only
//! presents its bounded entries and emits close, copy, remove, clear, and
//! navigation actions; it has no persistence or database behavior.

use super::scratchpad::{InvestigationScratchpad, ScratchpadEntry, ScratchpadEntryId};
use rune::{col, row, text, Cx, El, ScrollSpec, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit};

/// The mounting host pins the panel 16pt from the window bottom. Keep the
/// lower band of that pinned rect transparent so the browse toolbar and its
/// status stay visible and clickable while the scratchpad is open.
const FOOTER_CLEARANCE: f32 = 48.0;

/// Small piece of UI state retained by the mounting host alongside its app state.
#[derive(Default)]
pub struct ScratchpadPanelState {
    pub selected_entry_id: Option<ScratchpadEntryId>,
    pub clear_confirmation_open: bool,
}

/// Narrow contract between the reusable panel and the workspace host.
///
/// `scratchpad_navigate` should restore/select the entry's table and then use
/// `scratchpad::locate_row` against the retained page; it must not refetch just
/// because the panel was opened. Implementations can queue any heavier work.
pub trait ScratchpadHost: 'static {
    fn scratchpad(&self) -> &InvestigationScratchpad;
    fn scratchpad_panel_state(&self) -> &ScratchpadPanelState;
    fn scratchpad_panel_state_mut(&mut self) -> &mut ScratchpadPanelState;
    fn scratchpad_remove_entry(&mut self, id: ScratchpadEntryId);
    fn scratchpad_clear_all(&mut self);
    fn scratchpad_navigate(&mut self, entry: ScratchpadEntry);
    fn scratchpad_close(&mut self);
}

/// Render the Swift-equivalent floating panel, constrained to 340 points and
/// the available width. The caller owns placement and visibility.
pub fn view<H: ScratchpadHost>(host: &H, _: &mut Cx<H>, kit: &Kit, _: &mut Vec<El>) -> El {
    let pad = host.scratchpad();
    let ui = host.scratchpad_panel_state();
    let colors = &kit.c;

    let close = IconButton::new(&rune_theme_opencode::icons::CLOSE)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close scratchpad")
        .help("Close scratchpad")
        .on_press(|host: &mut H| host.scratchpad_close())
        .build(kit)
        .key("scratchpad-close");

    let header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text("Scratchpad")
                .font(TextStyle::new(15.0, 620.0))
                .color(colors.text_base),
        )
        .child(
            text(pad.len().to_string())
                .font(TextStyle::new(12.0, 450.0))
                .color(colors.text_muted)
                .key("scratchpad-count"),
        )
        .child(el_spacer())
        .child(close);

    let content = if pad.is_empty() {
        col()
            .key("scratchpad-empty")
            .w_full()
            .py(24.0)
            .center()
            .gap(8.0)
            .child(
                text("No captured cells")
                    .font(TextStyle::new(15.0, 620.0))
                    .color(colors.text_base),
            )
            .child(
                text("Right-click a cell and choose \"Add to scratchpad\".")
                    .font(kit.ty.small)
                    .color(colors.text_muted),
            )
    } else {
        let mut list = col()
            .key("scratchpad-list")
            .w_full()
            .max_h(360.0)
            .gap(4.0)
            .padding(6.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for entry in pad.entries() {
            list = list.child(entry_row::<H>(
                entry,
                ui.selected_entry_id == Some(entry.id),
                kit,
            ));
        }
        list
    };

    let selected = pad
        .entries()
        .iter()
        .find(|entry| Some(entry.id) == ui.selected_entry_id);
    let left_action = if ui.clear_confirmation_open {
        Button::new("Cancel")
            .variant(ButtonVariant::Ghost)
            .on_press(|host: &mut H| {
                host.scratchpad_panel_state_mut().clear_confirmation_open = false;
            })
            .build(kit)
            .key("scratchpad-cancel-clear")
    } else {
        Button::new("Copy Selected Value")
            .variant(ButtonVariant::Ghost)
            .label_with(|font, ink| text("Copy Selected Value").font(font).color(ink).truncate())
            .disabled(selected.is_none())
            .on_press_tx(|host: &mut H, tx: &mut Tx| {
                let id = host.scratchpad_panel_state().selected_entry_id;
                if let Some(entry) = host
                    .scratchpad()
                    .entries()
                    .iter()
                    .find(|entry| Some(entry.id) == id)
                {
                    tx.copy(entry.copy_value().to_owned());
                }
            })
            .build(kit)
            .w(154.0)
            .key("scratchpad-copy-selected")
    };
    let clear = Button::new("Clear All")
        .variant(ButtonVariant::Danger)
        .disabled(pad.is_empty())
        .on_press(|host: &mut H| {
            if host.scratchpad_panel_state().clear_confirmation_open {
                host.scratchpad_panel_state_mut().clear_confirmation_open = false;
                host.scratchpad_panel_state_mut().selected_entry_id = None;
                host.scratchpad_clear_all();
            } else {
                host.scratchpad_panel_state_mut().clear_confirmation_open = true;
            }
        })
        .build(kit)
        .key("scratchpad-clear");
    let footer = if ui.clear_confirmation_open {
        row()
            .key("scratchpad-footer")
            .instant_changes()
            .w_full()
            .center_y()
            .gap(6.0)
            .child(left_action)
            .child(
                text(format!("Remove all {} entries?", pad.len()))
                    .font(kit.ty.small)
                    .color(colors.text_base)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(clear)
    } else {
        row()
            .key("scratchpad-footer")
            .instant_changes()
            .w_full()
            .center_y()
            .gap(4.0)
            .child(left_action)
            .child(el_spacer())
            .child(clear)
    };

    let card = col()
        .key("scratchpad-card")
        .w_full()
        .padding(12.0)
        .fill(colors.bg_base)
        .radius(12.0)
        .border(1.0, colors.border_base)
        .gap(8.0)
        .child(header)
        .child(separator(colors.border_muted))
        .child(content)
        .child(separator(colors.border_muted))
        .child(footer);

    col()
        .key("scratchpad-panel")
        .w_full()
        .max_w(340.0)
        .pb(FOOTER_CLEARANCE)
        .child(card)
}

fn entry_row<H: ScratchpadHost>(entry: &ScratchpadEntry, selected: bool, kit: &Kit) -> El {
    let id = entry.id;
    let copy_value = entry.copy_value().to_owned();
    let mut keys = String::new();
    for key in &entry.provenance.primary_key_values {
        if !keys.is_empty() {
            keys.push_str(" · ");
        }
        keys.push_str(&key.column);
        keys.push('=');
        keys.push_str(&key.value);
    }
    let context = format!(
        "{} · {}{}",
        entry.provenance.profile_id,
        entry.provenance.database_name,
        if keys.is_empty() {
            "".to_owned()
        } else {
            format!(" · {keys}")
        }
    );
    let value = display_cell_value(entry);
    let copy = IconButton::new(&rune_theme_opencode::icons::COPY)
        .variant(IconButtonVariant::GhostMuted)
        .label("Copy raw value")
        .help("Copy raw value")
        .on_press_tx(move |_: &mut H, tx: &mut Tx| tx.copy(copy_value.clone()))
        .build(kit)
        .key(format!("scratchpad-copy-{}", id_key(id)));
    let remove = IconButton::new(&rune_theme_opencode::icons::TRASH)
        .variant(IconButtonVariant::GhostMuted)
        .label("Remove entry")
        .help("Remove entry")
        .on_press(move |host: &mut H| {
            host.scratchpad_remove_entry(id);
            if host.scratchpad_panel_state().selected_entry_id == Some(id) {
                host.scratchpad_panel_state_mut().selected_entry_id = None;
            }
        })
        .build(kit)
        .key(format!("scratchpad-remove-{}", id_key(id)));
    let selected_fill = if selected {
        kit.selection()
    } else {
        kit.c.bg_base
    };
    let content = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .child(
            text(format!("{}.{}", entry.table_name, entry.column_name))
                .font(TextStyle::new(12.0, 620.0))
                .color(kit.c.text_base)
                .truncate_middle()
                .w_full(),
        )
        .child(
            text(value)
                .font(TextStyle::new(12.0, 430.0))
                .color(if entry.is_null_value {
                    kit.c.text_muted
                } else {
                    kit.c.text_base
                })
                .wrap()
                .max_lines(2)
                .w_full(),
        )
        .child(
            text(context.clone())
                .font(TextStyle::new(10.0, 430.0))
                .color(kit.c.text_muted)
                .wrap()
                .max_lines(2)
                .help_when_truncated(context)
                .w_full(),
        )
        .child(
            text(format_capture_time(entry.captured_at_millis))
                .font(TextStyle::new(10.0, 430.0))
                .color(kit.c.text_muted),
        );
    row()
        .key(format!("scratchpad-entry-{}", id_key(id)))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(6.0)
        .radius(7.0)
        .fill(selected_fill)
        .on_press(move |host: &mut H| {
            host.scratchpad_panel_state_mut().selected_entry_id = Some(id);
            if let Some(entry) = host
                .scratchpad()
                .entries()
                .iter()
                .find(|entry| entry.id == id)
                .cloned()
            {
                host.scratchpad_navigate(entry);
            }
        })
        .child(content)
        .child(col().gap(3.0).child(copy).child(remove))
}

fn id_key(id: ScratchpadEntryId) -> String {
    format!("{id:?}")
}

fn display_cell_value(entry: &ScratchpadEntry) -> &str {
    if entry.is_null_value {
        "—"
    } else {
        &entry.value
    }
}

fn format_capture_time(millis: u128) -> String {
    let Ok(seconds) = i64::try_from(millis / 1_000) else {
        return String::new();
    };
    let Ok(timestamp) = jiff::Timestamp::from_second(seconds) else {
        return String::new();
    };
    // Swift presents capture time with Foundation's `.shortened` style in the
    // host's local zone (e.g. "2:35 PM"); jiff reads the same system zone.
    timestamp
        .to_zoned(jiff::tz::TimeZone::system())
        .strftime("%-I:%M %p")
        .to_string()
}

fn separator(color: rune::Color) -> El {
    rune::el().w_full().h(1.0).fill(color)
}

fn el_spacer() -> El {
    rune::el().grow(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, Env, Runtime};

    #[derive(Default)]
    struct Host {
        pad: InvestigationScratchpad,
        ui: ScratchpadPanelState,
    }

    impl ScratchpadHost for Host {
        fn scratchpad(&self) -> &InvestigationScratchpad {
            &self.pad
        }
        fn scratchpad_panel_state(&self) -> &ScratchpadPanelState {
            &self.ui
        }
        fn scratchpad_panel_state_mut(&mut self) -> &mut ScratchpadPanelState {
            &mut self.ui
        }
        fn scratchpad_remove_entry(&mut self, id: ScratchpadEntryId) {
            self.pad.remove(id);
        }
        fn scratchpad_clear_all(&mut self) {
            self.pad.clear();
        }
        fn scratchpad_navigate(&mut self, _entry: ScratchpadEntry) {}
        fn scratchpad_close(&mut self) {}
    }

    fn mounted(host: &Host, cx: &mut Cx<Host>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        view(host, cx, &kit, &mut Vec::new())
    }

    #[test]
    fn floating_panel_leaves_the_browse_toolbar_uncovered() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut host = Host::default();
            host.pad.add(entry(Some("invoice.sent")));
            let mut runtime = Runtime::new(host, mounted, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let rect = |key: &str| {
                runtime
                    .elements()
                    .into_iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"))
                    .rect
            };
            let panel = rect("scratchpad-panel");
            let card = rect("scratchpad-card");
            assert!(
                panel[1] + panel[3] - (card[1] + card[3]) >= FOOTER_CLEARANCE - 1.0,
                "visible card must stop above the toolbar at {size:?}: panel={panel:?} card={card:?}"
            );
        }
    }

    fn entry(value: Option<&str>) -> ScratchpadEntry {
        ScratchpadEntry::capture("events", "note", value, "profile", "tenant", &[], &[])
    }

    #[test]
    fn null_label_stays_distinct_from_literal_null_text() {
        assert_eq!(display_cell_value(&entry(None)), "—");
        assert_eq!(display_cell_value(&entry(Some("NULL"))), "NULL");
        assert_eq!(display_cell_value(&entry(Some(""))), "");
        assert_eq!(entry(None).copy_value(), "NULL");
    }

    #[test]
    fn capture_time_uses_local_shortened_format() {
        let formatted = format_capture_time(1_700_000_000_000);
        assert!(!formatted.contains("UTC"), "no UTC suffix: {formatted}");
        let (clock, meridiem) = formatted
            .rsplit_once(' ')
            .expect("expected a space before AM/PM");
        assert!(meridiem == "AM" || meridiem == "PM", "{formatted}");
        let mut parts = clock.split(':');
        let hour = parts.next().unwrap().parse::<u32>().unwrap();
        let minute = parts.next().unwrap().parse::<u32>().unwrap();
        assert!(parts.next().is_none(), "{formatted}");
        assert!((1..=12).contains(&hour), "{formatted}");
        assert!(minute < 60, "{formatted}");
    }
}
