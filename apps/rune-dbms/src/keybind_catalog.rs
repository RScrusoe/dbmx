//! Typed catalog of every keyboard shortcut the Rune app dispatches.
//!
//! This is the single source for the `?` cheat-sheet and for shortcut hints.
//! Each record carries the literal probe used by `catalog_entries_match_real_dispatch_sites`
//! to detect drift when a dispatch site changes without updating this catalog.
//!
//! Dispatch sites still hold their own key literals. Until they are migrated to
//! read from `CATALOG` directly, the drift test is the guard that keeps the two
//! from diverging silently.

/// The keyboard context-menu gesture: the Menu key, or Shift+F10.
pub fn is_context_menu_key(event: &rune::KeyEvent) -> bool {
    let m = event.mods;
    let plain = !m.cmd && !m.ctrl && !m.alt && !m.logo;
    match event.key {
        rune::Key::ContextMenu => plain,
        rune::Key::Function(10) => plain && m.shift,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    pub key: &'static str,
}

impl Chord {
    pub const fn plain(key: &'static str) -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            cmd: false,
            key,
        }
    }

    pub const fn cmd(key: &'static str) -> Self {
        Self {
            cmd: true,
            ..Self::plain(key)
        }
    }

    pub const fn cmd_shift(key: &'static str) -> Self {
        Self {
            shift: true,
            ..Self::cmd(key)
        }
    }

    pub const fn ctrl(key: &'static str) -> Self {
        Self {
            ctrl: true,
            ..Self::plain(key)
        }
    }

    pub const fn ctrl_shift(key: &'static str) -> Self {
        Self {
            ctrl: true,
            shift: true,
            ..Self::plain(key)
        }
    }

    pub fn display(self) -> String {
        let mut rendered = String::new();
        if self.cmd {
            rendered.push('⌘');
        }
        if self.shift {
            rendered.push('⇧');
        }
        if self.alt {
            rendered.push('⌥');
        }
        if self.ctrl {
            rendered.push('⌃');
        }
        rendered.push_str(&display_key(self.key));
        rendered
    }

    /// The chord as one keycap per key, in the order macOS menus show them
    /// (⌃⌥⇧⌘), for `El::help_keys`.
    pub fn keycaps(self) -> Vec<String> {
        let mut caps = Vec::with_capacity(5);
        for (held, glyph) in [
            (self.ctrl, "⌃"),
            (self.alt, "⌥"),
            (self.shift, "⇧"),
            (self.cmd, "⌘"),
        ] {
            if held {
                caps.push(glyph.to_owned());
            }
        }
        caps.push(display_key(self.key));
        caps
    }
}

