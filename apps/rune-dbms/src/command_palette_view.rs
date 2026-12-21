//! Rune presentation for the layered command palette.
//!
//! The host owns query parsing/ranking inputs, catalog loading, navigation and
//! action side effects. It exposes the existing `command_palette::RankedResults`
//! (already capped at 50) and handles the callbacks below. Rows are keyed by
//! stable item id plus occurrence so duplicate ids remain separate render rows.

use super::{
    command_palette::{Destination, Group, Item, Layer, RankedResults},
    palette_highlight::PaletteHighlight,
};
use rune::{col, row, spacer, text, Cx, El, Key, ScrollSpec, TextEdit, TextStyle, Transition, Tx};
use rune_kit::{Button, ButtonVariant, Keybind, KeybindVariant, Kit, TextInput};
use std::collections::HashMap;

const LIST_KEY: &str = "command-palette-results";
const RESULT_LIMIT: usize = 50;

/// Minimal state the host keeps while this view is mounted.
#[derive(Default)]
pub struct CommandPaletteViewState {
    pub query: TextEdit,
    pub highlight: PaletteHighlight,
}

/// Narrow boundary between presentation and the application shell.
///
/// `palette_results` must be produced by `command_palette::Model::rank` from
/// host-owned candidate snapshots. `palette_query_changed` reparses the text
/// with `Query::parse`, obtains candidates for that layer, and refreshes the
/// ranked results. Neither this view nor its callbacks perform I/O.
pub trait CommandPaletteHost: 'static {
    fn palette_view_state(&self) -> &CommandPaletteViewState;
    fn palette_view_state_mut(&mut self) -> &mut CommandPaletteViewState;
    fn palette_layer(&self) -> &Layer;
    fn palette_results(&self) -> &RankedResults;
    fn palette_loading(&self) -> bool;
    fn palette_error(&self) -> Option<&str>;

    /// Reparse and rerank after field edits; reset the highlight as well.
    /// On presentation, set `palette_view_state_mut().query.focused = true`.
    fn palette_query_changed(&mut self);
    /// Commit the typed item. `keep_open` is true for Tab chaining.
    fn palette_select(&mut self, item: Item, keep_open: bool, tx: &mut Tx);
    /// Return to the preceding layer for Backspace on an empty field.
    fn palette_back(&mut self) -> bool;
    fn palette_dismiss(&mut self);
    fn palette_refresh(&mut self);
}

