//! Read-only `?` keyboard cheat-sheet.
//!
//! Every row comes from `keybind_catalog::grouped()` — there is no hand-written
//! shortcut list here. The host only owns the open flag and mounts the overlay.

use crate::keybind_catalog;
use rune::{col, row, text, El, ScrollSpec, TextStyle, Transition};
use rune_kit::Kit;

/// The unmodified `?` key opens the sheet. Shift is not required so that
/// keyboard layouts that produce `?` without a shift modifier still work.
pub fn is_open_chord(event: &rune::KeyEvent) -> bool {
    if event.mods.cmd || event.mods.ctrl || event.mods.alt {
        return false;
    }
    match &event.key {
        rune::Key::Text(value) => value.as_str() == "?" || (event.mods.shift && value == "/"),
        _ => false,
    }
}

pub fn is_dismiss_chord(event: &rune::KeyEvent) -> bool {
    matches!(event.key, rune::Key::Escape)
        && !event.mods.cmd
        && !event.mods.ctrl
        && !event.mods.alt
        && !event.mods.shift
}

/// Routes the cheat-sheet chords. `can_open` lets the host keep `?` inert while
/// a text field or another modal owns the keyboard.
pub fn handle_key(open: &mut bool, event: &rune::KeyEvent, can_open: bool) -> bool {
    if *open {
        if is_dismiss_chord(event) {
            *open = false;
            return true;
        }
        return false;
    }
    if can_open && is_open_chord(event) {
        *open = true;
        return true;
    }
    false
}

/// Build the overlay when open, or `None` when it should not be mounted.
pub fn view<S: 'static>(
    open: bool,
    kit: &Kit,
    on_dismiss: impl Fn(&mut S) + 'static,
) -> Option<El> {
    if !open {
        return None;
    }
    let c = &kit.c;
    let mut groups = col()
        .key("cheat-sheet-groups")
        .w_full()
        .gap(14.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (route, entries) in keybind_catalog::grouped() {
        let mut section = col()
            .key(format!("cheat-sheet-group-{}", route.key()))
            .w_full()
            .gap(6.0)
            .child(
                text(route.label())
                    .font(TextStyle::new(11.0, 620.0))
                    .color(c.text_muted),
            );
        for entry in entries {
            section = section.child(
                row()
                    .key(format!("cheat-sheet-bind-{}", entry.action))
                    .w_full()
                    .center_y()
                    .gap(10.0)
                    .help(entry.detail)
                    .child(
                        text(entry.action)
                            .font(TextStyle::new(12.0, 470.0))
                            .color(c.text_base)
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(entry.chord_label())
                            .font(TextStyle::new(11.0, 550.0))
                            .color(c.text_accent),
                    ),
            );
        }
        groups = groups.child(section);
    }

    let header = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            text("Keyboard shortcuts")
                .font(TextStyle::new(16.0, 620.0))
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text("Esc to close")
                .font(TextStyle::new(11.0, 430.0))
                .color(c.text_faint),
        );
    let footer = text("Shortcuts are generated from the app keybinding catalog.")
        .font(TextStyle::new(10.0, 430.0))
        .color(c.text_faint);

    let card = col()
        .key("cheat-sheet-card")
        .role("dialog")
        .label("Keyboard shortcuts")
        .description("Read-only list of the app's keyboard shortcuts.")
        .w(560.0)
        .max_w(560.0)
        .h(520.0)
        .max_h(520.0)
        .min_h(0.0)
        .padding(18.0)
        .gap(12.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .shadow(18.0, 36.0, c.scrim.alpha(0.45))
        .transition(Transition::scale(0.97).combined(Transition::opacity()))
        .child(header)
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(groups.grow(1.0).min_h(0.0))
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(footer)
        .modal(true, on_dismiss)
        .focus_return("cheat-sheet-trigger");

    Some(
        col()
            .key("cheat-sheet-overlay")
            .w_full()
            .h_full()
            .center()
            .padding(32.0)
            .fill(c.scrim.alpha(0.42))
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods};

    fn event(key: Key, shift: bool) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods {
                shift,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn question_mark_toggles_and_escape_closes() {
        let mut open = false;
        assert!(handle_key(
            &mut open,
            &event(Key::Text("?".into()), true),
            true
        ));
        assert!(open);
        assert!(!handle_key(
            &mut open,
            &event(Key::Text("?".into()), true),
            true
        ));
        assert!(open);
        assert!(handle_key(&mut open, &event(Key::Escape, false), true));
        assert!(!open);
    }

    #[test]
    fn slash_only_opens_when_shifted_and_gated_by_can_open() {
        let mut open = false;
        assert!(!handle_key(
            &mut open,
            &event(Key::Text("/".into()), false),
            true
        ));
        assert!(!open);
        assert!(handle_key(
            &mut open,
            &event(Key::Text("/".into()), true),
            true
        ));
        assert!(open);
        let mut closed = false;
        assert!(!handle_key(
            &mut closed,
            &event(Key::Text("?".into()), true),
            false
        ));
        assert!(!closed);
    }

    #[test]
    fn modified_escape_does_not_close_the_sheet() {
        let mut open = true;
        let mut modified = event(Key::Escape, false);
        modified.mods.cmd = true;
        assert!(!handle_key(&mut open, &modified, true));
        assert!(open);
        let shifted = event(Key::Escape, true);
        assert!(!handle_key(&mut open, &shifted, true));
        assert!(open);
    }
}
