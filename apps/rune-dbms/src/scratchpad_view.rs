//! Rune presentation for the process-only captured-cell scratchpad.
//!
//! The host owns the scratchpad and all navigation state. This view only
//! presents its bounded entries and emits close, copy, remove, clear, and
//! navigation actions; it has no persistence or database behavior.

use super::scratchpad::{InvestigationScratchpad, ScratchpadEntry, ScratchpadEntryId};
use rune::{col, row, text, Cx, El, Key, KeyEvent, ScrollSpec, TextStyle, Tx};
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
            .role("list")
            .label("Captured cells")
            .w_full()
            .max_h(360.0)
            .gap(4.0)
            .padding(6.0)
            // One roving Tab stop for every entry; arrows move within it.
            .focus_group()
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
        .key(format!("scratchpad-copy-{}", id_key(id)))
        // Pointer-only: Cmd-C on the entry row copies the same value.
        .focusable(false);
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
        .key(format!("scratchpad-remove-{}", id_key(id)))
        // Pointer-only: Delete on the entry row removes the same entry.
        .focusable(false);
    let selected_fill = if selected {
        crate::theme::selection(kit)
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
        .role("button")
        .label(format!("{}.{}", entry.table_name, entry.column_name))
        .focusable(true)
        .focus_selected(selected)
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
        .on_key(|host: &mut H, event: &KeyEvent, tx: &mut Tx| entry_key(host, event, tx))
        .child(content)
        .child(col().gap(3.0).child(copy).child(remove))
}