fn display_key(key: &str) -> String {
    match key {
        "enter" => "↵".into(),
        "tab" => "⇥".into(),
        "escape" => "Esc".into(),
        "backspace" => "⌫".into(),
        "space" => "Space".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "right" => "→".into(),
        "left" => "←".into(),
        "-" => "−".into(),
        "f10" => "F10".into(),
        "menu" => "Menu".into(),
        single if single.len() == 1 && single.as_bytes()[0].is_ascii_alphabetic() => {
            (single.as_bytes()[0] as char)
                .to_ascii_uppercase()
                .to_string()
        }
        other => other.to_string(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum Route {
    Global,
    Diagnostics,
    TableBrowse,
    SqlConsole,
    Palette,
    Modals,
}

impl Route {
    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Diagnostics => "Diagnostics",
            Self::TableBrowse => "Table browse",
            Self::SqlConsole => "SQL console",
            Self::Palette => "Command palette",
            Self::Modals => "Dialogs & modals",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Diagnostics => "diagnostics",
            Self::TableBrowse => "table-browse",
            Self::SqlConsole => "sql-console",
            Self::Palette => "palette",
            Self::Modals => "modals",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keybind {
    pub action: &'static str,
    pub chords: &'static [Chord],
    pub route: Route,
    pub detail: &'static str,
    /// Dispatch source that must keep containing `probe`. Read by drift tests.
    #[allow(dead_code)]
    pub source: &'static str,
    #[allow(dead_code)]
    pub probe: &'static str,
}

impl Keybind {
    pub fn chord_label(&self) -> String {
        self.chords
            .iter()
            .map(|chord| chord.display())
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

pub static CATALOG: &[Keybind] = &[
    // Global
    Keybind {
        action: "Show keyboard shortcuts",
        chords: &[Chord::plain("?")],
        route: Route::Global,
        detail: "Open this read-only cheat sheet.",
        source: "cheat_sheet.rs",
        probe: "fn is_open_chord",
    },
    Keybind {
        action: "Focus latest toast",
        chords: &[Chord::cmd_shift("'")],
        route: Route::Global,
        detail: "Focus the newest toast; Tab cycles and Escape releases focus.",
        source: "main.rs",
        probe: "fn toast_focus_chord",
    },
    Keybind {
        action: "Cycle focused toasts",
        chords: &[
            Chord::plain("tab"),
            Chord {
                shift: true,
                ..Chord::plain("tab")
            },
        ],
        route: Route::Global,
        detail: "Move between focused toasts; Escape releases focus back to the app.",
        source: "toast_host.rs",
        probe: "rune::Key::Tab => state.toasts.cycle(!event.mods.shift)",
    },
    Keybind {
        action: "Command palette",
        chords: &[Chord::cmd("k")],
        route: Route::Global,
        detail: "Search cached destinations and actions.",
        source: "main.rs",
        probe: "event.is_command('k')",
    },
    Keybind {
        action: "Open database chooser",
        chords: &[Chord::cmd_shift("o")],
        route: Route::Global,
        detail: "Search this connection's databases and open one.",
        source: "main.rs",
        probe: "fn database_chooser_chord",
    },
    Keybind {
        action: "New tab",
        chords: &[Chord::cmd("t")],
        route: Route::Global,
        detail: "Open a blank workspace tab.",
        source: "main.rs",
        probe: "tabs_host::add(s)",
    },
    Keybind {
        action: "Duplicate tab",
        chords: &[Chord::cmd("d")],
        route: Route::Global,
        detail: "Copy the current tab context.",
        source: "main.rs",
        probe: "tabs_host::duplicate(s)",
    },
    Keybind {
        action: "Close tab",
        chords: &[Chord::cmd("w")],
        route: Route::Global,
        detail: "Close the active workspace tab.",
        source: "main.rs",
        probe: "tabs_host::close(s, &id, tx)",
    },
    Keybind {
        action: "Select tab 1 through 8",
        chords: &[
            Chord::cmd("1"),
            Chord::cmd("2"),
            Chord::cmd("3"),
            Chord::cmd("4"),
            Chord::cmd("5"),
            Chord::cmd("6"),
            Chord::cmd("7"),
            Chord::cmd("8"),
        ],
        route: Route::Global,
        detail: "Jump directly to one of the first eight tabs by position.",
        source: "main.rs",
        probe: "char::from(b'0' + index as u8)",
    },
    Keybind {
        action: "Cycle tabs",
        chords: &[Chord::ctrl("tab"), Chord::ctrl_shift("tab")],
        route: Route::Global,
        detail: "Move to the next or previous tab.",
        source: "main.rs",
        probe: "tabs_host::switch_by_cycle",
    },
    Keybind {
        action: "Open context menu",
        chords: &[Chord::plain("menu"), Chord { shift: true, ..Chord::plain("f10") }],
        route: Route::Global,
        detail: "Open the focused grid cell, tab or connection card menu.",
        source: "grid.rs",
        probe: "fn grid_context_menu_key",
    },
    Keybind {
        action: "Move tab",
        chords: &[Chord::cmd_shift("["), Chord::cmd_shift("]")],
        route: Route::Global,
        detail: "Move the focused tab one position left or right.",
        source: "tabs_view.rs",
        probe: "fn tab_reorder_delta",
    },
    Keybind {
        action: "Toggle scratchpad",
        chords: &[Chord::cmd_shift("y")],
        route: Route::Global,
        detail: "Show or hide the investigation scratchpad.",
        source: "main.rs",
        probe: "s.scratchpad_open = !s.scratchpad_open",
    },
    Keybind {
        action: "Toggle diagnostics",
        chords: &[Chord::cmd_shift("d")],
        route: Route::Global,
        detail: "Open or close the session query and performance trace.",
        source: "main.rs",
        probe: "open_diagnostics(s, tx);",
    },
    Keybind {
        action: "Switch route",
        chords: &[
            Chord {
                alt: true,
                ..Chord::cmd("1")
            },
            Chord {
                alt: true,
                ..Chord::cmd("2")
            },
            Chord {
                alt: true,
                ..Chord::cmd("3")
            },
        ],
        route: Route::Global,
        detail: "Jump to Browse, Query or Overview without leaving the keyboard.",
        source: "main.rs",
        probe: "fn route_shortcut",
    },
    Keybind {
        action: "Diagnostics: pause or resume",
        chords: &[Chord::cmd_shift("p")],
        route: Route::Diagnostics,
        detail: "Toggle capture while Diagnostics is open.",
        source: "diagnostics_host.rs",
        probe: "\"p\" => ShortcutIntent::TogglePause",
    },
    Keybind {
        action: "Diagnostics: clear capture",
        chords: &[Chord::cmd_shift("k")],
        route: Route::Diagnostics,
        detail: "Request clear confirmation while Diagnostics is open.",
        source: "diagnostics_host.rs",
        probe: "\"k\" => ShortcutIntent::RequestClearConfirmation",
    },
    Keybind {
        action: "Diagnostics: toggle failures",
        chords: &[Chord::cmd_shift("f")],
        route: Route::Diagnostics,
        detail: "Show only failed events while Diagnostics is open.",
        source: "diagnostics_host.rs",
        probe: "\"f\" => ShortcutIntent::ToggleFailures",
    },
    Keybind {
        action: "Diagnostics: slow only",
        chords: &[Chord::cmd_shift("s")],
        route: Route::Diagnostics,
        detail: "Show only events slower than 500 ms while Diagnostics is open.",
        source: "diagnostics_host.rs",
        probe: "\"s\" => ShortcutIntent::ToggleSlow",
    },
    Keybind {
        action: "Diagnostics: all operations",
        chords: &[Chord::cmd_shift("a")],
        route: Route::Diagnostics,
        detail: "Clear the operation filter while Diagnostics is open.",
        source: "diagnostics_host.rs",
        probe: "\"a\" => ShortcutIntent::ShowAllOperations",
    },
    Keybind {
        action: "Diagnostics: move event selection",
        chords: &[
            Chord::plain("up"),
            Chord::plain("down"),
            Chord::plain("k"),
            Chord::plain("j"),
        ],
        route: Route::Diagnostics,
        detail: "Walk the filtered timeline: Up/K is newer, Down/J is older.",
        source: "diagnostics_host.rs",
        probe: "Key::Up => move_cursor::<H>(host, false)",
    },
    Keybind {
        action: "Diagnostics: open event detail",
        chords: &[Chord::plain("enter")],
        route: Route::Diagnostics,
        detail: "Open the detail pane for the selected event.",
        source: "diagnostics_host.rs",
        probe: "Key::Enter => open_detail::<H>(host)",
    },
    Keybind {
        action: "Diagnostics: copy event SQL",
        chords: &[Chord::cmd("c")],
        route: Route::Diagnostics,
        detail: "Copy the selected event's SQL after confirmation.",
        source: "diagnostics_host.rs",
        probe: "event.is_command('c') && event.mods.cmd",
    },
    // Table browse
    Keybind {
        action: "Apply filters",
        chords: &[Chord::cmd("r")],
        route: Route::TableBrowse,
        detail: "Validate and apply the filter draft, then refetch the first page (same as Apply filters). The Refresh page button remains the explicit unchanged-filters refetch.",
        source: "main.rs",
        probe: "is_command('r')",
    },
    Keybind {
        action: "Add filter",
        chords: &[Chord::plain("/")],
        route: Route::TableBrowse,
        detail: "Expand the filter editor and focus its selected row.",
        source: "main.rs",
        probe: "rune::Key::Text(key) if key == \"/\"",
    },
    Keybind {
        action: "Toggle filter editor",
        chords: &[Chord::cmd_shift("l")],
        route: Route::TableBrowse,
        detail: "Expand the filter editor without leaving the grid.",
        source: "main.rs",
        probe: "&& event.is_command('l')",
    },
    Keybind {
        action: "Clear all filters",
        chords: &[Chord::cmd("backspace")],
        route: Route::TableBrowse,
        detail: "Drop every applied filter and refetch the first page.",
        source: "main.rs",
        probe: "matches!(event.key, rune::Key::Backspace)",
    },
    Keybind {
        action: "Find in results",
        chords: &[Chord::cmd("f")],
        route: Route::TableBrowse,
        detail: "Focus the grid find field.",
        source: "main.rs",
        probe: "is_command('f')",
    },
    Keybind {
        action: "Focus table search",
        chords: &[Chord::cmd("l")],
        route: Route::TableBrowse,
        detail: "Focus the table catalog search so arrows and Enter can choose a table.",
        source: "main.rs",
        probe: "s.table_search.focused = true",
    },
    Keybind {
        action: "Focus filter operator",
        chords: &[Chord::ctrl_shift("tab")],
        route: Route::TableBrowse,
        detail: "Move from either filter value field to its operator.",
        source: "filter_editor_view.rs",
        probe: "operator_focus_chord(event)",
    },
    Keybind {
        action: "Focus first filter value",
        chords: &[Chord::cmd_shift("f")],
        route: Route::TableBrowse,
        detail: "Jump into the first filter row's value field, skipping rows whose operator takes no value.",
        source: "main.rs",
        probe: "focus_first_filter_value(s);",
    },
    Keybind {
        action: "Open filter operator",
        chords: &[Chord { alt: true, ..Chord::plain("down") }],
        route: Route::TableBrowse,
        detail: "Open the operator list from a filter value.",
        source: "filter_editor_view.rs",
        probe: "&& open_operator(h, id, tx)",
    },
    Keybind {
        action: "Next page",
        chords: &[Chord::cmd("right")],
        route: Route::TableBrowse,
        detail: "Load the next page of the open table.",
        source: "main.rs",
        probe: "next_page(s);",
    },
    Keybind {
        action: "Previous page",
        chords: &[Chord::cmd("left")],
        route: Route::TableBrowse,
        detail: "Load the previous page of the open table.",
        source: "main.rs",
        probe: "previous_page(s);",
    },
    Keybind {
        action: "Exact count",
        chords: &[Chord::cmd_shift("e")],
        route: Route::TableBrowse,
        detail: "Measure the exact rows the active filters match, same as the count action in the status bar.",
        source: "main.rs",
        probe: "fn exact_count_chord",
    },
    Keybind {
        action: "Back / forward through table history",
        chords: &[
            Chord::ctrl("-"),
            Chord::ctrl("+"),
            Chord::cmd("["),
            Chord::cmd("]"),
        ],
        route: Route::TableBrowse,
        detail: "Step through recently visited tables.",
        source: "navigation_host.rs",
        probe: "key == \"-\" || key == \"+\"",
    },
    Keybind {
        action: "Copy selected rows",
        chords: &[Chord::cmd("c")],
        route: Route::TableBrowse,
        detail: "Copy the focused grid selection.",
        source: "main.rs",
        probe: "copy_grid_selection(s, tx)",
    },
    Keybind {
        action: "Move table selection",
        chords: &[Chord::plain("up"), Chord::plain("down")],
        route: Route::TableBrowse,
        detail: "Walk the table sidebar list.",
        source: "table_sidebar_navigation.rs",
        probe: "Key::Up | Key::Down",
    },
    Keybind {
        action: "Open highlighted table",
        chords: &[Chord::plain("enter")],
        route: Route::TableBrowse,
        detail: "Activate the selected sidebar table.",
        source: "table_sidebar_navigation.rs",
        probe: "Key::Enter",
    },
    Keybind {
        action: "Toggle row inspector",
        chords: &[Chord::plain("space"), Chord::cmd("i")],
        route: Route::TableBrowse,
        detail: "Open or close the row detail inspector for the selected row.",
        source: "main.rs",
        probe: "fn toggle_row_inspector",
    },
    // SQL console
    Keybind {
        action: "Find in SQL results",
        chords: &[Chord::cmd("f")],
        route: Route::SqlConsole,
        detail: "Open the query result find field.",
        source: "main.rs",
        probe: "open_query_find(s);",
    },
    Keybind {
        action: "Copy SQL grid selection",
        chords: &[Chord::cmd("c")],
        route: Route::SqlConsole,
        detail: "Copy the focused query-grid selection.",
        source: "main.rs",
        probe: "Some(if s.route == Route::Sql { \"query-grid\" }",
    },
    Keybind {
        action: "Run statement",
        chords: &[Chord::cmd("enter")],
        route: Route::SqlConsole,
        detail: "Run the statement at the caret, with focus in the SQL editor or anywhere in the SQL console.",
        source: "main.rs",
        probe: "run_current_statement_globally(s);",
    },
    Keybind {
        action: "Format SQL",
        chords: &[Chord::cmd_shift("f")],
        route: Route::SqlConsole,
        detail: "Format the whole draft as one undoable edit.",
        source: "query_view.rs",
        probe: "format_editor(host)",
    },
    Keybind {
        action: "Manual completion",
        chords: &[Chord::ctrl("space")],
        route: Route::SqlConsole,
        detail: "Open SQL completions explicitly.",
        source: "query_completion.rs",
        probe: "let manual = event.mods.ctrl",
    },
    Keybind {
        action: "Completion: navigate",
        chords: &[Chord::plain("up"), Chord::plain("down")],
        route: Route::SqlConsole,
        detail: "Move the completion highlight.",
        source: "query_completion.rs",
        probe: "Key::Up | Key::Down",
    },
    Keybind {
        action: "Completion: accept",
        chords: &[Chord::plain("tab"), Chord::plain("enter")],
        route: Route::SqlConsole,
        detail: "Insert the highlighted completion.",
        source: "query_completion.rs",
        probe: "Key::Tab",
    },
    Keybind {
        action: "Cancel running query",
        chords: &[Chord::plain("escape"), Chord::cmd(".")],
        route: Route::SqlConsole,
        detail: "Stop the query from anywhere in the console when no popup or panel owns the key.",
        source: "main.rs",
        probe: "fn query_cancel_ready",
    },
    Keybind {
        action: "Save snippet name",
        chords: &[Chord::plain("enter")],
        route: Route::SqlConsole,
        detail: "Commit the name in the save-as-snippet prompt.",
        source: "query_view.rs",
        probe: "commit_save_snippet(host)",
    },
    Keybind {
        action: "Cancel snippet naming",
        chords: &[Chord::plain("escape")],
        route: Route::SqlConsole,
        detail: "Back out of the save-as-snippet prompt without saving.",
        source: "query_view.rs",
        probe: "cancel_save_snippet(host)",
    },
    // Command palette
    Keybind {
        action: "Navigate results",
        chords: &[Chord::plain("up"), Chord::plain("down")],
        route: Route::Palette,
        detail: "Move the result highlight.",
        source: "command_palette_view.rs",
        probe: "Key::Down => Some(PaletteKey::Down)",
    },
    Keybind {
        action: "Select result",
        chords: &[Chord::plain("enter")],
        route: Route::Palette,
        detail: "Commit the highlighted result.",
        source: "command_palette_view.rs",
        probe: "Key::Enter => Some(PaletteKey::Select)",
    },
    Keybind {
        action: "Keep palette open",
        chords: &[Chord::plain("tab")],
        route: Route::Palette,
        detail: "Chain another palette action.",
        source: "command_palette_view.rs",
        probe: "Key::Tab => Some(PaletteKey::KeepOpen)",
    },
    Keybind {
        action: "Back a palette layer",
        chords: &[Chord::plain("backspace")],
        route: Route::Palette,
        detail: "Leave the current layer on an empty field.",
        source: "command_palette_view.rs",
        probe: "Key::Backspace if query_empty",
    },
    Keybind {
        action: "Close palette",
        chords: &[Chord::plain("escape")],
        route: Route::Palette,
        detail: "Dismiss the command palette.",
        source: "command_palette_view.rs",
        probe: "Key::Escape => Some(PaletteKey::Dismiss)",
    },
    // Dialogs & modals
    Keybind {
        action: "Dismiss topmost layer",
        chords: &[Chord::plain("escape")],
        route: Route::Modals,
        detail: "Close the highest-priority app-owned layer.",
        source: "escape_routing.rs",
        probe: "pub fn resolve",
    },
    Keybind {
        action: "Cancel a write confirmation",
        chords: &[Chord::plain("escape")],
        route: Route::Modals,
        detail: "Back out of a pending cell update.",
        source: "escape_routing.rs",
        probe: "Action::CancelWrite",
    },
    Keybind {
        action: "Close export panel",
        chords: &[Chord::plain("escape")],
        route: Route::Modals,
        detail: "Dismiss the full-table export panel.",
        source: "complete_table_export_dispatch.rs",
        probe: "rune::Key::Escape",
    },
    Keybind {
        action: "Close comparison",
        chords: &[Chord::plain("escape")],
        route: Route::Modals,
        detail: "Dismiss the cross-database comparison sheet.",
        source: "cross_tenant_compare_view.rs",
        probe: "matches!(event.key, rune::Key::Escape)",
    },
    Keybind {
        action: "Close cell editor",
        chords: &[Chord::plain("escape")],
        route: Route::Modals,
        detail: "Dismiss the full-value cell editor without saving (native Rune modal).",
        source: "main.rs",
        probe: ".modal(true, dismiss_cell_editor_modal)",
    },
    Keybind {
        action: "Insert newline in cell editor",
        chords: &[Chord::plain("enter")],
        route: Route::Modals,
        detail: "Add a line break in the full-value editor instead of submitting it.",
        source: "cell_editor_view.rs",
        probe: "insert_newline(host.cell_editor_mut())",
    },
    Keybind {
        action: "Database chooser",
        chords: &[
            Chord::plain("up"),
            Chord::plain("down"),
            Chord::plain("enter"),
        ],
        route: Route::Modals,
        detail: "Navigate and confirm a database; Escape closes.",
        source: "start_view.rs",
        probe: "fn database_chooser_key",
    },
    Keybind {
        action: "Find in cell editor",
        chords: &[Chord::cmd("f")],
        route: Route::Modals,
        detail: "Focus the full-value editor's find field while the editor owns the keyboard.",
        source: "main.rs",
        probe: "cell_editor_view::focus_find(editor);",
    },
    Keybind {
        action: "Copy cell value when unselected",
        chords: &[Chord::cmd("c")],
        route: Route::Modals,
        detail: "Copy the whole cell value when the editor has no selection; a real selection still copies only itself.",
        source: "main.rs",
        probe: "cell_editor_view::copy_all_if_unselected(editor, tx)",
    },
];

/// Keycap labels for a catalog action, or `None` when the action is unknown.
/// Views use this so a hint can never drift from the dispatched chord.
pub fn chord_labels(action: &str) -> Option<Vec<String>> {
    CATALOG
        .iter()
        .find(|entry| entry.action == action)
        .map(|entry| entry.chords.iter().map(|chord| chord.display()).collect())
}

pub fn all() -> &'static [Keybind] {
    CATALOG
}

pub fn grouped() -> Vec<(Route, Vec<&'static Keybind>)> {
    [
        Route::Global,
        Route::Diagnostics,
        Route::TableBrowse,
        Route::SqlConsole,
        Route::Palette,
        Route::Modals,
    ]
    .into_iter()
    .filter_map(|route| {
        let entries = all()
            .iter()
            .filter(|entry| entry.route == route)
            .collect::<Vec<_>>();
        (!entries.is_empty()).then_some((route, entries))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_text(file: &str) -> &'static str {
        match file {
            "main.rs" => include_str!("main.rs"),
            "navigation_host.rs" => include_str!("navigation_host.rs"),
            "diagnostics_host.rs" => include_str!("diagnostics_host.rs"),
            "table_sidebar_navigation.rs" => include_str!("table_sidebar_navigation.rs"),
            "query_view.rs" => include_str!("query_view.rs"),
            "query_completion.rs" => include_str!("query_completion.rs"),
            "command_palette_view.rs" => include_str!("command_palette_view.rs"),
            "complete_table_export_dispatch.rs" => {
                include_str!("complete_table_export_dispatch.rs")
            }
            "start_view.rs" => include_str!("start_view.rs"),
            "escape_routing.rs" => include_str!("escape_routing.rs"),
            "cheat_sheet.rs" => include_str!("cheat_sheet.rs"),
            "cross_tenant_compare_view.rs" => include_str!("cross_tenant_compare_view.rs"),
            "toast_host.rs" => include_str!("toast_host.rs"),
            "cell_editor_view.rs" => include_str!("cell_editor_view.rs"),
            "filter_editor_view.rs" => include_str!("filter_editor_view.rs"),
            "grid.rs" => include_str!("grid.rs"),
            "tabs_view.rs" => include_str!("tabs_view.rs"),
            other => panic!("catalog references unknown source file: {other}"),
        }
    }

    #[test]
    fn catalog_covers_the_major_shortcuts() {
        let actions = all().iter().map(|entry| entry.action).collect::<Vec<_>>();
        for expected in [
            "Show keyboard shortcuts",
            "Focus latest toast",
            "Command palette",
            "New tab",
            "Duplicate tab",
            "Close tab",
            "Toggle scratchpad",
            "Apply filters",
            "Find in results",
            "Copy selected rows",
            "Run statement",
            "Format SQL",
            "Select result",
            "Dismiss topmost layer",
            "Cycle focused toasts",
            "Save snippet name",
            "Close comparison",
            "Close cell editor",
        ] {
            assert!(actions.contains(&expected), "catalog missing {expected}");
        }
        assert!(all().len() >= 25);
    }

    #[test]
    fn sql_console_find_and_grid_copy_are_catalogued() {
        let find = all()
            .iter()
            .find(|entry| entry.action == "Find in SQL results")
            .expect("Cmd+F query find must be in CATALOG");
        assert_eq!(find.route, Route::SqlConsole);
        assert_eq!(find.chords.first(), Some(&Chord::cmd("f")));

        let copy = all()
            .iter()
            .find(|entry| entry.action == "Copy SQL grid selection")
            .expect("Cmd+C query-grid copy must be in CATALOG");
        assert_eq!(copy.route, Route::SqlConsole);
        assert_eq!(copy.chords.first(), Some(&Chord::cmd("c")));
    }

    #[test]
    fn browse_paging_and_exact_count_chords_are_catalogued_once() {
        for (action, chord) in [
            ("Apply filters", Chord::cmd("r")),
            ("Next page", Chord::cmd("right")),
            ("Previous page", Chord::cmd("left")),
            ("Exact count", Chord::cmd_shift("e")),
        ] {
            let matches = all()
                .iter()
                .filter(|entry| entry.action == action && entry.chords.contains(&chord))
                .collect::<Vec<_>>();
            assert_eq!(
                matches.len(),
                1,
                "{action} {chord:?} must appear exactly once"
            );
            assert_eq!(matches[0].route, Route::TableBrowse);
            assert!(
                all()
                    .iter()
                    .filter(|entry| entry.chords.contains(&chord))
                    .all(|entry| entry.action == action),
                "{chord:?} is claimed by another action"
            );
        }
    }

    #[test]
    fn all_eight_tab_positions_are_documented() {
        let tabs = all()
            .iter()
            .find(|entry| entry.action == "Select tab 1 through 8")
            .expect("tab selection must be in CATALOG");
        for key in ["1", "2", "3", "4", "5", "6", "7", "8"] {
            assert!(
                tabs.chords.contains(&Chord::cmd(key)),
                "Cmd+{key} must be documented: {:?}",
                tabs.chords
            );
        }
        assert_eq!(tabs.chords.len(), 8);
    }

    #[test]
    fn grouping_is_ordered_complete_and_route_pure() {
        let groups = grouped();
        let expected = [
            Route::Global,
            Route::Diagnostics,
            Route::TableBrowse,
            Route::SqlConsole,
            Route::Palette,
            Route::Modals,
        ];
        assert_eq!(groups.len(), expected.len());
        let mut total = 0;
        for ((route, entries), wanted) in groups.iter().zip(expected) {
            assert_eq!(*route, wanted);
            assert!(!entries.is_empty());
            assert!(entries.iter().all(|entry| entry.route == *route));
            total += entries.len();
        }
        assert_eq!(total, all().len());
    }

    #[test]
    fn catalog_entries_match_real_dispatch_sites() {
        for entry in all() {
            assert!(
                !entry.probe.is_empty(),
                "missing probe for {}",
                entry.action
            );
            let source = source_text(entry.source);
            assert!(
                source.contains(entry.probe),
                "drift: {}: no longer contains {:?} for {:?}",
                entry.source,
                entry.probe,
                entry.action
            );
        }
    }

    #[test]
    fn every_route_has_at_least_one_documented_shortcut() {
        for route in [
            Route::Global,
            Route::Diagnostics,
            Route::TableBrowse,
            Route::SqlConsole,
            Route::Palette,
            Route::Modals,
        ] {
            assert!(
                all().iter().any(|entry| entry.route == route),
                "route {} has no catalog entry",
                route.key()
            );
        }
    }

    #[test]
    fn every_catalog_action_is_unique() {
        let mut actions = std::collections::HashSet::new();
        for entry in all() {
            assert!(
                actions.insert(entry.action),
                "duplicate catalog action: {}",
                entry.action
            );
        }
    }

    #[test]
    fn context_menu_gesture_is_the_menu_key_or_shift_f10() {
        let event = |key, mods| rune::KeyEvent { key, mods };
        assert!(is_context_menu_key(&event(
            rune::Key::ContextMenu,
            rune::Mods::default()
        )));
        assert!(is_context_menu_key(&event(
            rune::Key::Function(10),
            rune::Mods {
                shift: true,
                ..rune::Mods::default()
            }
        )));
        assert!(!is_context_menu_key(&event(
            rune::Key::Function(10),
            rune::Mods::default()
        )));
        assert!(!is_context_menu_key(&event(
            rune::Key::ContextMenu,
            rune::Mods {
                cmd: true,
                ..rune::Mods::default()
            }
        )));
    }

    #[test]
    fn chord_display_uses_mac_glyphs() {
        assert_eq!(Chord::cmd("k").display(), "⌘K");
        assert_eq!(Chord::cmd_shift("d").display(), "⌘⇧D");
        assert_eq!(Chord::ctrl("tab").display(), "⌃⇥");
        assert_eq!(Chord::ctrl("-").display(), "⌃−");
        assert_eq!(Chord::plain("enter").display(), "↵");
        assert_eq!(Chord::plain("escape").display(), "Esc");
        assert_eq!(Chord::plain("?").display(), "?");
    }

    #[test]
    fn chord_keycaps_split_modifiers_in_menu_order() {
        assert_eq!(Chord::cmd("f").keycaps(), ["⌘", "F"]);
        assert_eq!(Chord::cmd_shift("y").keycaps(), ["⇧", "⌘", "Y"]);
        assert_eq!(
            Chord {
                ctrl: true,
                alt: true,
                ..Chord::cmd("k")
            }
            .keycaps(),
            ["⌃", "⌥", "⌘", "K"]
        );
        assert_eq!(Chord::plain("escape").keycaps(), ["Esc"]);
    }
}
