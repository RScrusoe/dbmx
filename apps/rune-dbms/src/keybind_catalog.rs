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
        "home" => "↖".into(),
        "end" => "↘".into(),
        "pageup" => "⇞".into(),
        "pagedown" => "⇟".into(),
        "delete" => "⌦".into(),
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
        action: "New connection",
        chords: &[Chord::cmd("n")],
        route: Route::Global,
        detail: "Open a new connection profile editor.",
        source: "main.rs",
        probe: "open_new_profile(s);",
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
        detail: "Move to the next or previous tab. While a filter field is focused, Ctrl-Shift-Tab moves to its operator instead.",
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
        action: "Cycle regions",
        chords: &[
            Chord::plain("f6"),
            Chord {
                shift: true,
                ..Chord::plain("f6")
            },
        ],
        route: Route::Global,
        detail: "Move focus between the sidebar, tab strip, filter bar, main content and row inspector; Shift+F6 goes back.",
        source: "start_view.rs",
        probe: "F6 / Shift+F6 cycle these landmark regions",
    },
    Keybind {
        action: "Move tab strip focus",
        chords: &[
            Chord::plain("left"),
            Chord::plain("right"),
            Chord::plain("home"),
            Chord::plain("end"),
        ],
        route: Route::Global,
        detail: "Walk the visible tabs while the tab strip owns focus.",
        source: "tabs_view.rs",
        probe: "Key::Left => current.checked_sub(1)",
    },
    Keybind {
        action: "Scratchpad: move entry selection",
        chords: &[Chord::plain("up"), Chord::plain("down")],
        route: Route::Global,
        detail: "Walk the scratchpad entries while the panel owns focus.",
        source: "scratchpad_view.rs",
        probe: "selected_entry_id = Some(entries[next].id);",
    },
    Keybind {
        action: "Scratchpad: open entry",
        chords: &[Chord::plain("enter")],
        route: Route::Global,
        detail: "Navigate to the selected scratchpad entry.",
        source: "scratchpad_view.rs",
        probe: "host.scratchpad_navigate(entry);",
    },
    Keybind {
        action: "Scratchpad: copy entry",
        chords: &[Chord::cmd("c")],
        route: Route::Global,
        detail: "Copy the selected scratchpad entry's value.",
        source: "scratchpad_view.rs",
        probe: "tx.copy(entry.copy_value().to_owned());",
    },
    Keybind {
        action: "Scratchpad: delete entry",
        chords: &[Chord::plain("backspace"), Chord::plain("delete")],
        route: Route::Global,
        detail: "Remove the selected scratchpad entry.",
        source: "scratchpad_view.rs",
        probe: "host.scratchpad_remove_entry(id);",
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
        action: "Find next / previous match",
        chords: &[Chord::cmd("g"), Chord::cmd_shift("g")],
        route: Route::Global,
        detail: "Step matches in the browse or SQL results find bar; the SQL editor keeps TextEdit's own Cmd-G.",
        source: "main.rs",
        probe: "fn step_find",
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
        detail: "Move from either filter value field to its operator. Context-local: while the filter field is focused this wins over tab cycling.",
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
        action: "Row inspector: walk fields",
        chords: &[
            Chord::plain("up"),
            Chord::plain("down"),
            Chord::plain("home"),
            Chord::plain("end"),
            Chord::plain("pageup"),
            Chord::plain("pagedown"),
        ],
        route: Route::TableBrowse,
        detail: "Walk the fields of the open row detail as one roving group; Page Up/Down move a screen.",
        source: "main.rs",
        probe: "fn inspector_field_key",
    },
    Keybind {
        action: "Row inspector: act on field",
        chords: &[
            Chord::plain("enter"),
            Chord::plain("space"),
            Chord::cmd("c"),
        ],
        route: Route::TableBrowse,
        detail: "Enter copies the field (loading a truncated value), Space expands or collapses JSON, Cmd-C copies.",
        source: "main.rs",
        probe: "rune::Key::Text(typed) if typed == \" \"",
    },
    Keybind {
        action: "Focus row inspector filter",
        chords: &[Chord::cmd_shift("i")],
        route: Route::TableBrowse,
        detail: "Jump from the browse surface to the row detail's column filter.",
        source: "main.rs",
        probe: "tx.focus(\"row-inspector-filter\", false);",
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
        action: "Move column cursor",
        chords: &[Chord::plain("left"), Chord::plain("right")],
        route: Route::TableBrowse,
        detail: "In the browse or SQL result grid, walk the focused column; its header is marked.",
        source: "grid.rs",
        probe: "fn column_cursor_arrows",
    },
    Keybind {
        action: "Open cursor cell",
        chords: &[Chord::plain("enter")],
        route: Route::TableBrowse,
        detail: "Open the cell under the column cursor in the browse or SQL result grid.",
        source: "grid.rs",
        probe: "let column = cell_column_for_row(state.grid_state(), row)",
    },
    Keybind {
        action: "Copy cursor cell",
        chords: &[Chord {
            alt: true,
            ..Chord::cmd("c")
        }],
        route: Route::TableBrowse,
        detail: "Copy the value under the column cursor; Cmd-C still copies the selected rows.",
        source: "main.rs",
        probe: "fn copy_grid_cursor_cell",
    },
    Keybind {
        action: "Last page",
        chords: &[Chord::cmd_shift("right")],
        route: Route::TableBrowse,
        detail: "Jump to the final page when an exact row count is known.",
        source: "main.rs",
        probe: "last_page(s);",
    },
    Keybind {
        action: "Copy query",
        chords: &[Chord::cmd_shift("c")],
        route: Route::TableBrowse,
        detail: "Copy the SQL behind the current browse page; scoped to the grid.",
        source: "main.rs",
        probe: "copy_current_view_sql(s, tx);",
    },
    Keybind {
        action: "Extend grid selection",
        chords: &[
            Chord {
                shift: true,
                ..Chord::plain("up")
            },
            Chord {
                shift: true,
                ..Chord::plain("down")
            },
        ],
        route: Route::TableBrowse,
        detail: "Extend the row selection with the keyboard in the browse or SQL result grid.",
        source: "grid.rs",
        probe: "multi_select(true)",
    },
    Keybind {
        action: "Select all grid rows",
        chords: &[Chord::cmd("a")],
        route: Route::TableBrowse,
        detail: "Select every row on the current page of the browse or SQL result grid.",
        source: "grid.rs",
        probe: "multi_select(true)",
    },
    Keybind {
        action: "Grid page keys",
        chords: &[
            Chord::plain("home"),
            Chord::plain("end"),
            Chord::plain("pageup"),
            Chord::plain("pagedown"),
        ],
        route: Route::TableBrowse,
        detail: "Jump to the first or last row, or move one viewport at a time.",
        source: "grid.rs",
        probe: "multi_select(true)",
    },
    Keybind {
        action: "Collapse grid selection",
        chords: &[Chord::plain("escape")],
        route: Route::TableBrowse,
        detail: "Collapse a multi-row selection back to the cursor row.",
        source: "grid.rs",
        probe: "multi_select(true)",
    },
    Keybind {
        action: "Move table selection",
        chords: &[
            Chord::plain("up"),
            Chord::plain("down"),
            Chord::plain("home"),
            Chord::plain("end"),
            Chord::plain("pageup"),
            Chord::plain("pagedown"),
        ],
        route: Route::TableBrowse,
        detail: "Walk the table sidebar list; Home and End jump to its ends and Page Up/Down move a screen.",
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
        action: "Previous table",
        chords: &[Chord {
            alt: true,
            ..Chord::plain("up")
        }],
        route: Route::TableBrowse,
        detail: "Context-local: in the browse grid, step back one table in the sidebar list. The SQL editor keeps Option-Up for moving its line.",
        source: "table_sidebar_navigation.rs",
        probe: "fn grid_table_chord",
    },
    Keybind {
        action: "Next table",
        chords: &[Chord {
            alt: true,
            ..Chord::plain("down")
        }],
        route: Route::TableBrowse,
        detail: "Context-local: in the browse grid, step forward one table in the sidebar list. A filter value keeps Option-Down for its operator list.",
        source: "table_sidebar_navigation.rs",
        probe: "fn grid_table_chord",
    },
    Keybind {
        action: "Quick table jump",
        chords: &[Chord::cmd("p")],
        route: Route::TableBrowse,
        detail: "Open the command palette on this database's tables.",
        source: "main.rs",
        probe: "show_table_palette(s)",
    },
    Keybind {
        action: "Table sidebar: row menu",
        chords: &[
            Chord::plain("menu"),
            Chord {
                shift: true,
                ..Chord::plain("f10")
            },
        ],
        route: Route::TableBrowse,
        detail: "Open the highlighted table's menu (pin, export, rename, copy SQL) from the focused list.",
        source: "table_sidebar_navigation.rs",
        probe: "fn handle_list_key",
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
        detail: "Run the selected SQL when there is one, else the statement at the caret, with focus in the SQL editor or anywhere in the SQL console.",
        source: "query_view.rs",
        probe: "fn console_chord",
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
    Keybind {
        action: "Explain statement",
        chords: &[Chord {
            alt: true,
            ..Chord::cmd("enter")
        }],
        route: Route::SqlConsole,
        detail: "Build the query plan for the statement at the caret without running it.",
        source: "query_view.rs",
        probe: "run_explain(host);",
    },
    Keybind {
        action: "Run file",
        chords: &[Chord::cmd_shift("enter")],
        route: Route::SqlConsole,
        detail: "Run every statement in the editor draft.",
        source: "query_view.rs",
        probe: "run(host, StatementSelection::All);",
    },
    Keybind {
        action: "Go to line",
        chords: &[Chord::ctrl("g")],
        route: Route::SqlConsole,
        detail: "Focus the go-to-line field for the SQL editor.",
        source: "query_view.rs",
        probe: "focus_goto_line(host);",
    },
    Keybind {
        action: "Toggle SQL comment",
        chords: &[Chord::cmd("/")],
        route: Route::SqlConsole,
        detail: "Comment or uncomment the line under the caret.",
        source: "query_view.rs",
        probe: "toggle_sql_comment(&editor.text",
    },
    Keybind {
        action: "Indent / outdent lines",
        chords: &[Chord::cmd("]"), Chord::cmd("[")],
        route: Route::SqlConsole,
        detail: "Shift the selected lines right (⌘]) or left (⌘[) by four spaces.",
        source: "query_view.rs",
        probe: "fn indent_sql",
    },
    Keybind {
        action: "Move line up / down",
        chords: &[
            Chord {
                alt: true,
                ..Chord::plain("up")
            },
            Chord {
                alt: true,
                ..Chord::plain("down")
            },
        ],
        route: Route::SqlConsole,
        detail: "Move the caret line past its neighbour in the SQL editor.",
        source: "query_view.rs",
        probe: "move_sql_line(&editor.text",
    },
    Keybind {
        action: "Duplicate line up / down",
        chords: &[
            Chord {
                alt: true,
                shift: true,
                ..Chord::plain("up")
            },
            Chord {
                alt: true,
                shift: true,
                ..Chord::plain("down")
            },
        ],
        route: Route::SqlConsole,
        detail: "Copy the caret line above or below itself.",
        source: "query_view.rs",
        probe: "move_sql_line(&editor.text",
    },
    Keybind {
        action: "Cut SQL editor text",
        chords: &[Chord::cmd("x")],
        route: Route::SqlConsole,
        detail: "Cut the editor selection to the clipboard.",
        source: "query_view.rs",
        probe: "fn copy_or_cut_sql",
    },
    Keybind {
        action: "Undo SQL edit",
        chords: &[Chord::cmd("z")],
        route: Route::SqlConsole,
        detail: "Step back through editor edits in one undo group.",
        source: "query_view.rs",
        probe: "fn replace_editor_text_undoable",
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
    Keybind {
        action: "Connection menu: edit",
        chords: &[Chord::cmd("e")],
        route: Route::Modals,
        detail: "Menu-scoped: only while the connection context menu is open.",
        source: "profile_actions_host.rs",
        probe: "fn menu_shortcut",
    },
    Keybind {
        action: "Connection menu: duplicate",
        chords: &[Chord::cmd_shift("d")],
        route: Route::Modals,
        detail: "Menu-scoped: only while the connection context menu is open.",
        source: "profile_actions_host.rs",
        probe: "fn menu_shortcut",
    },
    Keybind {
        action: "Connection menu: reconnect",
        chords: &[Chord::cmd("r")],
        route: Route::Modals,
        detail: "Menu-scoped: only while the connection context menu is open.",
        source: "profile_actions_host.rs",
        probe: "fn menu_shortcut",
    },
    Keybind {
        action: "Connection menu: delete (armed)",
        chords: &[Chord::cmd("backspace")],
        route: Route::Modals,
        detail: "Menu-scoped: only while the connection context menu is open; the first press arms, the second confirms.",
        source: "profile_actions_host.rs",
        probe: "fn menu_shortcut",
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
            "scratchpad_view.rs" => include_str!("scratchpad_view.rs"),
            "profile_actions_host.rs" => include_str!("profile_actions_host.rs"),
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
                    .all(|entry| entry.action == action || entry.detail.starts_with("Menu-scoped")),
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

    #[test]
    fn every_audited_dispatch_chord_is_catalogued() {
        // Reverse drift: the chord each dispatch site handles must have a
        // catalog entry. The probe pins the site, so a change there fails here
        // until the catalog and this audit move together.
        let audit: &[(&str, &str, Chord)] = &[
            // SQL editor and console-wide chords.
            (
                "query_view.rs",
                "run_explain(host);",
                Chord {
                    alt: true,
                    ..Chord::cmd("enter")
                },
            ),
            ("query_view.rs", "focus_goto_line(host);", Chord::ctrl("g")),
            ("main.rs", "fn step_find", Chord::cmd("g")),
            ("main.rs", "fn step_find", Chord::cmd_shift("g")),
            (
                "query_view.rs",
                "run(host, StatementSelection::All);",
                Chord::cmd_shift("enter"),
            ),
            ("query_view.rs", "run_selection(host);", Chord::cmd("enter")),
            (
                "query_view.rs",
                "toggle_sql_comment(&editor.text",
                Chord::cmd("/"),
            ),
            (
                "query_view.rs",
                "move_sql_line(&editor.text",
                Chord {
                    alt: true,
                    ..Chord::plain("up")
                },
            ),
            (
                "query_view.rs",
                "move_sql_line(&editor.text",
                Chord {
                    alt: true,
                    shift: true,
                    ..Chord::plain("down")
                },
            ),
            ("query_view.rs", "fn copy_or_cut_sql", Chord::cmd("x")),
            (
                "query_view.rs",
                "fn replace_editor_text_undoable",
                Chord::cmd("z"),
            ),
            ("query_view.rs", "fn indent_sql", Chord::cmd("]")),
            ("query_view.rs", "fn indent_sql", Chord::cmd("[")),
            // Browse and query grids.
            ("grid.rs", "fn column_cursor_arrows", Chord::plain("left")),
            ("grid.rs", "fn column_cursor_arrows", Chord::plain("right")),
            (
                "grid.rs",
                "let column = cell_column_for_row(state.grid_state(), row)",
                Chord::plain("enter"),
            ),
            (
                "main.rs",
                "fn copy_grid_cursor_cell",
                Chord {
                    alt: true,
                    ..Chord::cmd("c")
                },
            ),
            (
                "grid.rs",
                "multi_select(true)",
                Chord {
                    shift: true,
                    ..Chord::plain("up")
                },
            ),
            (
                "grid.rs",
                "multi_select(true)",
                Chord {
                    shift: true,
                    ..Chord::plain("down")
                },
            ),
            ("grid.rs", "multi_select(true)", Chord::cmd("a")),
            ("grid.rs", "multi_select(true)", Chord::plain("home")),
            ("grid.rs", "multi_select(true)", Chord::plain("end")),
            ("grid.rs", "multi_select(true)", Chord::plain("pageup")),
            ("grid.rs", "multi_select(true)", Chord::plain("pagedown")),
            ("grid.rs", "multi_select(true)", Chord::plain("escape")),
            // Quick table switching stays off the fields that claim these chords.
            (
                "table_sidebar_navigation.rs",
                "fn grid_table_chord",
                Chord {
                    alt: true,
                    ..Chord::plain("up")
                },
            ),
            (
                "table_sidebar_navigation.rs",
                "fn grid_table_chord",
                Chord {
                    alt: true,
                    ..Chord::plain("down")
                },
            ),
            ("main.rs", "show_table_palette(s)", Chord::cmd("p")),
            ("main.rs", "open_new_profile(s);", Chord::cmd("n")),
            // Tabs and scratchpad.
            (
                "tabs_view.rs",
                "Key::Left => current.checked_sub(1)",
                Chord::plain("left"),
            ),
            (
                "tabs_view.rs",
                "Key::Right => (current + 1 < items.len())",
                Chord::plain("right"),
            ),
            ("tabs_view.rs", "Key::Home => Some(0)", Chord::plain("home")),
            (
                "tabs_view.rs",
                "Key::End => items.len().checked_sub(1)",
                Chord::plain("end"),
            ),
            (
                "scratchpad_view.rs",
                "selected_entry_id = Some(entries[next].id);",
                Chord::plain("down"),
            ),
            (
                "scratchpad_view.rs",
                "let previous = index.map_or(entries.len() - 1",
                Chord::plain("up"),
            ),
            (
                "scratchpad_view.rs",
                "host.scratchpad_navigate(entry);",
                Chord::plain("enter"),
            ),
            (
                "scratchpad_view.rs",
                "tx.copy(entry.copy_value().to_owned());",
                Chord::cmd("c"),
            ),
            (
                "scratchpad_view.rs",
                "host.scratchpad_remove_entry(id);",
                Chord::plain("delete"),
            ),
            (
                "scratchpad_view.rs",
                "host.scratchpad_remove_entry(id);",
                Chord::plain("backspace"),
            ),
            // Connection context menu (menu-scoped).
            (
                "profile_actions_host.rs",
                "fn menu_shortcut",
                Chord::cmd("e"),
            ),
            (
                "profile_actions_host.rs",
                "fn menu_shortcut",
                Chord::cmd_shift("d"),
            ),
            (
                "profile_actions_host.rs",
                "fn menu_shortcut",
                Chord::cmd("r"),
            ),
            (
                "profile_actions_host.rs",
                "fn menu_shortcut",
                Chord::cmd("backspace"),
            ),
        ];
        for (source, probe, chord) in audit {
            assert!(
                source_text(source).contains(probe),
                "audit probe {probe:?} no longer exists in {source}"
            );
            assert!(
                all().iter().any(|entry| entry.chords.contains(chord)),
                "{source} dispatches {chord:?} but CATALOG does not list it"
            );
        }
    }

    #[test]
    fn overlapping_chords_say_they_are_context_local() {
        let filter = all()
            .iter()
            .find(|entry| entry.action == "Focus filter operator")
            .expect("filter operator entry");
        assert!(filter.detail.contains("Context-local"), "{}", filter.detail);
        for action in ["Previous table", "Next table"] {
            let entry = all()
                .iter()
                .find(|entry| entry.action == action)
                .unwrap_or_else(|| panic!("missing {action}"));
            assert!(
                entry.detail.contains("Context-local"),
                "{action} shares a chord with a field: {}",
                entry.detail
            );
        }
        for action in [
            "Connection menu: edit",
            "Connection menu: duplicate",
            "Connection menu: reconnect",
            "Connection menu: delete (armed)",
        ] {
            let entry = all()
                .iter()
                .find(|entry| entry.action == action)
                .unwrap_or_else(|| panic!("missing {action}"));
            assert!(
                entry.detail.starts_with("Menu-scoped"),
                "{action}: {}",
                entry.detail
            );
        }
    }

    #[test]
    fn sql_console_run_chords_match_dispatch() {
        for (action, chord) in [
            ("Run statement", Chord::cmd("enter")),
            ("Run file", Chord::cmd_shift("enter")),
            (
                "Explain statement",
                Chord {
                    alt: true,
                    ..Chord::cmd("enter")
                },
            ),
            ("Go to line", Chord::ctrl("g")),
            ("Toggle SQL comment", Chord::cmd("/")),
            ("Indent / outdent lines", Chord::cmd("]")),
            ("Indent / outdent lines", Chord::cmd("[")),
        ] {
            assert!(
                all()
                    .iter()
                    .any(|entry| entry.action == action && entry.chords.contains(&chord)),
                "missing {action} {chord:?}"
            );
        }
    }
}