/// Mount as an overlay above the host's regular content.
pub fn view<H: CommandPaletteHost>(host: &H, _: &mut Cx<H>, kit: &Kit) -> El {
    let result = host.palette_results();
    let items = result
        .items
        .iter()
        .take(RESULT_LIMIT)
        .cloned()
        .collect::<Vec<_>>();
    let state = host.palette_view_state();
    let layer = host.palette_layer();
    let can_refresh = matches!(
        layer,
        Layer::BrowseDatabases { .. }
            | Layer::BrowseTables { .. }
            | Layer::Databases
            | Layer::Tables { .. }
    );
    let c = &kit.c;
    let row_keys = result_row_keys(&items);
    let active_row = row_keys.get(state.highlight.index.max(0) as usize).cloned();

    let field = TextInput::new(&state.query)
        .label("Search command palette")
        .placeholder("Search…")
        .text_style(TextStyle::new(18.0, 430.0).lh(24.0))
        .height(48.0)
        .width(None)
        .plain()
        .active_descendant(active_row)
        .on_edit(|host: &mut H| &mut host.palette_view_state_mut().query)
        .on_change(|host: &mut H, _| {
            host.palette_view_state_mut().highlight.reset();
            host.palette_query_changed();
        })
        .on_key(|host: &mut H, event, tx| handle_key(host, event, tx));

    let refresh = if can_refresh {
        Some(
            Button::new(if host.palette_loading() {
                "Loading…"
            } else {
                "Refresh catalog"
            })
            .variant(ButtonVariant::Neutral)
            .help("Refresh catalog")
            .disabled(host.palette_loading())
            .on_press(|host: &mut H| host.palette_refresh())
            .build(kit)
            .key("command-palette-refresh"),
        )
    } else {
        None
    };
    let mut header = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            text(layer.label())
                .role("status")
                .font(TextStyle::new(12.0, 620.0))
                .color(c.text_muted),
        )
        .child(
            text(layer_hint(layer))
                .font(TextStyle::new(11.0, 430.0))
                .color(c.text_faint)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if let Some(refresh) = refresh {
        header = header.child(refresh);
    }

    let grouped = matches!(layer, Layer::Actions);
    let results = if !items.is_empty() {
        let mut rows = Vec::with_capacity(items.len() + 1);
        let mut last_group: Option<Group> = None;
        for (index, item) in items.iter().enumerate() {
            if grouped {
                let group = item_group(item);
                if last_group != Some(group) {
                    rows.push(group_header(group, index, kit));
                    last_group = Some(group);
                }
            }
            rows.push(result_row::<H>(
                item,
                index,
                row_keys[index].clone(),
                host.palette_view_state().highlight.index as usize,
                kit,
            ));
        }
        let mut body = col()
            .key(LIST_KEY)
            .role("listbox")
            .label("Results")
            .w_full()
            .h_full()
            .min_h(0.0)
            .gap(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_fade(rune::ScrollFade::strength(16.0));
        for item_row in rows {
            body = body.child(item_row);
        }
        if result.is_truncated {
            body = body.child(
                text("Refine your search to see more")
                    .font(TextStyle::new(11.0, 430.0))
                    .color(c.text_muted)
                    .h(32.0)
                    .center_y()
                    .pl(14.0)
                    .label("More results are available; refine your search"),
            );
        }
        body
    } else {
        empty_state::<H>(host, layer, kit)
    };

    let count_text = format!(
        "{} result{}",
        items.len(),
        if items.len() == 1 { "" } else { "s" }
    );
    let footer = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(key_hint("↑↓", "Navigate", kit))
        .child(key_hint("↩", "Select", kit))
        .child(key_hint("⇥", "Keep open", kit))
        .child(key_hint("esc", "Close", kit))
        .child(spacer())
        .child(
            text(count_text)
                .font(TextStyle::new(11.0, 430.0))
                .color(c.text_faint),
        );

    let card = col()
        .key("command-palette-card")
        .role("dialog")
        .label("Command palette")
        .description("Search cached destinations and actions.")
        .w(620.0)
        .max_w(620.0)
        .h_full()
        .max_h(720.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .shadow(18.0, 36.0, c.scrim.alpha(0.45))
        .transition(Transition::offset(0.0, -8.0).combined(Transition::opacity()))
        .child(header)
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text("⌕")
                        .font(TextStyle::new(20.0, 430.0))
                        .color(c.text_muted)
                        .label("Search"),
                )
                .child(field.build(kit)),
        )
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(results.grow(1.0).min_h(0.0))
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(footer)
        .modal(true, |host: &mut H| host.palette_dismiss())
        .focus_return("command-palette-trigger");

    col()
        .key("command-palette-overlay")
        .w_full()
        .h_full()
        .center()
        .padding(32.0)
        .fill(c.scrim.alpha(0.42))
        .child(card)
}

/// The view only borrows host state, so it cannot re-clamp on render. Clamp on
/// each key event instead: cheap, and it covers Enter after an async catalog
/// refresh returned fewer rows than the highlight was pointing at.
fn clamp_highlight_to_results<H: CommandPaletteHost>(host: &mut H) {
    let count = host.palette_results().items.len().min(RESULT_LIMIT);
    host.palette_view_state_mut().highlight.clamp(count);
}