/// Keyboard parity for a focused entry: arrows move the selection, Return
/// navigates, Cmd-C copies the selected value and Delete removes it. Click
/// behaviour stays on the row itself.
fn entry_key<H: ScratchpadHost>(host: &mut H, event: &KeyEvent, tx: &mut Tx) -> bool {
    let entries: Vec<ScratchpadEntry> = host.scratchpad().entries().to_vec();
    if entries.is_empty() {
        return false;
    }
    let selected = host.scratchpad_panel_state().selected_entry_id;
    let index = selected.and_then(|id| entries.iter().position(|entry| entry.id == id));
    match event.key {
        Key::Down => {
            let next = index.map_or(0, |index| (index + 1).min(entries.len() - 1));
            host.scratchpad_panel_state_mut().selected_entry_id = Some(entries[next].id);
            // The list is one roving group: keep its focus on the selection.
            tx.focus(
                format!("scratchpad-entry-{}", id_key(entries[next].id)),
                false,
            );
            true
        }
        Key::Up => {
            let previous = index.map_or(entries.len() - 1, |index| index.saturating_sub(1));
            host.scratchpad_panel_state_mut().selected_entry_id = Some(entries[previous].id);
            tx.focus(
                format!("scratchpad-entry-{}", id_key(entries[previous].id)),
                false,
            );
            true
        }
        Key::Enter => {
            if let Some(entry) = index.map(|index| entries[index].clone()) {
                host.scratchpad_navigate(entry);
            }
            true
        }
        Key::Command('c') => {
            let Some(entry) = index.map(|index| &entries[index]) else {
                return false;
            };
            tx.copy(entry.copy_value().to_owned());
            true
        }
        Key::Delete | Key::Backspace => {
            let Some(id) = selected else {
                return false;
            };
            host.scratchpad_remove_entry(id);
            host.scratchpad_panel_state_mut().selected_entry_id = None;
            true
        }
        _ => false,
    }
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
        removed: Vec<ScratchpadEntryId>,
        cleared: usize,
        navigated: Vec<ScratchpadEntry>,
        closed: usize,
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
            self.removed.push(id);
            self.pad.remove(id);
        }
        fn scratchpad_clear_all(&mut self) {
            self.cleared += 1;
            self.pad.clear();
        }
        fn scratchpad_navigate(&mut self, entry: ScratchpadEntry) {
            self.navigated.push(entry);
        }
        fn scratchpad_close(&mut self) {
            self.closed += 1;
        }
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

    fn click(runtime: &mut Runtime<Host>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing UI element: {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn mounted_remove_button_removes_the_entry_and_clears_its_selection() {
        let mut host = Host::default();
        let target = entry(Some("visible value"));
        let id = target.id;
        host.ui.selected_entry_id = Some(id);
        host.pad.add(target);
        host.pad.add(entry(Some("other")));

        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let key = format!("scratchpad-remove-{}", id_key(id));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some(key.as_str())));

        click(&mut runtime, &key);
        assert_eq!(runtime.state.removed, vec![id]);
        assert_eq!(runtime.state.pad.len(), 1);
        assert!(!runtime.state.pad.entries().iter().any(|e| e.id == id));
        assert_eq!(runtime.state.ui.selected_entry_id, None);
        assert_eq!(runtime.state.cleared, 0);
    }

    #[test]
    fn mounted_clear_all_requires_confirmation_before_calling_the_host() {
        let mut host = Host::default();
        host.pad.add(entry(Some("a")));
        host.pad.add(entry(None));
        host.ui.selected_entry_id = Some(host.pad.entries()[0].id);

        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        click(&mut runtime, "scratchpad-clear");
        assert!(runtime.state.ui.clear_confirmation_open);
        assert_eq!(runtime.state.cleared, 0);
        assert_eq!(runtime.state.pad.len(), 2);

        click(&mut runtime, "scratchpad-cancel-clear");
        assert!(!runtime.state.ui.clear_confirmation_open);
        assert_eq!(runtime.state.pad.len(), 2);

        click(&mut runtime, "scratchpad-clear");
        click(&mut runtime, "scratchpad-clear");
        assert_eq!(runtime.state.cleared, 1);
        assert!(runtime.state.pad.is_empty());
        assert_eq!(runtime.state.ui.selected_entry_id, None);
    }

    #[test]
    fn mounted_entry_row_selects_and_navigates_to_the_captured_entry() {
        let mut host = Host::default();
        let captured = entry(Some("cell"));
        let id = captured.id;
        host.pad.add(captured.clone());

        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        click(&mut runtime, &format!("scratchpad-entry-{}", id_key(id)));
        assert_eq!(runtime.state.ui.selected_entry_id, Some(id));
        assert_eq!(runtime.state.navigated, vec![captured]);
    }

    #[test]
    fn mounted_entries_move_selection_with_arrows_and_copy_with_cmd_c() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = Host::default();
        let first = entry(Some("first value"));
        let second = entry(Some("second value"));
        host.pad.add(first.clone());
        host.pad.add(second.clone());
        let clipboard = rune::clipboard::memory();
        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        // Entries list newest first: `second` is row 0, `first` is row 1.
        click(
            &mut runtime,
            &format!("scratchpad-entry-{}", id_key(first.id)),
        );
        assert_eq!(runtime.state.ui.selected_entry_id, Some(first.id));

        runtime.key(KeyEvent {
            key: Key::Up,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.ui.selected_entry_id, Some(second.id));

        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.ui.selected_entry_id, Some(first.id));

        runtime.key(KeyEvent {
            key: Key::Command('c'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(first.copy_value())
        );

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.navigated.last(), Some(&first));

        runtime.key(KeyEvent {
            key: Key::Delete,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.removed, vec![first.id]);
        assert_eq!(runtime.state.ui.selected_entry_id, None);

        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.ui.selected_entry_id, Some(second.id));
    }

    #[test]
    fn mounted_entries_are_one_roving_tab_stop() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = Host::default();
        for value in ["one", "two", "three"] {
            host.pad.add(entry(Some(value)));
        }
        host.ui.selected_entry_id = Some(host.pad.entries()[1].id);
        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.set_full_keyboard_access(false);
        runtime.frame(0.0);

        let mut stops: Vec<String> = Vec::new();
        for _ in 0..6 {
            runtime.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
            let Some(focused) = runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
            else {
                continue;
            };
            if !focused.starts_with("scratchpad-entry-") {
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
            "every entry and its actions are one Tab stop: {stops:?}"
        );

        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .and_then(|element| element.key)
            .expect("Down moves the roving focus");
        assert!(focused.starts_with("scratchpad-entry-"));
        assert_ne!(focused, stops[0], "Down lands on the next entry");
    }

    #[test]
    fn mounted_entry_rows_render_id_keys_null_display_and_local_capture_time() {
        let mut host = Host::default();
        let mut null_entry = entry(None);
        let null_id = null_entry.id;
        null_entry.captured_at_millis = 1_700_000_000_000;
        let literal = entry(Some("NULL"));
        let literal_id = literal.id;
        host.pad.add(null_entry);
        host.pad.add(literal);

        let mut runtime = Runtime::new(host, mounted, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let texts: Vec<&str> = elements.iter().filter_map(|e| e.text.as_deref()).collect();
        assert!(texts.contains(&"—"), "SQL NULL is shown as an em dash");
        assert!(texts.contains(&"NULL"), "literal NULL text is never hidden");
        for id in [null_id, literal_id] {
            for prefix in [
                "scratchpad-entry-",
                "scratchpad-copy-",
                "scratchpad-remove-",
            ] {
                let key = format!("{prefix}{}", id_key(id));
                assert!(
                    elements
                        .iter()
                        .any(|e| e.key.as_deref() == Some(key.as_str())),
                    "missing mounted control: {key}"
                );
            }
        }
        let timestamp = format_capture_time(1_700_000_000_000);
        assert!(
            texts.contains(&timestamp.as_str()),
            "the row shows its capture time in the local shortened format: {timestamp}"
        );
        assert!(!timestamp.contains("UTC") && !timestamp.contains('/'));
    }
}
