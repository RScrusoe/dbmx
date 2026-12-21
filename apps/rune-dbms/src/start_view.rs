//! Faithful port of Swift's Connections / Quick Connect startup composition.
use crate::popup_guard::GuardedModal;
use crate::*;
use std::hash::Hash;

pub(super) fn open_database_chooser(s: &mut State, tx: &mut rune::Tx) {
    crate::popup_guard::opened(tx);
    s.database_select_open = true;
    s.database_search.focused = true;
    s.database_chooser_highlight = s.database.clone();
}

/// Access mode belongs to the data routes; Settings and Diagnostics are not
/// browsing a tenant database.
fn access_mode_is_on_route(route: Route) -> bool {
    matches!(route, Route::Browse | Route::Overview | Route::Sql)
}

pub(super) fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = &app_kit(s, cx.system_dark());
    let background = crate::theme::surface::content(k);
    let side_background = crate::theme::surface::sidebar(k);
    let mut overlays = Vec::new();
    let columns = cx
        .layout_with("start-main-pane", |rect| {
            connections::columns_for_pane_width(rect[2])
        })
        .unwrap_or(3);
    let window_width = cx.layout_with("start-shell", |rect| rect[2]);
    let sidebar_max = window_width.map(sidebar_max_width).unwrap_or(520.0);
    // The breadcrumb competes with the route tabs; below 1000 px the connection
    // identity collapses into one menu so the table heading stays on screen.
    let compact_context = window_width.is_some_and(|width| width < 1000.0);
    let chevron = || text("›").font(k.ty.small).color(k.c.text_muted);
    let mut context_controls = row()
        .key("start-context-controls")
        .h_full()
        .center_y()
        .gap(crate::theme::size::gap_xs);
    if compact_context {
        let trigger = IconButton::new(&rune_theme_opencode::icons::SERVER)
            .label("Connection menu")
            .help("Connection, access mode, and edit")
            .variant(IconButtonVariant::Ghost)
            .build(k)
            .key("connection-context-trigger");
        context_controls = context_controls.child(
            Menu::new("connection-context-menu")
                .trigger(trigger)
                .min_width(220.0)
                .item(
                    MenuItem::new(
                        s.profiles
                            .iter()
                            .find(|p| Some(&p.id) == s.profile.as_ref())
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "No connection".into()),
                    )
                    .disabled(true),
                )
                .item(MenuItem::new("Edit connection…").on_select(open_edit_profile))
                .build(k, &mut overlays),
        );
    } else {
        context_controls = context_controls
            .child(icon(&rune_theme_opencode::icons::SERVER, 15.0).color(k.c.icon_muted));
    }
    if let Some(profile) = s
        .profiles
        .iter()
        .find(|p| Some(&p.id) == s.profile.as_ref())
    {
        let table_help = format!(
            "Cluster: {}\nDatabase: {}\nTable: {}",
            profile.name,
            s.database.as_deref().unwrap_or("—"),
            s.table.as_deref().unwrap_or("—"),
        );
        if !compact_context {
            context_controls = context_controls
                .child(
                    row()
                        .center_y()
                        .gap(crate::theme::size::gap_xs)
                        .child(
                            text(profile.name.clone())
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .truncate_fade()
                                .min_w(0.0),
                        )
                        .child(
                            IconButton::new(&rune_theme_opencode::icons::EDIT)
                                .label("Edit connection")
                                .variant(IconButtonVariant::Ghost)
                                .on_press(open_edit_profile)
                                .build(k)
                                .key("connection-edit"),
                        ),
                )
                .child(chevron());
        }
        if access_mode_is_on_route(s.route) {
            context_controls = context_controls.child(if compact_context {
                overview::access_mode_badge_compact(profile.access_mode, k, "access-mode-badge")
            } else {
                overview::access_mode_badge(profile.access_mode, k, "access-mode-badge")
            });
        }
        let database_label = s.database.clone().unwrap_or_else(|| {
            if s.loading {
                "Loading databases…".to_owned()
            } else {
                "Choose database".to_owned()
            }
        });
        let chooser_disabled = s.loading || s.databases.is_empty() || s.profile_editor.is_some();
        // F-154: the database name is the chooser control. One trigger, with a
        // disclosure chevron, replaces the old "Change…" button plus name button.
        context_controls = context_controls.child(
            Button::new(database_label.clone())
                .variant(ButtonVariant::Ghost)
                .disabled(chooser_disabled)
                .help("Change database")
                .on_press_tx(open_database_chooser)
                .label_with(move |font, ink| {
                    let mut label = text(database_label.clone())
                        .font(font)
                        .color(ink)
                        .truncate_fade()
                        .min_w(0.0);
                    if compact_context {
                        label = label.max_w(96.0);
                    }
                    row()
                        .center_y()
                        .gap(crate::theme::size::gap_xs)
                        .child(label)
                        .child(icon(&rune_theme_opencode::icons::CHEVRON_DOWN, 10.0).color(ink))
                })
                .build(k)
                .radius(6.0)
                .key("database-select-trigger"),
        );
        context_controls = context_controls.child(chevron()).child(
            text(s.table.as_deref().unwrap_or("Table"))
                .role("heading")
                .level(1)
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .truncate_fade()
                .max_w(180.0)
                .help(table_help)
                .key("browse-table-heading"),
        );
    } else {
        context_controls = context_controls.child(
            text("No connection   No table selected")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    let selected_route_fill = k.alpha(k.c.bg_accent, 0.15);
    let routes = row()
        .gap(1.0)
        .radius(7.0)
        .fill(crate::theme::surface::raised(k))
        .child(route_tab(
            "route-browse",
            "Browse",
            s.route == Route::Browse,
            true,
            selected_route_fill,
            k,
            Some(show_browse),
        ))
        .child(route_tab(
            "route-overview",
            "Overview",
            s.route == Route::Overview,
            s.table.is_some(),
            selected_route_fill,
            k,
            Some(show_overview),
        ))
        .child(route_tab(
            "route-sql",
            "Query",
            s.route == Route::Sql,
            true,
            selected_route_fill,
            k,
            Some(show_sql),
        ));
    let context_bar = row()
        .w_full()
        .h_full()
        .min_w(0.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .child(
            row()
                .key("start-context-controls-scroll")
                .h_full()
                .grow(1.0)
                .min_w(0.0)
                .scroll_x()
                .scroll_edge_fade(12.0)
                .child(context_controls),
        )
        .child(routes);
    // The toolbar keeps its fixed height so the read-write hairline sits under
    // the breadcrumb without moving the grid.
    let mut context = col()
        .key("start-context-toolbar")
        .w_full()
        .h(44.0)
        .border(1.0, k.c.border_muted)
        .child(context_bar);
    let access_mode = row_delete_host::access_mode(s);
    if access_mode == ProfileAccessMode::ReadWrite
        && s.profile.is_some()
        && access_mode_is_on_route(s.route)
    {
        context = context.child(
            row()
                .key("access-mode-hairline")
                .w_full()
                .h(crate::theme::size::hairline)
                .fill(crate::theme::access_mode_tone(access_mode, k)),
        );
    }
    let body = if s.route == Route::Settings {
        settings_view::view(s, cx, k, &mut overlays)
    } else if s.database.is_some() || s.route == Route::Sql {
        workspace_content(s, cx, &mut overlays)
    } else {
        connections::landing(s, cx, k, columns)
    };
    let sidebar = if s.database.is_some() {
        table_sidebar(s, k)
    } else {
        connections::sidebar(s, cx, k, &mut overlays)
    };
    if s.database_select_open && s.profile_editor.is_none() {
        database_chooser(s, k, &mut overlays);
    }
    let center = row().w_full().grow(1.0).min_h(0.0).justify_center();
    // F6 / Shift+F6 cycle these landmark regions (Rune's pane ring).
    let main_pane = col()
        .key("start-main-pane")
        .role("main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(context)
        .child(center.child(body.grow(1.0).min_w(0.0).min_h(0.0)));
    let base = row()
        .key("start-shell")
        .w_full()
        .h_full()
        .fill(background)
        .child(
            col()
                .key("start-sidebar")
                .role("navigation")
                .w(sidebar_width(s.sidebar_width, sidebar_max))
                .h_full()
                .fill(side_background)
                .child(row().h(crate::theme::size::header).w_full().window_drag())
                .child(sidebar.grow(1.0).min_h(0.0)),
        )
        .child(sidebar_divider(sidebar_max, k))
        .child(main_pane);
    rune_kit::root(base, overlays)
}

fn database_recent_names(s: &State) -> Vec<String> {
    // Recently used entries are a browsing aid only. Once a query is typed the
    // ranked matches own the list, so the recent section disappears.
    if !s.database_search.text.trim().is_empty() {
        return Vec::new();
    }
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    s.recent_databases
        .iter()
        .take(5)
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect()
}

fn database_chooser_names_from(s: &State, filtered: &[&str]) -> Vec<String> {
    let recent = database_recent_names(s);
    let mut seen: std::collections::HashSet<String> = recent.iter().cloned().collect();
    let mut names = recent;
    names.extend(
        filtered
            .iter()
            .filter(|name| seen.insert((**name).to_owned()))
            .map(|name| (*name).to_owned()),
    );
    names
}

fn database_chooser_names(s: &State) -> Vec<String> {
    let filtered = browse::filter_catalog(&s.databases, &s.database_search.text);
    database_chooser_names_from(s, &filtered)
}

pub(super) fn retain_database_chooser_highlight(s: &mut State) {
    if s.database_chooser_highlight
        .as_ref()
        .is_some_and(|highlight| !database_chooser_names(s).contains(highlight))
    {
        s.database_chooser_highlight = None;
    }
}

/// Rows one Page Up/Down moves the chooser highlight, matching a screen of
/// the default dialog viewport.
const DATABASE_CHOOSER_PAGE_ROWS: usize = 10;

/// The row a chooser key moves to, mirroring Rune's combobox: Page Up/Down
/// page, Home/End jump only while the search is empty (with text they belong
/// to the field's caret), and Up/Down walk one row with the ends clamping.
fn database_chooser_index(s: &State, names: &[String], event: &rune::KeyEvent) -> Option<usize> {
    let last = names.len().checked_sub(1)?;
    let current = s
        .database_chooser_highlight
        .as_ref()
        .and_then(|highlight| names.iter().position(|name| name == highlight));
    Some(match event.key {
        rune::Key::Down => current.map_or(0, |index| (index + 1).min(last)),
        rune::Key::Up => current.map_or(last, |index| index.saturating_sub(1)),
        rune::Key::PageDown => current
            .unwrap_or(0)
            .saturating_add(DATABASE_CHOOSER_PAGE_ROWS)
            .min(last),
        rune::Key::PageUp => current
            .unwrap_or(0)
            .saturating_sub(DATABASE_CHOOSER_PAGE_ROWS),
        rune::Key::Home if s.database_search.text.is_empty() => 0,
        rune::Key::End if s.database_search.text.is_empty() => last,
        _ => return None,
    })
}

fn move_database_chooser_highlight(s: &mut State, index: usize, tx: &mut Tx) {
    let names = database_chooser_names(s);
    if index >= names.len() {
        return;
    }
    s.database_chooser_highlight = Some(names[index].clone());
    tx.scroll_into_view_in("database-chooser-list", format!("database-row-{index}"));
}

fn commit_database_chooser(s: &mut State) {
    let Some(name) = s.database_chooser_highlight.clone() else {
        s.database_select_open = false;
        return;
    };
    if database_chooser_names(s)
        .iter()
        .any(|visible| visible == &name)
    {
        choose_database(s, name);
    } else {
        s.database_select_open = false;
        s.database_chooser_highlight = None;
    }
}

fn database_chooser_key(s: &mut State, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if event.mods.cmd || event.mods.ctrl || event.mods.shift {
        return false;
    }
    let names = database_chooser_names(s);
    if let Some(index) = database_chooser_index(s, &names, event) {
        move_database_chooser_highlight(s, index, tx);
        return true;
    }
    match event.key {
        rune::Key::Enter => {
            commit_database_chooser(s);
            true
        }
        rune::Key::Escape => {
            s.database_select_open = false;
            s.database_chooser_highlight = None;
            true
        }
        _ => false,
    }
}

fn database_chooser(s: &State, k: &rune_kit::Kit, overlays: &mut Vec<El>) {
    let filtered = browse::filter_catalog(&s.databases, &s.database_search.text);
    let names = database_chooser_names_from(s, &filtered);
    let recent_count = database_recent_names(s).len();
    let active = s
        .database_chooser_highlight
        .as_ref()
        .and_then(|highlight| names.iter().position(|name| name == highlight))
        .map(|index| format!("database-row-{index}"));

    let mut rows = col()
        .key("database-chooser-list")
        .role("listbox")
        .label("Databases")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(2.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });
    let mut row_index = 0usize;
    let mut add_section = |rows: &mut El, title: &str, items: &[String]| {
        if items.is_empty() {
            return;
        }
        *rows = std::mem::replace(rows, col()).child(
            text(title)
                .font(k.ty.small)
                .color(k.c.text_muted)
                .h(crate::theme::size::row)
                .center_y()
                .pl(12.0),
        );
        for name in items {
            let index = row_index;
            row_index += 1;
            let selected = s.database_chooser_highlight.as_deref() == Some(name.as_str());
            let target = name.clone();
            let mut row = row()
                .key(format!("database-row-{index}"))
                .role("option")
                .label(name.clone())
                .w_full()
                .h(34.0)
                .px(12.0)
                .gap(crate::theme::size::gap_sm)
                .center_y()
                .radius(5.0)
                .fill(if selected { k.c.layer_02 } else { k.c.layer_01 })
                .focusable(false)
                .preserve_focus_on_press(true)
                .cursor(Cursor::Pointer)
                .child(icon(&rune_theme_opencode::icons::SERVER, 14.0).color(k.c.icon_muted))
                .child(
                    text(name.clone())
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .truncate()
                        .grow(1.0),
                );
            if s.database.as_deref() == Some(name.as_str()) {
                row = row.child(text("✓").font(k.ty.small).color(k.c.text_accent));
            }
            *rows = std::mem::replace(rows, col())
                .child(row.on_press(move |s: &mut State| choose_database(s, target.clone())));
        }
    };
    if recent_count > 0 {
        add_section(&mut rows, "Recently used", &names[..recent_count]);
    }
    if names.len() > recent_count {
        add_section(&mut rows, "All databases", &names[recent_count..]);
    }
    if s.database_catalog_loading || s.database_catalog_error.is_some() {
        rows = col()
            .key("database-chooser-list")
            .role("listbox")
            .label("Databases")
            .w_full()
            .grow(1.0)
            .min_h(0.0);
    }
    if s.database_catalog_loading && names.is_empty() {
        rows = rows.child(
            text("Loading databases…")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .h(56.0)
                .center_y()
                .pl(12.0),
        );
    } else if let Some(message) = s.database_catalog_error.as_deref() {
        rows = rows.child(
            col()
                .gap(crate::theme::size::gap_sm)
                .padding(12.0)
                .child(text(message).font(k.ty.small).color(k.c.danger.fg)),
        );
    } else if names.is_empty() {
        rows = rows.child(
            text("No databases found")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .h(56.0)
                .center_y()
                .pl(12.0),
        );
    } else if s.database_catalog_loading {
        rows = rows.child(
            text("Refreshing databases…")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .h(crate::theme::size::control_md)
                .center_y()
                .pl(12.0),
        );
    }
    let mut search_edit = s.database_search.clone();
    search_edit.focused = true;
    let search = TextInput::new(&search_edit)
        .placeholder("Search databases")
        .label("Search databases")
        .width(None)
        .active_descendant(active)
        .on_edit(|s: &mut State| &mut s.database_search)
        .on_change(|s: &mut State, _| retain_database_chooser_highlight(s))
        .on_key(database_chooser_key)
        .build(k)
        .key("database-search");
    let header = row()
        .w_full()
        .center_y()
        .gap(crate::theme::size::gap_md)
        .child(
            col()
                .gap(3.0)
                .child(
                    text("Choose database")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(
                        s.profiles
                            .iter()
                            .find(|p| Some(&p.id) == s.profile.as_ref())
                            .map(|p| p.name.as_str())
                            .unwrap_or(""),
                    )
                    .font(k.ty.small)
                    .color(k.c.text_muted),
                ),
        );
    let search_row = row()
        .w_full()
        .gap(crate::theme::size::gap_sm)
        .center_y()
        .child(search.grow(1.0).min_w(0.0))
        .child(
            Button::new("Reload")
                .variant(ButtonVariant::Neutral)
                .disabled(s.database_catalog_loading)
                .on_press(reload_database_catalog)
                .build(k)
                .key("database-chooser-reload"),
        );
    let mut panel = col()
        .key("database-chooser-dialog")
        .role("dialog")
        .label("Choose database")
        .description("Search cached databases and choose one for this connection.")
        .w(620.0)
        .max_w(680.0)
        .h(500.0)
        .max_h(560.0)
        .min_h(0.0)
        .padding(18.0)
        .gap(crate::theme::size::gap_md)
        .radius(10.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
        .child(header)
        .child(search_row);
    if !s.database_catalog_loading
        && s.database_catalog_error.is_none()
        && database_catalog_is_truncated(s)
    {
        panel = panel.child(catalog_truncation_notice(
            "database-catalog-truncation-notice",
            "Showing the supported first 5,000 databases. Filter to narrow the list.",
            k,
        ));
    }
    panel = panel
        .child(rows)
        .on_key(database_chooser_key)
        .guarded_modal(true, |s: &mut State| {
            s.database_select_open = false;
            s.database_chooser_highlight = None;
        })
        .focus_return("database-select-trigger");
    overlays.push(
        rune::el()
            .key("database-chooser-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(k.c.scrim.alpha(0.42))
            .a11y_hidden(),
    );
    overlays.push(
        rune::el()
            .key("database-chooser-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

fn route_tab(
    key: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
    selected_fill: rune::Color,
    kit: &rune_kit::Kit,
    on_press: Option<fn(&mut State, &mut Tx)>,
) -> El {
    let tab = row()
        .key(key)
        .h(25.0)
        .px(14.0)
        .center_y()
        .radius(6.0)
        .fill(if active {
            selected_fill
        } else {
            kit.c.layer_02
        })
        .focusable(true)
        .role("button")
        .label(label)
        .cursor(if enabled {
            Cursor::Pointer
        } else {
            Cursor::NotAllowed
        })
        .child(text(label).font(kit.ty.small).color(if enabled {
            kit.c.text_base
        } else {
            kit.c.text_muted
        }));
    if enabled {
        tab.on_press_tx(on_press.expect("enabled route tab has an action"))
    } else {
        tab
    }
}

fn show_overview(s: &mut State, _tx: &mut Tx) {
    overview::request(s);
}

fn sidebar_max_width(window_width: f32) -> f32 {
    (window_width - 640.0).clamp(180.0, 520.0)
}

fn sidebar_width(width: f32, max_width: f32) -> f32 {
    if width.is_finite() && width > 0.0 {
        width.clamp(180.0, max_width)
    } else {
        360.0_f32.min(max_width)
    }
}

fn sidebar_divider(max_width: f32, kit: &rune_kit::Kit) -> El {
    row()
        .key("sidebar-divider")
        .w(7.0)
        .h_full()
        .justify_center()
        .child(col().w(1.0).h_full().fill(kit.c.border_muted))
        .cursor(Cursor::ResizeColumn)
        .help("Drag to resize sidebar")
        .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
            tx.instant();
            match drag.phase {
                Phase::Down => drag.data = sidebar_width(state.sidebar_width, max_width),
                Phase::Move => state.sidebar_width = sidebar_width(drag.data + drag.dx, max_width),
                _ => {}
            }
        })
}

/// The engine bounds catalog reads to `MAX_LIST_RESULTS` (5,000). Until the FFI
/// `has_more` flag is carried in `State`, a full-length catalog is the
/// conservative signal that the visible list is a truncated prefix. Replace
/// these two predicates with the corresponding `State` flags once wired.
const CATALOG_TRUNCATION_THRESHOLD: usize = 5_000;

fn table_catalog_is_truncated(s: &State) -> bool {
    s.tables.len() >= CATALOG_TRUNCATION_THRESHOLD
}

fn database_catalog_is_truncated(s: &State) -> bool {
    s.databases.len() >= CATALOG_TRUNCATION_THRESHOLD
}

/// Shared footnote/info panel for a capped catalog, mirroring Swift's
/// `Label(..., systemImage: "magnifyingglass")` in secondary/footnote style.
fn catalog_truncation_notice(key: &str, message: &str, k: &rune_kit::Kit) -> El {
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(8.0)
        .py(6.0)
        .center_y()
        .child(icon(&rune_theme_opencode::icons::MAGNIFYING_GLASS, 12.0).color(k.c.text_muted))
        .child(
            text(message.to_owned())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .min_w(0.0),
        )
}

/// Counts read as "1 table" / "0 tables" / "2 tables" everywhere the sidebar
/// states a total.
fn table_count_label(count: usize) -> String {
    if count == 1 {
        "1 table".to_owned()
    } else {
        format!("{count} tables")
    }
}

/// Header count: the total when unfiltered, "filtered of total" while filtering.
fn table_context_count_label(s: &State) -> String {
    let total = table_count_label(s.tables.len());
    if s.table_search.text.is_empty() {
        total
    } else {
        let filtered = browse::filter_catalog(&s.tables, &s.table_search.text).len();
        format!("{filtered} of {total}")
    }
}

fn table_sidebar_section(key: &str, label: &str, count: usize, k: &rune_kit::Kit) -> El {
    row()
        .key(key.to_owned())
        .h(crate::theme::size::row)
        .px(8.0)
        .center_y()
        .child(
            text(format!("{label}  {count}"))
                .font(k.ty.small)
                .color(k.c.text_muted),
        )
}

/// `name` is the canonical table identity; `display` is only the visible label.
/// Flat rows pass the same string for both, so their element tree is unchanged.
fn table_sidebar_row_with_label(s: &State, name: &str, display: &str, k: &rune_kit::Kit) -> El {
    let activate_target = name.to_owned();
    let double_click_target = name.to_owned();
    let context_target = name.to_owned();
    let is_active = s.table.as_deref() == Some(name);
    // The active row is marked by its selected background; the arrow only
    // marks a keyboard highlight that is not the active table.
    let label = if !is_active && s.table_sidebar_highlight.as_deref() == Some(name) {
        format!("› {display}")
    } else {
        display.to_owned()
    };
    SidebarRow::new(label)
        .icon(&rune_theme_opencode::icons::FILETREE)
        .selected(is_active)
        .select_only()
        .on_select(move |s: &mut State, tx| {
            if tx.mods().cmd {
                tabs_host::open_table_in_new_tab(s, activate_target.clone());
            } else {
                choose_table(s, activate_target.clone(), false);
                tx.focus("browse-grid", false);
            }
        })
        .on_double_click(move |s: &mut State, _tx| {
            tabs_host::open_table_in_new_tab(s, double_click_target.clone());
        })
        .build(k)
        .key(name.to_owned())
        .on_secondary_press(move |state: &mut State, press, tx| {
            let Some(target) = table_sidebar_host::target(state, &context_target) else {
                return;
            };
            tx.popup_menu(
                table_sidebar_host::menu(),
                press,
                move |state: &mut State, picked, tx| {
                    table_sidebar_host::dispatch(state, target.clone(), picked, tx);
                },
            );
        })
}

fn table_group_header(prefix: &str, count: usize, k: &rune_kit::Kit) -> El {
    let label = prefix.trim_end_matches('_');
    row()
        .key(format!("table-group-{prefix}"))
        .h(crate::theme::size::row)
        .px(8.0)
        .center_y()
        .child(
            text(format!("{label}  {count}"))
                .font(k.ty.small)
                .color(k.c.text_muted),
        )
}

fn table_sidebar_empty_label(s: &State) -> String {
    if s.tables.is_empty() {
        return if s.loading {
            "Loading tables…".to_owned()
        } else {
            "No tables in this database".to_owned()
        };
    }
    format!("No tables match \"{}\"", s.table_search.text.trim())
}

/// One row of the flattened table-sidebar list. The list is virtualised, so
/// entries own their labels instead of borrowing `State`.
#[derive(Clone, Debug)]
enum TableSidebarEntry {
    Section {
        key: String,
        label: &'static str,
        count: usize,
    },
    Separator {
        key: String,
    },
    Group {
        key: String,
        prefix: String,
        count: usize,
    },
    Row {
        name: String,
        display: String,
    },
    Empty {
        label: String,
    },
}

impl TableSidebarEntry {
    fn key(&self) -> &str {
        match self {
            Self::Section { key, .. } | Self::Separator { key } | Self::Group { key, .. } => key,
            Self::Row { name, .. } => name,
            Self::Empty { .. } => "table-empty-state",
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Per-test-thread count of memo builds, so parallel tests don't mix.
    static TABLE_SIDEBAR_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn table_sidebar_build_count() -> usize {
    TABLE_SIDEBAR_BUILDS.with(std::cell::Cell::get)
}

/// The sidebar's sections, headers and rows flattened in one pass: the
/// catalog is filtered once, recents are resolved once, and groups reuse
/// those results instead of rescanning the catalog per emitted entry.
fn table_sidebar_entries(s: &State) -> Vec<TableSidebarEntry> {
    let pinned: Vec<String> = s
        .pinned_tables
        .iter()
        .filter(|pin| {
            Some(pin.profile_id.as_str()) == s.profile.as_deref()
                && Some(pin.database_name.as_str()) == s.database.as_deref()
                && s.tables.iter().any(|table| table == &pin.table_name)
        })
        .map(|pin| pin.table_name.clone())
        .collect();
    let pinned_set: HashSet<&str> = pinned.iter().map(String::as_str).collect();
    let recent_all = table_sidebar_navigation::recent_names(s);
    let recent: Vec<String> = recent_all
        .iter()
        .filter(|name| !pinned_set.contains(name.as_str()))
        .cloned()
        .collect();
    let other_entries = table_sidebar_navigation::catalog_entries_for(s, &recent_all);
    let mut sections: Vec<(&str, &'static str, usize, Vec<TableSidebarEntry>)> = Vec::new();
    if !pinned.is_empty() {
        sections.push((
            "table-section-pinned",
            "PINNED",
            pinned.len(),
            pinned
                .iter()
                .map(|name| TableSidebarEntry::Row {
                    name: name.clone(),
                    display: name.clone(),
                })
                .collect(),
        ));
    }
    if !recent.is_empty() {
        sections.push((
            "table-section-recent",
            "RECENT",
            recent.len(),
            recent
                .iter()
                .map(|name| TableSidebarEntry::Row {
                    name: name.clone(),
                    display: name.clone(),
                })
                .collect(),
        ));
    }
    let mut other_rows = Vec::new();
    let mut other_count = 0;
    for entry in &other_entries {
        match entry {
            table_sidebar_navigation::TableEntry::Flat(name) => {
                if pinned_set.contains(name.as_str()) {
                    continue;
                }
                other_count += 1;
                other_rows.push(TableSidebarEntry::Row {
                    name: name.clone(),
                    display: name.clone(),
                });
            }
            table_sidebar_navigation::TableEntry::Group(group) => {
                let members: Vec<&String> = group
                    .members
                    .iter()
                    .filter(|member| !pinned_set.contains(member.as_str()))
                    .collect();
                if members.is_empty() {
                    continue;
                }
                other_count += members.len();
                other_rows.push(TableSidebarEntry::Group {
                    key: format!("table-group-{}", group.prefix),
                    prefix: group.prefix.clone(),
                    count: members.len(),
                });
                for member in members {
                    let display =
                        table_sidebar_navigation::group_child_label(&group.prefix, member);
                    other_rows.push(TableSidebarEntry::Row {
                        name: member.clone(),
                        display: display.to_owned(),
                    });
                }
            }
        }
    }
    if !other_rows.is_empty() || !sections.is_empty() || !other_entries.is_empty() {
        let label = if sections.is_empty() {
            "ALL TABLES"
        } else {
            "OTHER TABLES"
        };
        sections.push(("table-section-all", label, other_count, other_rows));
    }
    let mut entries = Vec::new();
    for (index, (key, label, count, rows)) in sections.into_iter().enumerate() {
        if index > 0 {
            entries.push(TableSidebarEntry::Separator {
                key: format!("table-section-separator-{index}"),
            });
        }
        entries.push(TableSidebarEntry::Section {
            key: key.to_owned(),
            label,
            count,
        });
        entries.extend(rows);
    }
    if entries.is_empty() {
        entries.push(TableSidebarEntry::Empty {
            label: table_sidebar_empty_label(s),
        });
    }
    entries
}

fn table_sidebar_entry(entry: &TableSidebarEntry, s: &State, k: &rune_kit::Kit) -> El {
    match entry {
        TableSidebarEntry::Row { name, display } => {
            table_sidebar_row_with_label(s, name, display, k)
        }
        TableSidebarEntry::Group { prefix, count, .. } => table_group_header(prefix, *count, k),
        TableSidebarEntry::Section { key, label, count } => {
            table_sidebar_section(key, label, *count, k)
        }
        TableSidebarEntry::Separator { key } => col()
            .key(key.clone())
            .w_full()
            .h(13.0)
            .py(6.0)
            .child(col().w_full().h(1.0).fill(k.c.border_muted)),
        TableSidebarEntry::Empty { label } => row()
            .key("table-empty-state")
            .w_full()
            .h(crate::theme::size::row)
            .px(8.0)
            .center_y()
            .child(
                text(label.clone())
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .truncate(),
            ),
    }
}

fn table_sidebar_pin_key(s: &State) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for pin in &s.pinned_tables {
        if Some(pin.profile_id.as_str()) == s.profile.as_deref()
            && Some(pin.database_name.as_str()) == s.database.as_deref()
            && s.tables.iter().any(|table| table == &pin.table_name)
        {
            pin.table_name.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Everything the flattened list and its rows read from state or theme. The
/// memo reuses the virtual list's element until one of these changes.
#[derive(Hash)]
struct TableSidebarVersion<'a> {
    tables_revision: u64,
    tables_len: usize,
    profile: Option<&'a str>,
    database: Option<&'a str>,
    search: &'a str,
    pins: u64,
    grouping: bool,
    active: Option<&'a str>,
    highlight: Option<&'a str>,
    recent_revision: u64,
    loading: bool,
    dark: bool,
    accent: Option<&'a str>,
}

fn table_sidebar_list(s: &State, k: &rune_kit::Kit) -> El {
    let version = TableSidebarVersion {
        tables_revision: s.tables_revision,
        tables_len: s.tables.len(),
        profile: s.profile.as_deref(),
        database: s.database.as_deref(),
        search: &s.table_search.text,
        pins: table_sidebar_pin_key(s),
        grouping: table_sidebar_host::grouping_enabled(s),
        active: s.table.as_deref(),
        highlight: s.table_sidebar_highlight.as_deref(),
        recent_revision: s.recent_table_history_revision,
        loading: s.loading,
        dark: k.dark,
        accent: s.settings.accent_applied.as_deref(),
    };
    rune::memo("table-sidebar-list", version, || {
        #[cfg(test)]
        TABLE_SIDEBAR_BUILDS.with(|builds| builds.set(builds.get() + 1));
        let entries = std::rc::Rc::new(table_sidebar_entries(s));
        let keys = std::rc::Rc::clone(&entries);
        let rows = std::rc::Rc::clone(&entries);
        let kit = k.clone();
        Sidebar::new()
            .label("Tables")
            .row_height(crate::theme::size::row)
            .virtual_rows(
                entries.len(),
                // The entries are owned by the memoised element, not by `State`,
                // so the key can't borrow from the `&State` argument.
                move |_state: &State, index: usize| {
                    std::borrow::Cow::Owned(keys[index].key().to_owned())
                },
                move |state: &State, index: usize| table_sidebar_entry(&rows[index], state, &kit),
            )
            .build(k)
    })
    .grow(1.0)
    .min_h(0.0)
    .scroll(rune::ScrollSpec {
        stick_bottom: false,
    })
    .scroll_fade(rune::ScrollFade::strength(16.0))
    // The list is a virtualised control that owns its keyboard: it is one Tab
    // stop, and its rows stay out of the Tab order because selecting one by
    // arrow must never open it (the focus group would press each row it
    // reaches). Search, list and Settings are the sidebar's three stops.
    .focusable(true)
    .on_key(table_sidebar_navigation::on_key)
}

fn table_sidebar(s: &State, k: &rune_kit::Kit) -> El {
    let refresh = IconButton::new(&rune_theme_opencode::icons::REFRESH)
        .label("Refresh tables")
        .help("Reload the table list for this database")
        .variant(IconButtonVariant::Ghost)
        .disabled(s.loading)
        .on_press(refresh_table_catalog)
        .build(k);
    let mut sidebar = col()
        .h_full()
        .gap(crate::theme::size::gap_sm)
        .padding(8.0)
        .child(
            col()
                .key("table-context")
                .w_full()
                .gap(crate::theme::size::gap_xs)
                .child(
                    text(
                        s.profile
                            .as_ref()
                            .and_then(|id| s.profiles.iter().find(|p| &p.id == id))
                            .map(|p| p.name.as_str())
                            .unwrap_or("Connection"),
                    )
                    .key("table-context-profile")
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .w_full()
                    .truncate(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(s.database.as_deref().unwrap_or("Database"))
                                .key("table-context-database")
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            text(table_context_count_label(s))
                                .key("table-context-count")
                                .font(k.ty.small)
                                .color(k.c.text_muted),
                        )
                        .child(refresh),
                )
                .child({
                    // Health comes from the dedicated `connection_status`, never
                    // from whether a page or catalog is cached: a retained page
                    // proves nothing about the current connection, and an
                    // unrelated query/copy failure must not turn it red.
                    let badge = connections::connection_status_badge(s.connection_status, k);
                    let mut status_row = row()
                        .key("table-context-status-row")
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .help(connections::connection_status_help(s))
                        .child(
                            el().key("table-context-status-dot")
                                .w(crate::theme::size::dot)
                                .h(crate::theme::size::dot)
                                .radius(crate::theme::size::dot / 2.0)
                                .fill(badge.tint),
                        )
                        .child(
                            text(badge.label)
                                .key("table-context-status")
                                .font(k.ty.small)
                                .color(badge.tint),
                        );
                    if s.connection_status == ConnectionStatus::Disconnected {
                        status_row = status_row.child(
                            Button::new("Reconnect")
                                .variant(ButtonVariant::Neutral)
                                .control_size(rune_kit::ControlSize::Small)
                                .help("Reconnect this profile")
                                .on_press_tx(|state: &mut State, tx: &mut Tx| {
                                    if let Some(profile) = state.profile.clone() {
                                        profile_actions_host::request_reconnect(
                                            state, &profile, tx,
                                        );
                                    }
                                })
                                .build(k)
                                .key("table-reconnect"),
                        );
                    }
                    status_row
                }),
        )
        .child(
            col()
                .key("table-context-divider")
                .w_full()
                .h(1.0)
                .fill(k.c.border_muted),
        )
        .child(
            TextInput::new(&s.table_search)
                .placeholder("Filter tables")
                .label("Filter tables")
                .width(None)
                .active_descendant(s.table_sidebar_highlight.clone())
                .on_edit(|s: &mut State| &mut s.table_search)
                .on_change(|s: &mut State, _| s.table_sidebar_highlight = None)
                .on_key(table_sidebar_navigation::on_search_key)
                .build(k)
                .key("table-search"),
        );
    if table_catalog_is_truncated(s) {
        sidebar = sidebar.child(catalog_truncation_notice(
            "table-catalog-truncation-notice",
            "Showing the first 5,000 tables. Reload tables to check for catalog changes.",
            k,
        ));
    }
    sidebar.child(table_sidebar_list(s, k)).child(
        // A one-item focus group, like the lists around it: Tab reaches the
        // row without the system's Full Keyboard Access, and Return presses it.
        col()
            .key("table-sidebar-actions")
            .role("list")
            .label("Table sidebar actions")
            .w_full()
            .focus_group()
            .child(
                SidebarRow::new("Settings")
                    .icon(&rune_theme_opencode::icons::SETTINGS_GEAR)
                    .on_select(|s: &mut State, tx| show_settings(s, tx))
                    .build(k)
                    .key("route-settings"),
            ),
    )
}

#[cfg(test)]
mod table_sidebar_tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, PopupItem, Runtime};

    const RAW_TABLE_NAME: &str = "audit log \"日本語\"";

    #[test]
    fn content_pane_has_no_connection_colour_frame() {
        use rune::tooling::{headless, Args};
        use rune::{App, AppSpec};

        // A tagged connection used to paint a 1.5 px frame around the whole
        // content body. The colour now belongs to the tab strip only, so the
        // pixel just inside the body's left edge must stay background.
        fn tagged_state() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state
                .color_tags
                .insert("fixture-profile".into(), "red".into());
            state
        }

        let (width, height) = (1280u32, 800u32);
        let mut runtime = Runtime::new(
            tagged_state(),
            crate::view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let toolbar = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("start-context-toolbar"))
            .expect("context toolbar")
            .rect;
        drop(runtime);

        let dir = std::env::temp_dir().join(format!("mydbms-frame-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("content-frame.png");
        let spec = AppSpec::new(
            "Content frame",
            (width as f32, height as f32),
            tagged_state,
            crate::view,
        );
        let args = Args::parse_from(vec![
            "rune".into(),
            "--scale".into(),
            "1".into(),
            "--snap".into(),
            path.to_string_lossy().into_owned(),
            "--at".into(),
            "0".into(),
        ]);
        headless(App::new(spec).windowless(), args);
        let png = std::fs::read(path).expect("content frame PNG");
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
        decoder.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::STRIP_16
                | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info().expect("decode frame PNG");
        let mut pixels = vec![0; reader.output_buffer_size().expect("PNG buffer size")];
        let info = reader.next_frame(&mut pixels).expect("read frame");
        let pixel = |x: f32, y: f32| {
            let offset = ((y.floor() as u32 * info.width + x.floor() as u32) * 4) as usize;
            [pixels[offset], pixels[offset + 1], pixels[offset + 2]]
        };
        let sample = pixel(toolbar[0] + 1.0, toolbar[1] + toolbar[3] + 10.0);
        let [r, g, b] = sample;
        assert!(
            !(r > 180 && g < 110 && b < 110),
            "content body still has the connection colour frame: {sample:?}"
        );
    }
    #[test]
    fn route_tabs_share_one_visual_style() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let keys = ["route-browse", "route-overview", "route-sql"];
        let tabs: Vec<&rune::ElementInfo> = keys
            .iter()
            .map(|key| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(*key))
                    .unwrap_or_else(|| panic!("missing {key}"))
            })
            .collect();
        let first = tabs[0];
        let label_ink = |key: &str, label: &str| {
            elements
                .iter()
                .find(|e| {
                    e.role == "text"
                        && e.text.as_deref() == Some(label)
                        && e.path.contains(&format!("/{key}/"))
                })
                .unwrap_or_else(|| panic!("missing {label} label under {key}"))
                .text_color
        };
        for tab in &tabs {
            assert_eq!(tab.role, "button");
            assert_eq!(
                tab.rect[3],
                first.rect[3],
                "{} height differs",
                tab.key.as_deref().unwrap()
            );
            assert_eq!(tab.radius, first.radius);
        }
        let browse_ink = label_ink("route-browse", "Browse");
        assert_eq!(label_ink("route-overview", "Overview"), browse_ink);
        assert_eq!(label_ink("route-sql", "Query"), browse_ink);
        // The inactive tabs must share the same unselected fill; only the active one is tinted.
        rt.update(|state, _| state.route = Route::Sql);
        let mut time = 1.0 / 60.0;
        for _ in 0..60 {
            rt.frame(time);
            time += 1.0 / 60.0;
        }
        let elements = rt.elements();
        let fill = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap()
                .fill
        };
        assert_eq!(fill("route-browse"), fill("route-overview"));
        assert_ne!(fill("route-sql"), fill("route-browse"));
    }

    #[test]
    fn route_controls_show_active_route_and_keep_navigation() {
        for dark in [true, false] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(dark, 1.0));
            rt.frame(0.0);
            // Runtime::new defaults to linear-light blending.
            let selected = rune::theme::with_blend(false, || {
                let kit = app_kit(&rt.state, dark);
                kit.alpha(kit.c.bg_accent, 0.15)
            });
            let assert_active = |rt: &Runtime<State>, key: &str| {
                for route in ["route-browse", "route-overview", "route-sql"] {
                    let fill = rt
                        .elements()
                        .into_iter()
                        .find(|e| e.key.as_deref() == Some(route))
                        .unwrap()
                        .fill;
                    assert_eq!(fill == selected, route == key, "{route} active for {key}");
                }
            };
            let mut time = 0.0;
            let mut click = |rt: &mut Runtime<State>, key: &str| {
                let rect = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
                    .rect;
                let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                for _ in 0..60 {
                    time += 1.0 / 60.0;
                    rt.frame(time);
                }
            };
            assert_active(&rt, "route-browse");
            click(&mut rt, "route-sql");
            assert_eq!(rt.state.route, Route::Sql);
            assert_active(&rt, "route-sql");
            click(&mut rt, "route-overview");
            assert_eq!(rt.state.route, Route::Overview);
            assert_active(&rt, "route-overview");
            click(&mut rt, "route-browse");
            assert_eq!(rt.state.route, Route::Browse);
            assert_active(&rt, "route-browse");
            rt.update(|s, _| s.table = None);
            rt.frame(4.0);
            click(&mut rt, "route-overview");
            assert_eq!(rt.state.route, Route::Browse);
        }
    }

    #[test]
    fn custom_accent_tints_selected_route_control() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.settings.initialize_accent(Some("#9255D9"));
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(false, 1.0));
        rt.frame(0.0);

        let expected = rune::theme::with_blend(false, || {
            let kit = app_kit(&rt.state, false);
            kit.alpha(kit.c.bg_accent, 0.15)
        });
        let route = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("route-browse"))
            .expect("Browse route control is mounted");
        assert_eq!(route.fill, expected);
    }

    #[test]
    fn custom_accent_visual_artifacts_cover_landing_and_browse() {
        use rune::tooling::{headless, Args};

        fn populated_landing() -> State {
            let mut state = connections::fixture_state();
            state.settings.initialize_accent(Some("#9255D9"));
            state
        }

        fn empty_landing() -> State {
            let mut state = populated_landing();
            state.quick_connects.clear();
            state
        }

        fn browse() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.settings.initialize_accent(Some("#9255D9"));
            state
        }

        let output = std::env::temp_dir().join("mydbms-accent-visual-qa");
        std::fs::create_dir_all(&output).expect("create accent screenshot directory");
        let captures: &[(&str, (u32, u32), fn() -> State)] = &[
            ("landing-populated", (1280, 800), populated_landing),
            ("landing-empty", (1280, 800), empty_landing),
            ("browse-900x620", (900, 620), browse),
            ("browse-1280x800", (1280, 800), browse),
        ];
        for (name, (width, height), state) in captures {
            let path = output.join(format!("{name}.png"));
            let spec = rune::AppSpec::new(
                "MyDBMS custom accent review",
                (*width as f32, *height as f32),
                *state,
                crate::view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(rune::App::new(spec).windowless(), args);
            let png = std::fs::read(path).expect("Rune custom accent screenshot");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), *width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), *height);
        }
    }

    #[test]
    fn context_toolbar_stays_one_row_without_duplicate_database_controls() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let toolbar = rect_for(&rt, "start-context-toolbar");
            let scroll = rect_for(&rt, "start-context-controls-scroll");
            for key in [
                "database-select-trigger",
                "route-browse",
                "route-overview",
                "route-sql",
            ] {
                let rect = rect_for(&rt, key);
                assert!(rect[3] > 0.0, "{key} is mounted at {size:?}");
                assert!(
                    (rect[1] + rect[3] / 2.0 - (toolbar[1] + toolbar[3] / 2.0)).abs() < 1.0,
                    "{key} wrapped outside the single toolbar row at {size:?}: {rect:?} / {toolbar:?}"
                );
            }
            assert!(scroll[0] >= toolbar[0]);
            assert!(scroll[0] + scroll[2] <= toolbar[0] + toolbar[2] + 1.0);
            assert!(!rt
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("database-search")));
            assert!(!rt
                .elements()
                .iter()
                .any(|element| element.text.as_deref() == Some("Filter databases")));
            assert!(rt
                .elements()
                .iter()
                .any(|element| element.text.as_deref() == Some("fixture_database")));

            let trigger = rect_for(&rt, "database-select-trigger");
            let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.25);
            assert!(rt.state.database_select_open, "chooser trigger opens modal");
            assert!(rt
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("database-search")));
        }
    }

    #[test]
    fn tab_strip_keeps_clear_of_the_breadcrumb() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let strip = rect_for(&rt, "context-tab-strip");
            let toolbar = rect_for(&rt, "start-context-toolbar");
            let hairline = rect_for(&rt, "context-tab-strip-hairline");
            let gap = toolbar[1] - (strip[1] + strip[3]);
            assert!(
                gap >= 6.0,
                "the tab strip needs breathing room before the breadcrumb at {size:?}: {gap}"
            );
            assert!(
                hairline[1] >= strip[1] + strip[3] - 0.5 && hairline[1] <= toolbar[1],
                "the hairline sits between the tabs and the breadcrumb: {hairline:?}"
            );
            assert_eq!(hairline[3], crate::theme::size::divider);
        }
    }

    #[test]
    fn breadcrumb_row_items_share_one_centre_line() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let toolbar = rect_for(&rt, "start-context-toolbar");
            let band_centre = toolbar[1] + toolbar[3] / 2.0;
            let mut checked = 0;
            for element in rt.elements() {
                if !element.path.contains("start-context-controls") {
                    continue;
                }
                let [_, y, _, height] = element.rect;
                if height == 0.0 || height > 40.0 {
                    continue;
                }
                let centre = y + height / 2.0;
                assert!(
                    (centre - band_centre).abs() <= 1.0,
                    "breadcrumb item {} is off the row centre at {size:?}: {centre} vs {band_centre} ({:?})",
                    element.key.as_deref().unwrap_or(&element.path),
                    element.rect
                );
                checked += 1;
            }
            assert!(
                checked > 5,
                "expected breadcrumb items at {size:?}, found {checked}"
            );
        }
    }

    #[test]
    fn database_name_control_opens_chooser_at_the_current_database() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let button = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("database-select-trigger"))
                .expect("database name control is mounted");
            assert!(rt
                .elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("fixture_database")));
            assert!(
                !rt.elements()
                    .iter()
                    .any(|e| e.text.as_deref() == Some("Change…")),
                "the separate Change… button is gone"
            );
            let (x, y) = (
                button.rect[0] + button.rect[2] / 2.0,
                button.rect[1] + button.rect[3] / 2.0,
            );
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.25);
            assert!(rt.state.database_select_open, "{size:?}");
            assert!(rt.state.database_search.focused);
            assert_eq!(
                rt.state.database_chooser_highlight.as_deref(),
                Some("fixture_database")
            );
            assert!(rt
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("database-search")));
        }
    }

    #[test]
    fn database_trigger_offers_the_chooser_without_a_selected_database() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.database = None;
        state.databases = vec!["fixture_database".into()];
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("database-select-trigger")));
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Choose database")));
        assert!(!elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Change…")));
    }

    #[test]
    fn double_press_database_trigger_keeps_chooser_open() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let trigger = rect_for(&rt, "database-select-trigger");
            let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            assert!(rt.state.database_select_open);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.2);
            assert!(rt.state.database_select_open);
            assert!(rt
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("database-chooser-dialog")));
        }
    }

    #[test]
    fn outside_press_dismisses_chooser_unless_it_completes_the_opening_double_click() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let trigger = rect_for(&rt, "database-select-trigger");
        let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        let press = |rt: &mut Runtime<State>| {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        press(&mut rt);
        rt.frame(1.0 / 60.0);
        rt.frame(0.6);
        assert!(rt.state.database_select_open);
        press(&mut rt);
        rt.frame(0.2);
        assert!(
            !rt.state.database_select_open,
            "a press after the double click window dismisses"
        );

        rt.frame(1.0);
        press(&mut rt);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0);
        assert!(rt.state.database_select_open);
        rt.pointer_down(5.0, 795.0);
        rt.pointer_up(5.0, 795.0);
        rt.frame(0.2);
        assert!(
            !rt.state.database_select_open,
            "a single outside click dismisses"
        );
    }

    #[test]
    fn database_chooser_search_and_keyboard_selection_work() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.databases = vec!["fixture_database".into(), "fixture_archive".into()];
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let trigger = rect_for(&rt, "database-select-trigger");
        let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        for character in "archive".chars() {
            rt.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.database_search.text, "archive");
        assert!(rt
            .elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("fixture_archive")));

        rt.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.database.as_deref(), Some("fixture_archive"));
        assert!(!rt.state.database_select_open);
    }

    #[test]
    fn chooser_pages_and_ends_only_with_an_empty_search_and_escape_returns_focus() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.databases = (0..30).map(|index| format!("db_{index:02}")).collect();
        state.database = Some("db_00".into());
        state.recent_databases.clear();
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let trigger = rect_for(&rt, "database-select-trigger");
        let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.database_select_open);
        let press = |rt: &mut Runtime<State>, key: Key| {
            rt.key(KeyEvent {
                key,
                mods: Default::default(),
            });
            rt.frame(1.0 / 60.0);
        };
        let highlight = |rt: &Runtime<State>| rt.state.database_chooser_highlight.clone();
        assert_eq!(highlight(&rt).as_deref(), Some("db_00"));
        press(&mut rt, Key::PageDown);
        assert_eq!(highlight(&rt).as_deref(), Some("db_10"));
        press(&mut rt, Key::PageDown);
        assert_eq!(highlight(&rt).as_deref(), Some("db_20"));
        press(&mut rt, Key::PageUp);
        assert_eq!(highlight(&rt).as_deref(), Some("db_10"));
        press(&mut rt, Key::End);
        assert_eq!(highlight(&rt).as_deref(), Some("db_29"));
        press(&mut rt, Key::Home);
        assert_eq!(highlight(&rt).as_deref(), Some("db_00"));

        // With search text, Home and End stay the field's caret keys.
        for character in "db_2".chars() {
            rt.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Default::default(),
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(highlight(&rt), None, "the stale highlight is cleared");
        press(&mut rt, Key::Home);
        assert_eq!(highlight(&rt), None);
        press(&mut rt, Key::End);
        assert_eq!(highlight(&rt), None);

        press(&mut rt, Key::Escape);
        assert!(!rt.state.database_select_open);
        assert_eq!(
            rt.elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
                .as_deref(),
            Some("database-select-trigger"),
            "Escape gives focus back to the database trigger"
        );
    }

    #[test]
    fn typing_hides_recent_databases_and_keeps_ranked_matches() {
        let mut state = State::default();
        state.databases = vec![
            "north_multitenant".into(),
            "north_multitenant_resume".into(),
            "north_archived".into(),
        ];
        state.recent_databases = vec!["north_archived".into()];
        state.database_search.text = "mult".into();
        assert_eq!(
            database_chooser_names(&state),
            ["north_multitenant", "north_multitenant_resume"],
            "the recent section yields to ranked matches while typing"
        );
    }

    #[test]
    fn recent_databases_listed_first() {
        let mut state = State::default();
        state.databases = vec!["alpha".into(), "beta".into(), "gamma".into()];
        state.recent_databases = vec!["gamma".into(), "beta".into()];
        assert_eq!(
            database_chooser_names(&state),
            ["gamma", "beta", "alpha"],
            "recent databases lead the chooser, then the rest of the catalog"
        );
    }

    #[test]
    fn chooser_dedups_recent_databases_and_keeps_row_indices_aligned() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.databases = vec!["alpha".into(), "beta".into(), "gamma".into()];
        state.recent_databases = vec!["alpha".into(), "alpha".into(), "beta".into()];
        state.database = Some("alpha".into());
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let trigger = rect_for(&rt, "database-select-trigger");
        let (x, y) = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for step in 1..=30 {
            rt.frame(step as f64 / 60.0);
        }

        assert_eq!(
            database_chooser_names(&rt.state),
            ["alpha", "beta", "gamma"]
        );
        let row_elements: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("database-row-"))
            })
            .collect();
        assert_eq!(
            row_elements.len(),
            3,
            "duplicate recent names must not paint duplicate rows"
        );
        for (index, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
            let key = format!("database-row-{index}");
            let row = row_elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key.as_str()))
                .unwrap_or_else(|| panic!("missing {key}"));
            assert_eq!(row.label.as_deref(), Some(*name));
        }
        let selected_fill = row_elements
            .iter()
            .find(|e| e.key.as_deref() == Some("database-row-0"))
            .unwrap()
            .fill;
        assert_eq!(
            row_elements
                .iter()
                .filter(|e| e.fill == selected_fill)
                .count(),
            1,
            "exactly one row is selected"
        );

        rt.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        rt.frame(1.0);
        assert_eq!(rt.state.database_chooser_highlight.as_deref(), Some("beta"));
        let target = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("database-row-1"))
            .expect("scroll target row 1");
        assert_eq!(
            target.label.as_deref(),
            Some("beta"),
            "scroll index 1 targets the beta row"
        );
    }

    #[test]
    fn chooser_reload_does_not_restart_catalog_while_loading() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.database_select_open = true;
        state.database_catalog_loading = true;
        let mut rt = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let reload = rect_for(&rt, "database-chooser-reload");
        let (x, y) = (reload[0] + reload[2] / 2.0, reload[1] + reload[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.database_catalog_loading);
        assert_eq!(rt.state.database_catalog_error, None);
    }

    fn sidebar_state() -> State {
        let mut state = State::default();
        state.profile = Some("synthetic-profile".into());
        state.database = Some("synthetic-tenant".into());
        state.tables = vec!["customers".into(), "orders".into(), RAW_TABLE_NAME.into()];
        state.table = Some("customers".into());
        table_sidebar_navigation::record_visit(
            &mut state,
            "synthetic-profile",
            "synthetic-tenant",
            "customers",
        );
        table_sidebar_navigation::record_visit(
            &mut state,
            "synthetic-profile",
            "synthetic-tenant",
            "customers",
        );
        tabs_host::initialize(&mut state, None);
        state
    }

    /// Same catalog and chrome as `sidebar_state`, with no recent-table history.
    fn catalog_state(tables: &[&str]) -> State {
        let mut state = State::default();
        state.profile = Some("synthetic-profile".into());
        state.database = Some("synthetic-tenant".into());
        state.tables = tables.iter().map(|name| (*name).to_owned()).collect();
        state.table = tables.first().map(|name| (*name).to_owned());
        tabs_host::initialize(&mut state, None);
        state
    }

    fn mounted(state: State) -> Runtime<State> {
        let mut runtime = Runtime::new(state, sidebar_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(crate::copy_shortcut);
        runtime.frame(0.0);
        runtime
    }

    #[test]
    fn sidebar_list_memo_survives_unrelated_state_changes() {
        let mut runtime = mounted(sidebar_state());
        let builds = table_sidebar_build_count();
        assert!(builds > 0, "the first frame builds the list");
        runtime.state.status = "unrelated status".into();
        runtime.invalidate();
        runtime.frame(1.0);
        assert_eq!(
            table_sidebar_build_count(),
            builds,
            "an unrelated state change must reuse the memoised list"
        );
        runtime.state.table_search.replace_text("or".to_owned());
        runtime.invalidate();
        runtime.frame(1.0);
        assert!(
            table_sidebar_build_count() > builds,
            "a search change invalidates the memo"
        );
    }

    fn texts(runtime: &Runtime<State>) -> Vec<String> {
        runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .collect()
    }

    /// Table rows in vertical order, matching what the user sees.
    fn rendered_row_order(runtime: &Runtime<State>) -> Vec<String> {
        let catalog = runtime.state.tables.clone();
        let mut rows: Vec<(f32, String)> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| {
                let key = element.key?;
                catalog.contains(&key).then_some((element.rect[1], key))
            })
            .collect();
        rows.sort_by(|left, right| left.0.total_cmp(&right.0));
        let mut names: Vec<String> = Vec::new();
        for (_, key) in rows {
            if !names.contains(&key) {
                names.push(key);
            }
        }
        names
    }

    fn context_count(runtime: &Runtime<State>) -> String {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("table-context-count"))
            .and_then(|element| element.text)
            .expect("table context count")
    }

    fn sidebar_view(state: &State, cx: &mut Cx<State>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        let c = &kit.c;
        let max_width = cx
            .layout_with("synthetic-shell", |rect| sidebar_max_width(rect[2]))
            .unwrap_or(520.0);
        row()
            .key("synthetic-shell")
            .w_full()
            .h_full()
            .fill(c.page)
            .child(
                col()
                    .key("synthetic-table-sidebar")
                    .w(sidebar_width(state.sidebar_width, max_width))
                    .h_full()
                    .fill(c.layer_01)
                    .child(table_sidebar(state, kit)),
            )
            .child(sidebar_divider(max_width, kit))
            .child(
                col()
                    .key("synthetic-shell-detail")
                    .grow(1.0)
                    .h_full()
                    .child(
                        row()
                            .key("synthetic-shell-tabs")
                            .h(38.0)
                            .w_full()
                            .px(14.0)
                            .center_y()
                            .child(text("customers").font(kit.ty.ui_medium).color(c.text_base)),
                    )
                    .child(
                        col()
                            .key("synthetic-shell-table")
                            .grow(1.0)
                            .padding(18.0)
                            .gap(crate::theme::size::gap_sm)
                            .child(text("customers").font(kit.ty.ui_medium).color(c.text_base))
                            .child(
                                row()
                                    .w_full()
                                    .h(30.0)
                                    .gap(1.0)
                                    .child(
                                        text("id")
                                            .grow(1.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_muted),
                                    )
                                    .child(
                                        text("email")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_muted),
                                    )
                                    .child(
                                        text("created_at")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_muted),
                                    ),
                            )
                            .child(
                                row()
                                    .w_full()
                                    .h(30.0)
                                    .gap(1.0)
                                    .child(
                                        text("1042")
                                            .grow(1.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    )
                                    .child(
                                        text("ava@example.test")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    )
                                    .child(
                                        text("2026-11-09")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    ),
                            )
                            .child(
                                row()
                                    .w_full()
                                    .h(30.0)
                                    .gap(1.0)
                                    .child(
                                        text("1043")
                                            .grow(1.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    )
                                    .child(
                                        text("ben@example.test")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    )
                                    .child(
                                        text("2026-11-08")
                                            .grow(2.0)
                                            .padding(7.0)
                                            .fill(c.layer_01)
                                            .color(c.text_base),
                                    ),
                            ),
                    ),
            )
    }

    fn runtime() -> Runtime<State> {
        mounted(sidebar_state())
    }

    fn click(runtime: &mut Runtime<State>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing sidebar element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn key(runtime: &mut Runtime<State>, key: Key) {
        runtime.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    fn type_text(runtime: &mut Runtime<State>, value: &str) {
        for character in value.chars() {
            key(runtime, Key::Text(character.to_string()));
        }
    }

    #[test]
    fn mounted_sidebar_recent_search_keyboard_preview_and_return_are_canonical() {
        let clipboard = rune::clipboard::memory();
        clipboard.set_text("clipboard survives search commands");
        let mut runtime = runtime();
        runtime.use_clipboard(&clipboard);
        click(&mut runtime, "table-search");
        type_text(&mut runtime, "orders");
        assert_eq!(runtime.state.table_search.text, "orders");

        let visible = table_sidebar_navigation::visible_names(&runtime.state);
        assert_eq!(visible, ["customers", "orders"]);
        let generation = runtime.state.page_generation;
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers")
        );
        key(&mut runtime, Key::Up);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers")
        );
        runtime.state.table_sidebar_highlight = None;
        key(&mut runtime, Key::Up);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("orders")
        );
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("orders")
        );
        key(&mut runtime, Key::Up);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers")
        );
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("orders")
        );
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("orders")
        );
        assert_eq!(
            runtime.state.page_generation, generation,
            "highlight must not request a page"
        );
        assert_eq!(
            runtime.state.table_search.text, "orders",
            "arrows retain search text and focus"
        );
        key(&mut runtime, Key::Command('a'));
        key(&mut runtime, Key::Command('c'));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("orders")
        );
        assert_eq!(runtime.state.table_search.text, "orders");

        key(&mut runtime, Key::Enter);
        assert_eq!(runtime.state.table.as_deref(), Some("orders"));
        assert_eq!(
            runtime.state.table_search.text, "",
            "choosing a table clears the sidebar search"
        );
    }

    fn focused_key(runtime: &Runtime<State>) -> Option<String> {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .and_then(|element| element.key)
    }

    #[test]
    fn mounted_sidebar_list_is_one_tab_stop_with_home_end_paging_menu_and_settings() {
        let clipboard = rune::clipboard::memory();
        let mut runtime = mounted(sidebar_state());
        runtime.use_clipboard(&clipboard);
        click(&mut runtime, "table-search");

        key(&mut runtime, Key::Tab);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("table-sidebar-list"),
            "Tab reaches the virtualised table list as one stop"
        );

        runtime.state.table_sidebar_highlight = None;
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers")
        );
        key(&mut runtime, Key::End);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some(RAW_TABLE_NAME),
            "End goes to the last visible table"
        );
        key(&mut runtime, Key::PageUp);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers"),
            "Page Up moves a screen toward the top"
        );
        key(&mut runtime, Key::PageDown);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some(RAW_TABLE_NAME)
        );
        key(&mut runtime, Key::Home);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers"),
            "Home goes to the first visible table"
        );

        runtime.key(KeyEvent {
            key: Key::ContextMenu,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        let menu = runtime
            .popup_menu()
            .expect("the Menu key opens the row menu");
        assert!(
            menu.find("toggle-pin-table").is_some(),
            "the highlighted row's actions are in the menu"
        );
        runtime
            .resolve_popup(Some("copy-table-name"))
            .expect("menu answer");
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("customers"),
            "the menu acts on the highlighted row"
        );

        key(&mut runtime, Key::Tab);
        assert_eq!(focused_key(&runtime).as_deref(), Some("route-settings"));
        key(&mut runtime, Key::Enter);
        assert_eq!(runtime.state.route, crate::Route::Settings);
    }

    #[test]
    fn command_click_opens_exactly_one_new_tab_and_keeps_source_browse_state() {
        let mut state = sidebar_state();
        state.browse.offset = 42;
        state.browse.page_size = BrowsePageSize::Fifty;
        tabs_host::navigation_changed(&mut state);
        let source_id = state.tabs.as_ref().unwrap().active().id.clone();
        let mut runtime = Runtime::new(state, sidebar_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.physical_input(rune::PhysicalInput::Modifiers(rune::Mods {
            cmd: true,
            logo: true,
            ..Default::default()
        }));
        click(&mut runtime, "orders");

        let tabs = runtime.state.tabs.as_ref().unwrap();
        assert_eq!(
            tabs.tabs().len(),
            2,
            "Cmd-click creates exactly one target tab"
        );
        assert_eq!(tabs.tabs()[0].id, source_id);
        assert_eq!(tabs.tabs()[0].identity.table.as_deref(), Some("customers"));
        assert_eq!(tabs.active().identity.table.as_deref(), Some("orders"));
        let source_session = runtime.state.ui_sessions.get(&format!(
            "{source_id}:{}",
            grid_table_key("synthetic-profile", "synthetic-tenant", "customers")
        ));
        assert_eq!(source_session.offset, 42);
        assert_eq!(source_session.page_size, BrowsePageSize::Fifty);
    }

    #[test]
    fn single_click_activates_immediately_without_writing_clipboard() {
        let clipboard = rune::clipboard::memory();
        clipboard.set_text("keep this clipboard text");
        let mut runtime = runtime();
        runtime.use_clipboard(&clipboard);

        click(&mut runtime, RAW_TABLE_NAME);

        assert_eq!(runtime.state.table.as_deref(), Some(RAW_TABLE_NAME));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("keep this clipboard text")
        );
    }

    #[test]
    fn double_click_opens_a_new_tab_and_each_click_activates_without_waiting() {
        let clipboard = rune::clipboard::memory();
        clipboard.set_text("keep this clipboard text");
        let mut runtime = runtime();
        runtime.use_clipboard(&clipboard);

        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(RAW_TABLE_NAME))
            .expect("mounted raw table row")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.table.as_deref(), Some(RAW_TABLE_NAME));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("keep this clipboard text")
        );

        let tabs_before = runtime.state.tabs.as_ref().expect("tabs").tabs().len();
        runtime.frame(0.1);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        assert_eq!(
            runtime.state.tabs.as_ref().expect("tabs").tabs().len(),
            tabs_before + 1,
            "double click opens the table in a new tab"
        );
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("keep this clipboard text"),
            "opening a tab does not touch the clipboard"
        );
    }

    #[test]
    fn context_menu_copies_the_clicked_row_even_when_another_table_is_selected() {
        let clipboard = rune::clipboard::memory();
        clipboard.set_text("keep this clipboard text");
        let mut runtime = runtime();
        runtime.use_clipboard(&clipboard);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(RAW_TABLE_NAME))
            .expect("mounted raw table row")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);

        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.table.as_deref(), Some("customers"));
        assert_eq!(
            runtime
                .popup_menu()
                .and_then(|menu| menu.find("copy-table-name"))
                .map(PopupItem::title),
            Some("Copy Table Name")
        );
        runtime
            .resolve_popup(Some("copy-table-name"))
            .expect("Copy Table Name menu item");
        runtime.frame(1.0 / 60.0);

        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(RAW_TABLE_NAME)
        );
        assert_eq!(runtime.state.table.as_deref(), Some("customers"));
    }

    #[test]
    fn search_field_keeps_normal_text_copy_behavior() {
        let clipboard = rune::clipboard::memory();
        clipboard.set_text("previous clipboard text");
        let mut runtime = runtime();
        runtime.use_clipboard(&clipboard);
        click(&mut runtime, "table-search");
        for character in "search me".chars() {
            key(&mut runtime, Key::Text(character.to_string()));
        }
        key(&mut runtime, Key::Command('a'));
        key(&mut runtime, Key::Command('c'));

        assert_eq!(runtime.state.table_search.text, "search me");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("search me")
        );
    }

    #[test]
    fn context_menu_mounts_all_swift_actions_for_clicked_row_without_selecting_it() {
        let mut runtime = runtime();
        let rect = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(RAW_TABLE_NAME))
            .expect("clicked row")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        let menu = runtime.popup_menu().expect("context menu");
        for id in [
            "copy-table-name",
            "copy-create-table-sql",
            "open-without-saved-filters",
            "forget-saved-filters",
            "export-csv",
            "export-json",
            "export-jsonl",
            "export-sql",
        ] {
            assert!(menu.find(id).is_some(), "missing menu action {id}");
        }
        assert_eq!(runtime.state.table.as_deref(), Some("customers"));
        assert_eq!(
            menu.find("copy-create-table-sql").map(PopupItem::title),
            Some("Copy CREATE TABLE SQL")
        );
    }

    #[test]
    fn open_without_filters_uses_clicked_target_and_clears_live_filter_state() {
        let mut runtime = runtime();
        runtime
            .state
            .browse
            .filters
            .push(my_dbms_ffi::TableFilterInput {
                column: "id".into(),
                operator: my_dbms_ffi::TableFilterOperator::Equal,
                value: Some("9".into()),
                second_value: None,
            });
        runtime.state.browse.sort = Some(my_dbms_ffi::TableSortInput {
            column: "id".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        });
        let rect = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(RAW_TABLE_NAME))
            .expect("clicked row")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime
            .resolve_popup(Some("open-without-saved-filters"))
            .expect("open action");
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.table.as_deref(), Some(RAW_TABLE_NAME));
        assert!(runtime.state.browse.filters.is_empty());
        assert!(runtime.state.browse.sort.is_none());
        assert!(runtime.state.sidebar_bypass_target.is_none());
    }

    #[test]
    fn worker_sql_completion_uses_clicked_target_and_rejects_stale_context() {
        let mut runtime = runtime();
        let target =
            table_sidebar_host::target(&runtime.state, RAW_TABLE_NAME).expect("clicked target");
        let generation = runtime.state.table_sidebar.generation;
        runtime.state.table = Some("orders".into());
        assert!(table_sidebar_host::apply_create_sql_result(
            &mut runtime.state,
            &target,
            generation,
            Ok::<_, ()>("CREATE TABLE `audit log` (...)".to_owned()),
            &mut Tx::default(),
        ));
        assert_eq!(runtime.state.status, "CREATE TABLE SQL copied");

        runtime.state.status = "newer action status".into();
        runtime.state.database = Some("other-tenant".into());
        assert!(!table_sidebar_host::apply_create_sql_result(
            &mut runtime.state,
            &target,
            generation,
            Ok::<_, ()>("stale SQL".to_owned()),
            &mut Tx::default(),
        ));
        assert_eq!(runtime.state.status, "newer action status");
        assert_eq!(runtime.state.table.as_deref(), Some("orders"));
    }

    #[test]
    fn full_export_dispatch_keeps_clicked_target_and_requested_format() {
        let mut state = sidebar_state();
        let target = table_sidebar_host::target(&state, RAW_TABLE_NAME).expect("clicked target");
        assert_eq!(target.table, RAW_TABLE_NAME);
        assert_eq!(
            table_sidebar_host::export_format("export-jsonl"),
            Some(complete_table_export_host::Format::JsonLines)
        );
        table_sidebar_host::dispatch(&mut state, target, Some("export-jsonl"), &mut Tx::default());
        assert_eq!(state.table.as_deref(), Some("customers"));
        assert!(state.status.contains("engine"));
    }

    #[test]
    fn forget_saved_filters_replaces_preference_with_empty_without_changing_browse_session() {
        let preference = table_sidebar_host::empty_saved_preference();
        assert!(preference.filters.is_empty());
        assert!(preference.sort.is_none());
        let mut state = sidebar_state();
        let filter = my_dbms_ffi::TableFilterInput {
            column: "id".into(),
            operator: my_dbms_ffi::TableFilterOperator::Equal,
            value: Some("4".into()),
            second_value: None,
        };
        state.browse.filters = vec![filter.clone()];
        let target = table_sidebar_host::target(&state, RAW_TABLE_NAME).unwrap();
        table_sidebar_host::dispatch(
            &mut state,
            target,
            Some("forget-saved-filters"),
            &mut Tx::default(),
        );
        assert_eq!(state.browse.filters, vec![filter.clone()]);
        assert_eq!(state.table.as_deref(), Some("customers"));
        assert!(state.status.contains("engine"));
        let generation = state.table_sidebar.generation;
        let forget_target = table_sidebar_host::target(&state, RAW_TABLE_NAME).unwrap();
        assert!(table_sidebar_host::apply_forget_result(
            &mut state,
            &forget_target,
            generation,
            Ok::<_, ()>(()),
        ));
        assert_eq!(state.browse.filters, vec![filter]);
        assert_eq!(state.status, "Saved filters forgotten");
    }

    fn rect_for(runtime: &Runtime<State>, key: &str) -> [f32; 4] {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect
    }

    /// The widest scroll fade painted this frame, in points.
    fn max_fade(runtime: &Runtime<State>) -> f32 {
        runtime
            .instances
            .iter()
            .map(|instance| {
                let (widths, _) = rune::render::unpack_fade(instance.fade);
                widths.into_iter().fold(0.0, f32::max)
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn catalog_list_fades_only_while_it_overflows() {
        let short = mounted(catalog_state(&["customers", "orders"]));
        assert_eq!(
            max_fade(&short),
            0.0,
            "a catalog that fits keeps hard edges"
        );

        let names: Vec<String> = (0..200).map(|index| format!("table_{index:03}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let long = mounted(catalog_state(&refs));
        assert!(
            max_fade(&long) > 0.0,
            "an overflowing catalog fades its clipped edge"
        );
    }

    #[test]
    fn recent_rows_cap_at_eight_and_pinned_tables_render_once() {
        let mut state = sidebar_state();
        state.tables = (0..10).map(|index| format!("recent_{index}")).collect();
        let names = state.tables.clone();
        for name in &names {
            table_sidebar_navigation::record_visit(
                &mut state,
                "synthetic-profile",
                "synthetic-tenant",
                name,
            );
        }
        state.pinned_tables = vec![my_dbms_ffi::PinnedTableRecord {
            profile_id: "synthetic-profile".into(),
            database_name: "synthetic-tenant".into(),
            table_name: "recent_3".into(),
        }];

        let runtime = mounted(state);
        let labels = texts(&runtime);
        assert!(
            labels.iter().any(|label| label == "PINNED  1"),
            "pinned section: {labels:?}"
        );
        assert!(
            labels.iter().any(|label| label == "RECENT  7"),
            "recent list caps at 8 total, one moved to pinned: {labels:?}"
        );
        let rows = rendered_row_order(&runtime);
        assert_eq!(
            rows.iter().filter(|row| *row == "recent_3").count(),
            1,
            "a pinned table is not repeated in the recent list: {rows:?}"
        );
    }

    #[test]
    fn sidebar_drag_clamps_width_and_search_tracks_panel() {
        let mut runtime = mounted(sidebar_state());
        let divider = rect_for(&runtime, "sidebar-divider");
        let x = divider[0] + divider[2] / 2.0;
        let y = divider[1] + 100.0;
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_move(x + 100.0, y);
        runtime.frame(0.0);
        runtime.pointer_up(x + 100.0, y);
        runtime.frame(0.0);
        assert_eq!(runtime.state.sidebar_width, 260.0);
        let panel = rect_for(&runtime, "synthetic-table-sidebar");
        let search = rect_for(&runtime, "table-search");
        assert!(search[2] > 180.0 && search[0] + search[2] <= panel[0] + panel[2]);
        assert_eq!(sidebar_width(1.0, 520.0), 180.0);
        assert_eq!(sidebar_width(900.0, 520.0), 520.0);
        assert_eq!(sidebar_width(f32::NAN, 520.0), 360.0);
        assert_eq!(sidebar_width(f32::NAN, 180.0), 180.0);
        assert_eq!(sidebar_max_width(600.0), 180.0);
        assert_eq!(sidebar_max_width(900.0), 260.0);
        assert_eq!(sidebar_max_width(1280.0), 520.0);
        assert_eq!(sidebar_width(420.0, sidebar_max_width(600.0)), 180.0);
    }

    #[test]
    fn default_sidebar_is_wide_at_full_window_and_stays_narrow_at_minimum() {
        let mut runtime = Runtime::new(
            sidebar_state(),
            sidebar_view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let panel = rect_for(&runtime, "synthetic-table-sidebar");
        assert!((panel[2] - 360.0).abs() < 1.0, "{panel:?}");
        assert_eq!(runtime.state.sidebar_width, 0.0);

        runtime.state.sidebar_width = 180.0;
        runtime.invalidate();
        for step in 1..=60 {
            runtime.frame(step as f64 / 60.0);
        }
        let narrow = rect_for(&runtime, "synthetic-table-sidebar");
        assert!((narrow[2] - 180.0).abs() < 1.0, "{narrow:?}");

        let mut narrow_window = Runtime::new(
            sidebar_state(),
            sidebar_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        narrow_window.frame(0.0);
        assert!((rect_for(&narrow_window, "synthetic-table-sidebar")[2] - 260.0).abs() < 1.0);
    }

    #[test]
    fn long_context_names_stay_inside_panel_and_sections_are_separated() {
        let mut state = sidebar_state();
        state.database =
            Some("tenant_with_an_extremely_long_database_name_that_must_truncate_safely".into());
        let mut runtime = mounted(state);
        runtime.state.sidebar_width = 180.0;
        runtime.frame(0.0);
        let panel = rect_for(&runtime, "synthetic-table-sidebar");
        for key in [
            "table-context-profile",
            "table-context-database",
            "table-context-count",
            "table-search",
        ] {
            let rect = rect_for(&runtime, key);
            assert!(
                rect[0] >= panel[0] && rect[0] + rect[2] <= panel[0] + panel[2] + 0.1,
                "{key}: {rect:?} / {panel:?}"
            );
        }
        let runtime = mounted(sidebar_state());
        let recent = rect_for(&runtime, "table-section-recent");
        let separator = rect_for(&runtime, "table-section-separator-1");
        let other = rect_for(&runtime, "table-section-all");
        assert!(recent[1] < separator[1] && separator[1] + separator[3] <= other[1]);
    }

    #[test]
    fn table_heading_stays_inside_the_breadcrumb_at_minimum_window() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut rt = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect
        };
        let heading = rect("browse-table-heading");
        let viewport = rect("start-context-controls-scroll");
        assert!(
            heading[0] >= viewport[0] && heading[0] + heading[2] <= viewport[0] + viewport[2] + 0.5,
            "table heading must stay inside the breadcrumb viewport: {heading:?} / {viewport:?}"
        );
        let badge = rect("access-mode-badge");
        assert!(
            badge[2] < 30.0,
            "the compact breadcrumb keeps only the access dot: {badge:?}"
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut wide = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        wide.frame(0.0);
        let elements = wide.elements();
        let connection = elements
            .iter()
            .find(|element| {
                element.text.as_deref() == Some("Fixture connection")
                    && element.path.contains("start-context-controls")
            })
            .expect("connection name at full width");
        assert!(
            connection.rect[2] > 80.0,
            "the old fixed 80 px cap is gone: {:?}",
            connection.rect
        );
    }

    #[test]
    fn faded_breadcrumb_stays_bounded_and_keeps_full_text_at_both_sizes() {
        let long_name = "tenant_with_an_extremely_long_name_that_must_truncate_safely";
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            state.profiles = vec![my_dbms_ffi::ConnectionProfileRecord {
                id: "p".into(),
                name: long_name.into(),
                host: "db.invalid".into(),
                port: 3306,
                username: "test".into(),
                access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
                tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine: my_dbms_ffi::ProfileEngine::MySql,
                d1_account_id: None,
            }];
            state.profile = Some("p".into());
            state.database = Some("tenant".into());
            state.table = Some(long_name.into());
            let mut rt = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            let heading = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("browse-table-heading"))
                .unwrap();
            assert_eq!(heading.text.as_deref(), Some(long_name));
            assert!(
                heading.rect[2] <= 180.0 + 0.1,
                "faded table heading escaped max width: {:?}",
                heading.rect
            );
            let connection = elements.iter().find(|e| {
                e.text.as_deref() == Some(long_name)
                    && e.key.is_none()
                    && e.path.contains("start-context-controls")
            });
            if size.0 >= 1000.0 {
                let connection =
                    connection.expect("faded breadcrumb keeps the full connection name");
                let viewport = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some("start-context-controls-scroll"))
                    .unwrap()
                    .rect;
                assert!(
                    connection.rect[2] > 80.0,
                    "the connection name uses the available space: {:?}",
                    connection.rect
                );
                assert!(
                    connection.rect[0] >= viewport[0]
                        && connection.rect[0] + connection.rect[2]
                            <= viewport[0] + viewport[2] + 0.1,
                    "connection name stays inside the breadcrumb viewport: {:?} / {viewport:?}",
                    connection.rect
                );
            } else {
                assert!(
                    connection.is_none_or(|e| e.visible[2] <= 0.0),
                    "the compact breadcrumb moves the connection identity into its menu: {connection:?}"
                );
                assert!(elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("connection-context-trigger")));
            }
        }
    }

    #[test]
    fn selected_cached_context_shows_real_disconnected_status() {
        let mut runtime = Runtime::new(
            sidebar_state(),
            sidebar_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Disconnected")));
        let count = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("table-context-count"))
            .unwrap();
        let search = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("table-search"))
            .unwrap();
        assert!(count.rect[1] < search.rect[1]);
    }

    #[test]
    fn connection_status_does_not_infer_health_from_catalog_or_retained_page() {
        let mut state = sidebar_state();
        // A catalog may be available after a successful request, without a
        // selected page. Its source may also have been the cache.
        state.has_page = false;
        state.status = "Choose a table".into();
        let mut runtime = mounted(state);
        assert!(texts(&runtime).contains(&"Disconnected".to_owned()));

        // A failed refresh can leave the previously displayed page mounted.
        // An unrelated error must not change the health label.
        runtime.state.has_page = true;
        runtime.state.status = "Browse failed".into();
        runtime.state.error = Some("Synthetic connection failure".into());
        runtime.frame(0.0);
        assert!(texts(&runtime).contains(&"Disconnected".to_owned()));

        // Switching contexts must not turn a retained page into proof of the
        // new context's connection status either.
        runtime.state.profile = Some("another-profile".into());
        runtime.state.database = Some("another-tenant".into());
        runtime.frame(0.0);
        assert!(texts(&runtime).contains(&"Disconnected".to_owned()));
    }

    #[test]
    fn connected_status_shows_connected_label_with_a_loaded_page() {
        let mut state = sidebar_state();
        state.has_page = true;
        state.connection_status = ConnectionStatus::Connected;
        let runtime = mounted(state);
        let label = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("table-context-status"))
            .expect("table sidebar status label is mounted");
        assert_eq!(label.text.as_deref(), Some("Connected"));
        assert!(!texts(&runtime)
            .iter()
            .any(|text| text == "Connection status unknown"));
    }

    #[test]
    fn failed_status_shows_red_failed_label() {
        let mut state = sidebar_state();
        state.connection_status = ConnectionStatus::Failed;
        let runtime = mounted(state);
        let label = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("table-context-status"))
            .expect("table sidebar status label is mounted");
        assert_eq!(label.text.as_deref(), Some("Failed"));
        assert_eq!(
            label.text_color,
            Some(app_kit(&runtime.state, true).c.danger.fg)
        );
    }

    #[test]
    fn synthetic_sidebar_png_and_element_tree_render_at_both_shell_sizes() {
        use rune::tooling::{headless, Args};

        let artifact_dir =
            std::env::temp_dir().join(format!("mydbms-rune-sidebar-{}", std::process::id()));
        std::fs::create_dir_all(&artifact_dir).expect("create sidebar visual QA directory");
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let png_path = artifact_dir.join(format!("sidebar-{width}x{height}.png"));
            let tree_path = artifact_dir.join(format!("sidebar-{width}x{height}.tree.json"));
            let args = Args::parse_from(
                [
                    "--snap".into(),
                    png_path.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree_path.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = AppSpec::new(
                "MyDBMS Rune table sidebar",
                (width as f32, height as f32),
                sidebar_state,
                sidebar_view,
            );
            headless(App::new(spec).windowless(), args);

            let png = std::fs::read(png_path).expect("synthetic sidebar PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            let tree = std::fs::read_to_string(tree_path).expect("synthetic sidebar element tree");
            for key in [
                "table-context",
                "table-context-divider",
                "table-section-recent",
                "table-section-all",
                "table-search",
                "customers",
                "orders",
                "audit log",
                "日本語",
            ] {
                assert!(
                    tree.contains(key),
                    "missing {key:?} at {width}x{height}: {tree}"
                );
            }
        }
    }

    #[test]
    fn recent_rows_are_not_relabelled_all_tables_and_each_row_appears_once() {
        let runtime = runtime();
        let labels = texts(&runtime);

        assert!(labels.iter().any(|label| label == "RECENT  1"));
        assert!(labels.iter().any(|label| label == "OTHER TABLES  2"));
        assert!(
            !labels.iter().any(|label| label.starts_with("ALL TABLES")),
            "recent rows are a separate section, so no section may claim all tables: {labels:?}"
        );
        assert_eq!(
            rendered_row_order(&runtime),
            table_sidebar_navigation::visible_names(&runtime.state),
            "rendered rows must match the keyboard row model"
        );
    }

    #[test]
    fn catalog_without_history_labels_the_whole_section_all_tables() {
        let runtime = mounted(catalog_state(&["customers", "orders", RAW_TABLE_NAME]));
        let labels = texts(&runtime);

        assert!(labels.iter().any(|label| label == "ALL TABLES  3"));
        assert!(!labels.iter().any(|label| label.starts_with("RECENT")));
        assert!(!labels.iter().any(|label| label.starts_with("OTHER TABLES")));
        assert_eq!(
            rendered_row_order(&runtime),
            ["customers", "orders", RAW_TABLE_NAME]
        );
    }

    #[test]
    fn table_context_count_uses_singular_and_plural_nouns() {
        for (tables, expected) in [
            (vec![], "0 tables"),
            (vec!["customers"], "1 table"),
            (vec!["customers", "orders"], "2 tables"),
        ] {
            let runtime = mounted(catalog_state(&tables));
            assert_eq!(
                context_count(&runtime),
                expected,
                "context count for {tables:?}"
            );
        }
    }

    #[test]
    fn table_context_count_shows_filtered_of_total_while_filter_active() {
        let state = catalog_state(&["customers", "orders", RAW_TABLE_NAME]);
        assert_eq!(context_count(&mounted(state)), "3 tables");

        let mut state = catalog_state(&["customers", "orders", RAW_TABLE_NAME]);
        state.table_search.text = "order".into();
        let runtime = mounted(state);
        assert_eq!(context_count(&runtime), "1 of 3 tables");
        let labels = texts(&runtime);
        assert!(labels.iter().any(|label| label == "ALL TABLES  1"));
    }

    #[test]
    fn search_without_history_explains_that_no_tables_match() {
        let mut state = catalog_state(&["customers", "orders"]);
        state.table_search.text = "zzz".into();
        let mut runtime = mounted(state);

        let labels = texts(&runtime);
        assert!(
            labels
                .iter()
                .any(|label| label == "No tables match \"zzz\""),
            "missing no-match empty state: {labels:?}"
        );
        assert!(runtime
            .elements()
            .into_iter()
            .any(|element| element.key.as_deref() == Some("table-empty-state")));
        assert!(rendered_row_order(&runtime).is_empty());
        assert!(!labels.iter().any(|label| label.starts_with("ALL TABLES")));

        key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.table_sidebar_highlight, None);
        assert_eq!(runtime.state.table.as_deref(), Some("customers"));
    }

    #[test]
    fn empty_catalog_is_distinguished_from_an_empty_search_result() {
        let mut state = catalog_state(&[]);
        state.table_search.text = "zzz".into();
        let runtime = mounted(state);
        let labels = texts(&runtime);

        assert!(labels
            .iter()
            .any(|label| label == "No tables in this database"));
        assert!(!labels
            .iter()
            .any(|label| label.starts_with("No tables match")));
        assert!(rendered_row_order(&runtime).is_empty());
    }

    #[test]
    fn loading_an_empty_catalog_does_not_claim_the_database_has_no_tables() {
        let mut state = catalog_state(&[]);
        state.loading = true;
        let runtime = mounted(state);

        assert!(texts(&runtime)
            .iter()
            .any(|label| label == "Loading tables…"));
    }

    #[test]
    fn search_matching_only_the_recent_row_keeps_one_row_and_zero_other_tables() {
        let mut runtime = runtime();
        click(&mut runtime, "table-search");
        type_text(&mut runtime, "customers");

        let labels = texts(&runtime);
        assert!(labels.iter().any(|label| label == "RECENT  1"));
        assert!(labels.iter().any(|label| label == "OTHER TABLES  0"));
        assert_eq!(rendered_row_order(&runtime), ["customers"]);
        assert!(!labels
            .iter()
            .any(|label| label.starts_with("No tables match")));
        assert_eq!(
            rendered_row_order(&runtime),
            table_sidebar_navigation::visible_names(&runtime.state)
        );
    }

    #[test]
    fn rendered_row_order_tracks_the_keyboard_model_while_searching() {
        let mut runtime = runtime();
        click(&mut runtime, "table-search");
        type_text(&mut runtime, "or");

        assert_eq!(
            rendered_row_order(&runtime),
            table_sidebar_navigation::visible_names(&runtime.state)
        );
        assert_eq!(rendered_row_order(&runtime), ["customers", "orders"]);

        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("customers"),
            "the first arrow lands on the first rendered row"
        );
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table_sidebar_highlight.as_deref(),
            Some("orders")
        );
        key(&mut runtime, Key::Enter);
        assert_eq!(runtime.state.table.as_deref(), Some("orders"));
    }

    #[test]
    fn catalog_truncation_predicates_track_the_engine_cap() {
        let full = vec!["n".to_owned(); CATALOG_TRUNCATION_THRESHOLD];
        let mut state = State::default();
        assert!(!table_catalog_is_truncated(&state));
        assert!(!database_catalog_is_truncated(&state));
        state.tables = full.clone();
        assert!(table_catalog_is_truncated(&state));
        state.databases = full;
        assert!(database_catalog_is_truncated(&state));
    }

    #[test]
    fn table_catalog_truncation_notice_appears_only_for_a_full_catalog() {
        let mut state = sidebar_state();
        state.tables = (0..CATALOG_TRUNCATION_THRESHOLD)
            .map(|index| format!("table_{index}"))
            .collect();
        state.table = Some("table_0".into());
        let runtime = mounted(state);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("table-catalog-truncation-notice") }));
        assert!(runtime.elements().iter().any(|element| {
            element.text.as_deref()
                == Some(
                    "Showing the first 5,000 tables. Reload tables to check for catalog changes.",
                )
        }));

        let mut small = sidebar_state();
        small.tables = vec!["table_0".into(), "table_1".into()];
        small.table = Some("table_0".into());
        let small_runtime = mounted(small);
        assert!(!small_runtime
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("table-catalog-truncation-notice") }));
    }

    #[test]
    fn database_catalog_truncation_notice_appears_only_for_a_full_catalog() {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.databases = (0..CATALOG_TRUNCATION_THRESHOLD)
            .map(|index| format!("database_{index}"))
            .collect();
        state.database_select_open = true;
        let mut runtime = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime.elements().iter().any(|element| {
            element.key.as_deref() == Some("database-catalog-truncation-notice")
        }));
        assert!(runtime.elements().iter().any(|element| {
            element.text.as_deref()
                == Some("Showing the supported first 5,000 databases. Filter to narrow the list.")
        }));

        let mut small = State::default();
        small.profile = Some("p".into());
        small.databases = vec!["database_0".into(), "database_1".into()];
        small.database_select_open = true;
        let mut small_runtime =
            Runtime::new(small, crate::view, (900.0, 620.0), Env::new(true, 1.0));
        small_runtime.frame(0.0);
        assert!(!small_runtime.elements().iter().any(|element| {
            element.key.as_deref() == Some("database-catalog-truncation-notice")
        }));
    }
}