fn handle_key<H: CommandPaletteHost>(host: &mut H, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    clamp_highlight_to_results(host);
    match key_intent(
        &event.key,
        host.palette_view_state().query.text.is_empty(),
        &event.mods,
    ) {
        Some(PaletteKey::Down) => {
            move_highlight(host, 1, tx);
            true
        }
        Some(PaletteKey::Up) => {
            move_highlight(host, -1, tx);
            true
        }
        Some(PaletteKey::Select) => {
            select_highlighted(host, false, tx);
            true
        }
        Some(PaletteKey::KeepOpen) => {
            select_highlighted(host, true, tx);
            true
        }
        Some(PaletteKey::Dismiss) => {
            host.palette_dismiss();
            true
        }
        Some(PaletteKey::Back) => {
            let handled = host.palette_back();
            if handled {
                host.palette_view_state_mut().highlight.reset();
                host.palette_query_changed();
            }
            handled
        }
        None => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteKey {
    Down,
    Up,
    Select,
    KeepOpen,
    Dismiss,
    Back,
}

fn key_intent(key: &Key, query_empty: bool, mods: &rune::Mods) -> Option<PaletteKey> {
    let intent = match key {
        Key::Down => Some(PaletteKey::Down),
        Key::Up => Some(PaletteKey::Up),
        Key::Enter => Some(PaletteKey::Select),
        Key::Tab => Some(PaletteKey::KeepOpen),
        Key::Escape => Some(PaletteKey::Dismiss),
        Key::Backspace if query_empty => Some(PaletteKey::Back),
        _ => None,
    };
    // Shift-Tab must traverse focus back, Ctrl-Tab cycles tabs and Cmd-Backspace
    // belongs to the editing layer, not to palette layer navigation.
    let unmodified = !mods.shift && !mods.ctrl && !mods.cmd;
    match intent {
        Some(PaletteKey::Select | PaletteKey::KeepOpen | PaletteKey::Back) if !unmodified => None,
        other => other,
    }
}

fn move_highlight<H: CommandPaletteHost>(host: &mut H, delta: i64, tx: &mut Tx) {
    let items = host.palette_results().items.len().min(RESULT_LIMIT);
    let mut highlight = host.palette_view_state().highlight;
    highlight.move_by(delta, items);
    let selected_index = highlight.index as usize;
    let request_scroll = highlight.should_scroll;
    highlight.consume_scroll_request();
    host.palette_view_state_mut().highlight = highlight;
    if request_scroll {
        if let Some(item) = host.palette_results().items.get(selected_index) {
            let occurrence = host.palette_results().items[..selected_index]
                .iter()
                .filter(|previous| previous.id == item.id)
                .count();
            tx.scroll_into_view_in(LIST_KEY, row_key(&item.id, occurrence));
        }
    }
}

fn select_highlighted<H: CommandPaletteHost>(host: &mut H, keep_open: bool, tx: &mut Tx) {
    let index = host.palette_view_state().highlight.index.max(0) as usize;
    if let Some(item) = host
        .palette_results()
        .items
        .get(index)
        .filter(|_| index < RESULT_LIMIT)
        .cloned()
    {
        host.palette_select(item, keep_open, tx);
    }
}

fn result_row<H: CommandPaletteHost>(
    item: &Item,
    index: usize,
    key: String,
    selected: usize,
    kit: &Kit,
) -> El {
    let chosen = index == selected;
    let c = &kit.c;
    let title = item.title.clone();
    let subtitle = item.subtitle.clone().unwrap_or_default();
    let item_copy = item.clone();
    let icon = match &item.destination {
        Destination::Table(_) => "▦",
        Destination::Database(_) => "◉",
        Destination::Connection(_) => "⇄",
        Destination::LoadDatabaseCatalog { .. } | Destination::LoadTableCatalog(_) => "↓",
        Destination::Tab { .. } => "▣",
        Destination::RecentDestination { .. } => "◷",
        Destination::SavedSnippet { .. } => "✎",
        Destination::Action(_) => "ϟ",
    };
    let mut item_row = row()
        .key(key)
        .role("option")
        .w_full()
        .h(36.0)
        .center_y()
        .gap(10.0)
        .pl(14.0)
        .pr(14.0)
        .radius(6.0)
        .fill(if chosen {
            crate::theme::selection(kit).alpha(0.28)
        } else {
            rune::Color::TRANSPARENT
        })
        .label(if subtitle.is_empty() {
            title.clone()
        } else {
            format!("{title}, {subtitle}")
        })
        .description(if chosen {
            "Selected. Press Return to open."
        } else {
            "Press Return to open."
        });
    item_row = item_row.child(
        text(icon)
            .w(18.0)
            .center()
            .font(TextStyle::new(15.0, 500.0))
            .color(c.text_muted)
            .label(row_kind(item)),
    );
    item_row = item_row.child(
        text(title)
            .font(TextStyle::new(13.0, 470.0))
            .color(c.text_base)
            .truncate_fade()
            .grow(1.0)
            .min_w(0.0),
    );
    if let Some(chords) = item_chords(item) {
        item_row = item_row.child(
            Keybind::new(&chords)
                .variant(KeybindVariant::Ghost)
                .build(kit),
        );
    }
    item_row
        .on_hover_change(move |host: &mut H, inside, _| {
            if inside {
                let count = host.palette_results().items.len().min(RESULT_LIMIT);
                host.palette_view_state_mut()
                    .highlight
                    .hover(index as i64, count);
            }
        })
        .on_press_tx(move |host: &mut H, tx: &mut Tx| {
            let count = host.palette_results().items.len().min(RESULT_LIMIT);
            host.palette_view_state_mut()
                .highlight
                .hover(index as i64, count);
            host.palette_select(item_copy.clone(), false, tx);
        })
}

/// Catalog chords for a palette action, so the row hint cannot drift from the
/// dispatched shortcut.
fn item_chords(item: &Item) -> Option<Vec<String>> {
    let Destination::Action(action) = &item.destination else {
        return None;
    };
    crate::keybind_catalog::chord_labels(action.catalog_action()?)
}

fn item_group(item: &Item) -> Group {
    match &item.destination {
        Destination::Action(action) => action.group(),
        Destination::Connection(_)
        | Destination::Database(_)
        | Destination::LoadDatabaseCatalog { .. } => Group::Connection,
        Destination::Table(_)
        | Destination::RecentDestination { .. }
        | Destination::LoadTableCatalog(_) => Group::Table,
        Destination::SavedSnippet { .. } => Group::Query,
        Destination::Tab { .. } => Group::Navigate,
    }
}

fn group_header(group: Group, index: usize, kit: &Kit) -> El {
    row()
        .key(format!("command-palette-group-{}-{index}", group.slug()))
        .w_full()
        .h(20.0)
        .center_y()
        .px(14.0)
        .child(
            text(group.label())
                .font(TextStyle::new(10.0, 640.0))
                .color(kit.c.text_faint)
                .label(group.label()),
        )
}

fn empty_state<H: CommandPaletteHost>(host: &H, layer: &Layer, kit: &Kit) -> El {
    let c = &kit.c;
    let state = if host.palette_loading() {
        text("◌  Loading catalog…").color(c.text_muted)
    } else if let Some(error) = host.palette_error() {
        col()
            .w_full()
            .center()
            .gap(8.0)
            .child(
                text(error)
                    .color(c.danger.fg)
                    .label("Catalog loading failed"),
            )
            .child(
                Button::new("Retry")
                    .variant(ButtonVariant::Neutral)
                    .on_press(|host: &mut H| host.palette_refresh())
                    .build(kit),
            )
    } else {
        text(empty_message(layer)).color(c.text_muted)
    };
    col()
        .key("command-palette-empty")
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .child(state)
}

fn empty_message(layer: &Layer) -> String {
    match layer {
        Layer::Default => "No recent destinations or open tabs yet".into(),
        Layer::Connections => "No connections found".into(),
        Layer::RecentTables => "No recent tables yet — open a table and it will appear here".into(),
        Layer::BrowseDatabases { .. } | Layer::Databases => "No databases match".into(),
        Layer::BrowseTables { database } | Layer::Tables { database } => {
            format!("No tables match {}", database.name)
        }
        Layer::Actions => "No matching action".into(),
        Layer::Objects => "No objects match".into(),
    }
}

fn layer_hint(layer: &Layer) -> String {
    match layer {
        Layer::Default => "Browse a table, type db: for databases, > for actions".into(),
        Layer::Connections => "Search connections — Enter chooses one".into(),
        Layer::BrowseDatabases { .. } => "Search cached databases — Enter chooses one".into(),
        Layer::BrowseTables { database } => {
            format!("Search cached tables in {}", database.name)
        }
        Layer::RecentTables => "Search recently visited tables — Enter reopens in a new tab".into(),
        Layer::Databases => "Search databases — Enter opens its tables".into(),
        Layer::Tables { database } => format!("Tables in {}", database.name),
        Layer::Actions => "Run an action".into(),
        Layer::Objects => "Search objects — Enter opens the result".into(),
    }
}

fn row_key(id: &str, occurrence: usize) -> String {
    format!("command-palette-result:{}:{occurrence}", id.len()) + id
}

/// The key each visible result row gets, in list order. The highlighted row's
/// key is the search field's active descendant, so both must agree.
fn result_row_keys(items: &[Item]) -> Vec<String> {
    let mut occurrences: HashMap<&str, usize> = HashMap::new();
    items
        .iter()
        .map(|item| {
            let occurrence = occurrences.entry(item.id.as_str()).or_default();
            let key = row_key(&item.id, *occurrence);
            *occurrence += 1;
            key
        })
        .collect()
}

fn row_kind(item: &Item) -> &'static str {
    match &item.destination {
        Destination::Table(_) => "Table",
        Destination::Database(_) => "Database",
        Destination::Connection(_) => "Connection",
        Destination::LoadDatabaseCatalog { .. } | Destination::LoadTableCatalog(_) => {
            "Load catalog"
        }
        Destination::Tab { .. } => "Open tab",
        Destination::RecentDestination { .. } => "Recent table",
        Destination::SavedSnippet { .. } => "Saved snippet",
        Destination::Action(_) => "Action",
    }
}

fn key_hint(key: &str, meaning: &str, kit: &Kit) -> El {
    row()
        .gap(4.0)
        .child(
            text(key)
                .font(TextStyle::new(10.0, 550.0))
                .color(kit.c.text_muted)
                .padding(3.0)
                .radius(4.0)
                .fill(kit.c.layer_02)
                .label(key),
        )
        .child(
            text(meaning)
                .font(TextStyle::new(10.0, 430.0))
                .color(kit.c.text_faint),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_palette::{Action, Database};

    #[test]
    fn duplicate_ids_get_distinct_occurrence_keys() {
        assert_ne!(row_key("same", 0), row_key("same", 1));
        assert_ne!(row_key("same", 0), row_key("other", 0));
    }

    #[test]
    fn navigation_wraps_and_hover_does_not_request_scrolling() {
        let mut highlight = PaletteHighlight::default();
        highlight.move_by(-1, 3);
        assert_eq!(highlight.index, 2);
        assert!(highlight.should_scroll);
        highlight.hover(1, 3);
        assert_eq!(highlight.index, 1);
        assert!(!highlight.should_scroll);
        highlight.move_by(1, 0);
        assert_eq!(highlight.index, 1);
    }

    #[test]
    fn keyboard_intents_preserve_text_editing_and_map_palette_commands() {
        let plain = rune::Mods::default();
        assert_eq!(key_intent(&Key::Down, true, &plain), Some(PaletteKey::Down));
        assert_eq!(key_intent(&Key::Up, true, &plain), Some(PaletteKey::Up));
        assert_eq!(
            key_intent(&Key::Enter, true, &plain),
            Some(PaletteKey::Select)
        );
        assert_eq!(
            key_intent(&Key::Tab, true, &plain),
            Some(PaletteKey::KeepOpen)
        );
        assert_eq!(
            key_intent(&Key::Escape, false, &plain),
            Some(PaletteKey::Dismiss)
        );
        assert_eq!(
            key_intent(&Key::Backspace, true, &plain),
            Some(PaletteKey::Back)
        );
        assert_eq!(key_intent(&Key::Backspace, false, &plain), None);
        assert_eq!(key_intent(&Key::Text("x".into()), false, &plain), None);
    }

    #[test]
    fn palette_layer_keys_ignore_modified_forms() {
        let shift = rune::Mods {
            shift: true,
            ..Default::default()
        };
        let ctrl = rune::Mods {
            ctrl: true,
            ..Default::default()
        };
        let cmd = rune::Mods {
            cmd: true,
            ..Default::default()
        };
        for mods in [shift, ctrl, cmd] {
            assert_eq!(key_intent(&Key::Enter, true, &mods), None);
            assert_eq!(key_intent(&Key::Tab, true, &mods), None);
            assert_eq!(key_intent(&Key::Backspace, true, &mods), None);
        }
        // Arrow traversal and Escape keep their unmodified behavior.
        assert_eq!(key_intent(&Key::Down, true, &shift), Some(PaletteKey::Down));
        assert_eq!(key_intent(&Key::Up, true, &ctrl), Some(PaletteKey::Up));
        assert_eq!(
            key_intent(&Key::Escape, false, &cmd),
            Some(PaletteKey::Dismiss)
        );
    }

    #[test]
    fn empty_copy_and_title_helpers_are_accessible() {
        assert_eq!(empty_message(&Layer::Actions), "No matching action");
        let item = Item::action(Action::NewTab);
        assert_eq!(row_kind(&item), "Action");
        assert_eq!(RESULT_LIMIT, 50);
        let _database = Database {
            profile_id: "p".into(),
            name: "tenant".into(),
        };
    }

    #[test]
    fn saved_snippet_row_renders_with_the_existing_row_style() {
        let snippet = Item {
            id: "snippet:s1".into(),
            title: "Slow orders".into(),
            subtitle: Some("Saved snippet".into()),
            destination: Destination::SavedSnippet {
                id: "s1".into(),
                name: "Slow orders".into(),
                sql: "SELECT 1".into(),
            },
            recency_rank: None,
            frequency: None,
            search_text: None,
        };
        assert_eq!(row_kind(&snippet), "Saved snippet");
        let host = TestHost {
            ui: CommandPaletteViewState::default(),
            layer: Layer::Default,
            results: RankedResults {
                items: vec![snippet],
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: false,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|element| element.text.as_deref() == Some("Slow orders")));
        assert!(elements
            .iter()
            .any(|element| element.text.as_deref() == Some("✎")));
    }

    #[test]
    fn faded_result_row_overflow_stays_bounded_and_remains_selectable() {
        let long_title = "an_extremely_long_command_title_that_cannot_fit_one_palette_row";
        let long_subtitle = "an_even_longer_subtitle_that_also_cannot_fit_the_same_row";
        let item = Item {
            id: "long:1".into(),
            title: long_title.into(),
            subtitle: Some(long_subtitle.into()),
            destination: Destination::Action(Action::NewTab),
            recency_rank: None,
            frequency: None,
            search_text: None,
        };
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut ui = CommandPaletteViewState::default();
            ui.query.focused = true;
            let host = TestHost {
                ui,
                layer: Layer::Default,
                results: RankedResults {
                    items: vec![item.clone()],
                    is_truncated: false,
                },
                selected: vec![],
                dismissed: false,
                back_handled: false,
                query_changed_calls: 0,
            };
            let mut runtime = rune::Runtime::new(
                host,
                |host, cx| view(host, cx, &Kit::neutral(true)),
                size,
                rune::Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let row_rect = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(&row_key("long:1", 0)))
                .unwrap()
                .rect;
            // Rows are single line now: the title is the only visible text, and
            // the subtitle stays reachable through the row's accessibility label.
            let element = elements
                .iter()
                .find(|e| e.text.as_deref() == Some(long_title))
                .expect("a faded palette row keeps its whole title");
            assert!(
                element.rect[0] >= row_rect[0] - 0.1
                    && element.rect[0] + element.rect[2] <= row_rect[0] + row_rect[2] + 0.1,
                "faded palette text escaped its row: {:?} / {:?}",
                element.rect,
                row_rect
            );
            let row_label = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(&row_key("long:1", 0)))
                .and_then(|e| e.label.as_deref())
                .expect("the row keeps an accessibility label");
            assert!(row_label.contains(long_subtitle));
            runtime.key(rune::KeyEvent {
                key: Key::Down,
                mods: Default::default(),
            });
            runtime.frame(0.1);
            runtime.key(rune::KeyEvent {
                key: Key::Enter,
                mods: Default::default(),
            });
            runtime.frame(0.2);
            assert_eq!(
                runtime.state.selected,
                vec![("long:1".into(), false)],
                "a faded row must remain selectable"
            );
        }
    }

    #[test]
    fn stale_highlight_is_clamped_after_results_shrink_and_enter_selects_the_last_row() {
        let items = (0..5)
            .map(|index| Item {
                id: format!("action:{index}"),
                title: format!("Row {index}"),
                subtitle: None,
                destination: Destination::Action(Action::NewTab),
                recency_rank: None,
                frequency: None,
                search_text: None,
            })
            .collect();
        let mut ui = CommandPaletteViewState::default();
        ui.query.focused = true;
        ui.highlight = PaletteHighlight::new(20);
        let host = TestHost {
            ui,
            layer: Layer::Actions,
            results: RankedResults {
                items,
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: false,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert_eq!(runtime.state.ui.highlight.index, 20);
        runtime.key(rune::KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert_eq!(runtime.state.ui.highlight.index, 4);
        assert_eq!(runtime.state.selected, vec![("action:4".into(), false)]);
    }

    struct TestHost {
        ui: CommandPaletteViewState,
        layer: Layer,
        results: RankedResults,
        selected: Vec<(String, bool)>,
        dismissed: bool,
        back_handled: bool,
        query_changed_calls: usize,
    }

    impl CommandPaletteHost for TestHost {
        fn palette_view_state(&self) -> &CommandPaletteViewState {
            &self.ui
        }
        fn palette_view_state_mut(&mut self) -> &mut CommandPaletteViewState {
            &mut self.ui
        }
        fn palette_layer(&self) -> &Layer {
            &self.layer
        }
        fn palette_results(&self) -> &RankedResults {
            &self.results
        }
        fn palette_loading(&self) -> bool {
            false
        }
        fn palette_error(&self) -> Option<&str> {
            None
        }
        fn palette_query_changed(&mut self) {
            self.ui.highlight.reset();
            self.query_changed_calls += 1;
        }
        fn palette_select(&mut self, item: Item, keep_open: bool, _: &mut Tx) {
            self.selected.push((item.id, keep_open));
        }
        fn palette_back(&mut self) -> bool {
            self.back_handled
        }
        fn palette_dismiss(&mut self) {
            self.dismissed = true;
        }
        fn palette_refresh(&mut self) {}
    }

    fn a11y_node<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if node.get("key").and_then(|value| value.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(|children| children.as_array())
            .and_then(|children| children.iter().find_map(|child| a11y_node(child, key)))
    }

    fn active_descendant(node: &serde_json::Value) -> Option<String> {
        if let Some(active) = node.get("activeDescendant") {
            return active.as_str().map(str::to_owned);
        }
        node.get("children")
            .and_then(|children| children.as_array())
            .and_then(|children| children.iter().find_map(active_descendant))
    }

    #[test]
    fn results_are_a_listbox_and_the_highlight_is_the_active_descendant() {
        let items = (0..3)
            .map(|index| Item {
                id: format!("action:{index}"),
                title: format!("Row {index}"),
                subtitle: None,
                destination: Destination::Action(Action::NewTab),
                recency_rank: None,
                frequency: None,
                search_text: None,
            })
            .collect();
        let mut ui = CommandPaletteViewState::default();
        ui.query.focused = true;
        let host = TestHost {
            ui,
            layer: Layer::Actions,
            results: RankedResults {
                items,
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: false,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let tree = runtime.accessibility_json();
        let list = a11y_node(&tree, LIST_KEY).expect("results list");
        assert_eq!(list["role"], "list-box");
        let first = a11y_node(&tree, &row_key("action:0", 0)).expect("first row");
        assert_eq!(first["role"], "list-box-option");
        assert_eq!(
            active_descendant(&tree).as_deref(),
            Some(row_key("action:0", 0).as_str())
        );

        runtime.key(rune::KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        runtime.frame(0.1);

        let tree = runtime.accessibility_json();
        assert_eq!(
            active_descendant(&tree),
            Some(row_key("action:1", 0)),
            "one Down moves the active descendant to the highlighted row"
        );
    }

    #[test]
    fn every_action_with_a_catalog_chord_renders_it() {
        let items = Action::ALL
            .iter()
            .map(|action| Item::action(*action))
            .collect();
        let host = TestHost {
            ui: CommandPaletteViewState::default(),
            layer: Layer::Actions,
            results: RankedResults {
                items,
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: false,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (1280.0, 800.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let texts = elements
            .iter()
            .filter_map(|element| element.text.clone())
            .collect::<Vec<_>>();
        let mut checked = 0;
        for action in Action::ALL {
            let Some(name) = action.catalog_action() else {
                continue;
            };
            for chord in crate::keybind_catalog::chord_labels(name).unwrap() {
                assert!(
                    texts.iter().any(|text| text == &chord),
                    "{name} has catalog chord {chord} but the row does not render it"
                );
                checked += 1;
            }
        }
        assert!(checked > 0, "no catalogued palette action was checked");
        // The actions list is grouped; the first header precedes Navigate rows.
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("command-palette-group-navigate-0")));
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("command-palette-group-app-22")));
    }

    #[test]
    fn mounted_query_routes_navigation_chaining_selection_and_escape() {
        let items = vec![
            Item::action(Action::NewTab),
            Item::action(Action::OpenSettings),
        ];
        let expected = items[1].id.clone();
        let mut ui = CommandPaletteViewState::default();
        ui.query.focused = true;
        let host = TestHost {
            ui,
            layer: Layer::Actions,
            results: RankedResults {
                items,
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: false,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        for (step, key) in [Key::Down, Key::Tab, Key::Enter, Key::Escape]
            .into_iter()
            .enumerate()
        {
            runtime.key(rune::KeyEvent {
                key,
                mods: Default::default(),
            });
            runtime.frame((step + 1) as f64 * 0.1);
        }
        assert_eq!(
            runtime.state.selected,
            vec![(expected.clone(), true), (expected, false)]
        );
        assert!(runtime.state.dismissed);
    }

    #[test]
    fn backspace_on_empty_exits_layer_and_resets_highlight_when_host_handles_it() {
        let mut ui = CommandPaletteViewState::default();
        ui.query.focused = true;
        ui.highlight = PaletteHighlight::new(1);
        let host = TestHost {
            ui,
            layer: Layer::Actions,
            results: RankedResults {
                items: vec![
                    Item::action(Action::NewTab),
                    Item::action(Action::OpenSettings),
                ],
                is_truncated: false,
            },
            selected: vec![],
            dismissed: false,
            back_handled: true,
            query_changed_calls: 0,
        };
        let mut runtime = rune::Runtime::new(
            host,
            |host, cx| view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert_eq!(runtime.state.ui.highlight, PaletteHighlight::new(1));
        runtime.key(rune::KeyEvent {
            key: Key::Backspace,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert_eq!(runtime.state.ui.highlight, PaletteHighlight::default());
        assert_eq!(runtime.state.query_changed_calls, 1);
    }
}
