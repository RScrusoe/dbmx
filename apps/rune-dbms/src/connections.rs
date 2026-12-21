//! Presentation for the Connections sidebar and Quick Connect landing screen.
//!
//! The hierarchy and copy follow the Swift start screen. These functions only
//! render current typed state; opening a destination is dispatched by the host.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use my_dbms_ffi::{ConnectionProfileRecord, ProfileAccessMode, RecentQuickConnectRecord};
use rune::{
    col, el, icon, row, spacer, text, Color, Cursor, Cx, Drag, El, Key, Phase, ScrollSpec,
    TextStyle, Tx,
};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit};

use crate::profile_actions_host;
use crate::{show_settings, theme, ConnectionStatus, State};

/// A 16-point import glyph in the same view box and stroke family as the plus
/// beside it, so both header actions share one optical center. The theme's
/// download icon uses a 20-point view box and reads higher than the plus.
static IMPORT_ICON: rune::Icon = rune::Icon {
    name: "connection-import",
    view: 16.0,
    body: r#"<path d="M8 2.75V10.5M4.75 7.25L8 10.5L11.25 7.25M2.75 13.25H13.25" stroke="currentColor" stroke-linejoin="round" stroke-linecap="round"/>"#,
};

/// Presentation of the dedicated connection health. Both the Connections
/// footer badge and the table sidebar context line render from this single
/// source so their label, icon, and tone cannot drift apart. Health comes only
/// from `ConnectionStatus`, never from cached pages or generic error/loading
/// flags.
pub(crate) struct ConnectionStatusBadge {
    pub label: &'static str,
    pub icon: &'static rune::Icon,
    pub tint: Color,
}

pub(crate) fn connection_status_badge(
    status: ConnectionStatus,
    kit: &rune_kit::Kit,
) -> ConnectionStatusBadge {
    match status {
        ConnectionStatus::Connected => ConnectionStatusBadge {
            label: "Connected",
            icon: &rune_theme_opencode::icons::CIRCLE_CHECK,
            tint: kit.c.success.fg,
        },
        ConnectionStatus::Connecting => ConnectionStatusBadge {
            label: "Connecting…",
            icon: &rune_theme_opencode::icons::MONITOR,
            tint: kit.c.text_muted,
        },
        ConnectionStatus::Failed => ConnectionStatusBadge {
            label: "Failed",
            icon: &rune_theme_opencode::icons::CIRCLE_X,
            tint: kit.c.danger.fg,
        },
        ConnectionStatus::Disconnected => ConnectionStatusBadge {
            label: "Disconnected",
            icon: &rune_theme_opencode::icons::CIRCLE_X,
            tint: kit.c.danger.fg,
        },
    }
}

/// Shared, stale-status-aware tooltip so an old health reading is explainable.
pub(crate) fn connection_status_help(state: &State) -> String {
    match state.connection_status_changed_at {
        Some(changed_at) => format!(
            "Connection status changed {}s ago",
            crate::browse_refresh_host::monotonic_now()
                .saturating_sub(changed_at)
                .as_secs()
        ),
        None => "Connection status".to_owned(),
    }
}

/// Debug-only data for desktop render checks. These records are invented and
/// never reach persistent storage or a live connection.
#[cfg(any(debug_assertions, test))]
pub(crate) fn fixture_state() -> State {
    use my_dbms_ffi::{ProfileEngine, ProfileTlsMode};

    let mut state = State::default();
    state.profiles = (1..=10)
        .map(|index| ConnectionProfileRecord {
            id: format!("fixture-profile-{index:02}"),
            name: format!("Demo cluster {index:02}"),
            host: "db.example.invalid".into(),
            port: 3306,
            username: "demo-user".into(),
            access_mode: if index % 3 == 0 {
                ProfileAccessMode::ReadWrite
            } else {
                ProfileAccessMode::ReadOnly
            },
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: match index {
                1..=4 => None,
                5..=7 => Some("Staging".into()),
                _ => Some("Production".into()),
            },
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        })
        .collect();
    state.quick_connects = [
        (1, "tenant_01", "orders"),
        (2, "tenant_02", "events"),
        (5, "tenant_05", "customers"),
        (8, "tenant_08", "invoices"),
        (3, "tenant_03", "audit_log"),
    ]
    .into_iter()
    .map(
        |(profile, database_name, table_name)| RecentQuickConnectRecord {
            profile_id: format!("fixture-profile-{profile:02}"),
            database_name: database_name.into(),
            table_name: table_name.into(),
        },
    )
    .collect();
    state.quick_connects_loaded = true;
    state.saved_session = crate::startup_session::startup_session(
        None,
        Some(
            r#"{"tabs":[{"profileID":"fixture-profile-01","databaseName":"tenant_01","tableName":"orders"},{"profileID":"fixture-profile-05","databaseName":"tenant_05","tableName":"customers"},{"profileID":"fixture-profile-09","databaseName":null,"tableName":null}],"activeTabIndex":0}"#,
        ),
    );
    state
}

fn color(value: &str) -> Color {
    crate::theme::color(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileGroup {
    pub name: String,
    pub profiles: Vec<ConnectionProfileRecord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileListPresentation {
    Loading,
    Error,
    Empty,
    Profiles,
}

fn profile_list_presentation(
    profile_count: usize,
    loading: bool,
    has_error: bool,
) -> ProfileListPresentation {
    if profile_count > 0 {
        ProfileListPresentation::Profiles
    } else if loading {
        ProfileListPresentation::Loading
    } else if has_error {
        ProfileListPresentation::Error
    } else {
        ProfileListPresentation::Empty
    }
}

/// Name of the default group. Both grouping and color inheritance use it so a
/// connection with no folder always inherits the same color.
pub(crate) const ROOT_GROUP: &str = "Connections";

fn group_name(folder: Option<&str>) -> &str {
    folder
        .map(str::trim)
        .filter(|folder| !folder.is_empty())
        .unwrap_or(ROOT_GROUP)
}

fn folder_from_group(name: &str) -> Option<String> {
    (name != ROOT_GROUP).then(|| name.to_owned())
}

/// Mirrors Swift's default-first folder grouping and natural numeric ordering.
pub fn group_profiles(profiles: &[ConnectionProfileRecord]) -> Vec<ProfileGroup> {
    let mut grouped = BTreeMap::<String, Vec<ConnectionProfileRecord>>::new();
    for profile in profiles {
        grouped
            .entry(group_name(profile.folder.as_deref()).to_owned())
            .or_default()
            .push(profile.clone());
    }

    let mut groups = grouped
        .into_iter()
        .map(|(name, mut profiles)| {
            profiles.sort_by(|left, right| natural_cmp(&left.name, &right.name));
            ProfileGroup { name, profiles }
        })
        .collect::<Vec<_>>();
    groups.sort_by(
        |left, right| match (left.name == ROOT_GROUP, right.name == ROOT_GROUP) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => natural_cmp(&left.name, &right.name),
        },
    );
    groups
}

/// Decode the durable folder-color object. Any malformed payload degrades to an
/// empty map instead of blocking startup.
pub fn decode_folder_colors(json: Option<&str>) -> HashMap<String, String> {
    let Some(json) = json else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return HashMap::new();
    };
    let serde_json::Value::Object(entries) = value else {
        return HashMap::new();
    };
    entries
        .into_iter()
        .filter_map(|(folder, token)| token.as_str().map(|token| (folder, token.to_owned())))
        .collect()
}

/// Encode the whole folder-color object for one durable write.
pub fn encode_folder_colors(colors: &HashMap<String, String>) -> String {
    let entries: serde_json::Map<String, serde_json::Value> = colors
        .iter()
        .map(|(folder, token)| (folder.clone(), serde_json::Value::String(token.clone())))
        .collect();
    serde_json::Value::Object(entries).to_string()
}

/// A connection's own tag wins; otherwise it inherits its effective folder's
/// color. A folderless connection inherits the root group's color.
pub fn connection_display_color<'a>(
    profile: &ConnectionProfileRecord,
    color_tags: &'a HashMap<String, String>,
    folder_colors: &'a HashMap<String, String>,
) -> Option<&'a str> {
    if let Some(token) = color_tags.get(&profile.id) {
        return Some(token.as_str());
    }
    folder_colors
        .get(group_name(profile.folder.as_deref()))
        .map(String::as_str)
}

/// Resolve the folder under a drag point. A folder block takes precedence; the
/// root bounds (sidebar header plus list) catch drops outside every folder.
/// `Some(None)` is root.
fn resolve_drop_target(
    point: [f32; 2],
    group_bounds: &[(Option<String>, Option<[f32; 4]>)],
    root: Option<[f32; 4]>,
) -> Option<Option<String>> {
    for (target, rect) in group_bounds {
        if let Some([x, y, w, h]) = rect {
            if point[0] >= *x && point[0] <= *x + *w && point[1] >= *y && point[1] <= *y + *h {
                return Some(target.clone());
            }
        }
    }
    if let Some([x, y, w, h]) = root {
        if point[0] >= x && point[0] <= x + w && point[1] >= y && point[1] <= y + h {
            return Some(None);
        }
    }
    None
}

/// Clear every trace of an in-flight connection drag.
fn clear_connection_drag(state: &mut State) {
    state.connection_drag_profile_id = None;
    state.connection_drag_point = None;
    state.connection_drop_target = None;
}

/// The connection row that follows the pointer during a drag. Purely visual:
/// hit testing stays on the real rows and folders underneath.
fn connection_drag_ghost(point: [f32; 2], name: &str, kit: &Kit) -> El {
    row()
        .key("connection-drag-ghost")
        .absolute(point[0] + 14.0, point[1] + 6.0)
        .w(208.0)
        .h(32.0)
        .px(8.0)
        .gap(7.0)
        .center_y()
        .radius(6.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
        .shadow(6.0, 16.0, rune::Color::BLACK)
        .opacity(0.95)
        .a11y_hidden()
        .child(icon(&rune_theme_opencode::icons::MONITOR, 15.0).color(kit.c.icon_muted))
        .child(
            text(name.to_owned())
                .font(kit.ty.ui)
                .color(kit.c.text_base)
                .truncate(),
        )
}

/// Bounding box of the root drop areas that are mounted this frame.
fn union_rect(first: Option<[f32; 4]>, second: Option<[f32; 4]>) -> Option<[f32; 4]> {
    match (first, second) {
        (Some(a), Some(b)) => {
            let x = a[0].min(b[0]);
            let y = a[1].min(b[1]);
            let right = (a[0] + a[2]).max(b[0] + b[2]);
            let bottom = (a[1] + a[3]).max(b[1] + b[3]);
            Some([x, y, right - x, bottom - y])
        }
        (Some(rect), None) | (None, Some(rect)) => Some(rect),
        (None, None) => None,
    }
}

/// Serializes folder-color writes and always lands the newest value, so rapid
/// clicks cannot let an older worker overwrite a newer choice.
static FOLDER_COLOR_WRITES: Mutex<()> = Mutex::new(());
static PENDING_FOLDER_COLORS: Mutex<Option<String>> = Mutex::new(None);

fn persist_folder_colors(engine: Arc<my_dbms_ffi::ExplorerEngine>, value: String) {
    *PENDING_FOLDER_COLORS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(value);
    std::thread::spawn(move || {
        let _serialized = FOLDER_COLOR_WRITES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(value) = PENDING_FOLDER_COLORS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        else {
            return;
        };
        let _ = engine.write_app_setting(crate::settings::keys::FOLDER_COLORS.to_owned(), value);
    });
}

/// Set or clear a folder color, then persist the whole object off the UI thread.
/// The profile record and its access mode are never touched.
pub(crate) fn set_folder_color(state: &mut State, folder: String, token: Option<String>) {
    match &token {
        Some(token) => {
            state.folder_colors.insert(folder.clone(), token.clone());
        }
        None => {
            state.folder_colors.remove(&folder);
        }
    }
    state.folder_color_menu = None;
    if let Some(engine) = state.engine.clone() {
        persist_folder_colors(engine, encode_folder_colors(&state.folder_colors));
    }
}

/// Recent destinations are only actionable while their saved profile exists.
pub fn available_destinations<'a>(
    profiles: &'a [ConnectionProfileRecord],
    destinations: &'a [RecentQuickConnectRecord],
) -> Vec<&'a RecentQuickConnectRecord> {
    let profile_ids = profiles
        .iter()
        .map(|profile| profile.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    destinations
        .iter()
        .filter(|destination| profile_ids.contains(destination.profile_id.as_str()))
        .collect()
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let mut a = left.chars().peekable();
    let mut b = right.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut an = String::new();
                let mut bn = String::new();
                while a.peek().is_some_and(char::is_ascii_digit) {
                    an.push(a.next().expect("peeked digit"));
                }
                while b.peek().is_some_and(char::is_ascii_digit) {
                    bn.push(b.next().expect("peeked digit"));
                }
                let asig = an.trim_start_matches('0');
                let bsig = bn.trim_start_matches('0');
                let numeric = asig.len().cmp(&bsig.len()).then_with(|| asig.cmp(bsig));
                if numeric != Ordering::Equal {
                    return numeric;
                }
                let padded = an.len().cmp(&bn.len());
                if padded != Ordering::Equal {
                    return padded;
                }
            }
            (Some(ac), Some(bc)) => {
                let folded = ac.to_lowercase().cmp(bc.to_lowercase());
                if folded != Ordering::Equal {
                    return folded;
                }
                a.next();
                b.next();
            }
        }
    }
}

/// Compact inline palette for one folder header. `None` clears the color.
/// A single swatch strip keeps the menu short enough to stay inside the
/// sidebar viewport, unlike a stacked list of nine labeled rows.
fn folder_color_menu(folder: &str, current: Option<&str>, kit: &Kit) -> El {
    let mut menu = row()
        .key(format!("folder-color-menu-{folder}"))
        .gap(1.0)
        .padding(4.0)
        .radius(7.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
        .shadow(4.0, 10.0, rune::Color::BLACK)
        .ml(12.0);
    for (index, label) in crate::profile_editor::COLOR_TAG_LABELS.iter().enumerate() {
        let token = crate::profile_editor::color_tag_token(label)
            .flatten()
            .map(str::to_owned);
        let folder_for_option = folder.to_owned();
        let selected = token.as_deref() == current;
        let swatch = match token.as_deref().and_then(crate::profile_editor::color_tag) {
            Some(hex) => el().w(12.0).h(12.0).radius(6.0).fill(color(hex)),
            None => el()
                .w(12.0)
                .h(12.0)
                .radius(6.0)
                .border(1.0, kit.c.border_muted),
        };
        let mut option = row()
            .key(format!("folder-color-option-{folder}-{index}"))
            .w(22.0)
            .h(22.0)
            .center()
            .radius(5.0)
            .hover(kit.c.layer_02)
            .press(kit.c.layer_03)
            .cursor(Cursor::Pointer)
            .role("button")
            .help(format!("Folder color: {label}"))
            .label(format!("Folder color {label}"))
            .child(swatch);
        if selected {
            option = option.border(1.0, kit.c.text_accent);
        }
        menu = menu.child(kit.interactive(option).on_press(move |state: &mut State| {
            set_folder_color(state, folder_for_option.clone(), token.clone());
        }));
    }
    menu
}

pub fn sidebar(state: &State, cx: &mut Cx<State>, kit: &Kit, layer: &mut Vec<El>) -> El {
    let add = IconButton::new(&rune_theme_opencode::icons::PLUS)
        .variant(IconButtonVariant::Ghost)
        .label("Add connection")
        .help("Create a connection profile")
        .disabled(state.profile_editor.is_some())
        .on_press(crate::open_new_profile)
        .build(kit)
        .key("connection-add");
    let import = IconButton::new(&IMPORT_ICON)
        .variant(IconButtonVariant::Ghost)
        .label("Import Sequel Ace favorites")
        .help("Import Sequel Ace or Sequel Pro favorites")
        .disabled(state.profile_editor.is_some() || state.loading || state.import_busy)
        .on_press_tx(crate::request_connection_import)
        .build(kit)
        .key("connection-import");
    let header = col()
        .gap(2.0)
        .child({
            let mut root_header = row()
                .key("connection-root-drop")
                .h(30.0)
                .center_y()
                .gap(2.0)
                .child(
                    text("Connections")
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base),
                )
                .child(spacer())
                .child(import)
                .child(add);
            if state.connection_drag_profile_id.is_some()
                && state.connection_drop_target == Some(None)
            {
                root_header = root_header
                    .border(1.5, kit.c.text_accent)
                    .fill(kit.alpha(kit.c.text_accent, 0.12));
            }
            root_header
        })
        .child(
            text("Choose a connection, then a database.")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        );

    let mut content = col()
        .key("connection-sidebar-content")
        .w_full()
        .grow(1.0)
        .min_h(0.0);

    match profile_list_presentation(state.profiles.len(), state.loading, state.error.is_some()) {
        ProfileListPresentation::Loading => {
            content = content.child(
                text("Loading connections…")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .px(8.0)
                    .py(12.0),
            );
        }
        ProfileListPresentation::Error => {
            content = content.child(
                col()
                    .gap(8.0)
                    .padding(8.0)
                    .child(text("Connections could not be loaded.").color(kit.c.text_base))
                    .child(
                        Button::new("Retry")
                            .variant(ButtonVariant::Neutral)
                            .on_press(crate::retry_startup)
                            .build(kit),
                    ),
            );
        }
        ProfileListPresentation::Empty => {
            content = content.child(
                col()
                    .gap(6.0)
                    .padding(8.0)
                    .child(
                        text("No connections")
                            .font(kit.ty.ui_medium)
                            .color(kit.c.text_base),
                    )
                    .child(
                        text("Add a connection to begin.")
                            .font(kit.ty.small)
                            .color(kit.c.text_muted),
                    ),
            );
        }
        ProfileListPresentation::Profiles => {}
    }

    if !state.profiles.is_empty() {
        let groups = group_profiles(&state.profiles);
        let group_targets: Vec<(Option<String>, String)> = groups
            .iter()
            .map(|group| (folder_from_group(&group.name), group.name.clone()))
            .collect();
        let group_bounds: Vec<(Option<String>, Option<[f32; 4]>)> = group_targets
            .iter()
            .map(|(target, name)| {
                (
                    target.clone(),
                    cx.window_layout(&format!("connection-group-{name}")),
                )
            })
            .collect();
        let root_bounds = union_rect(
            cx.window_layout("connection-root-drop"),
            cx.window_layout("connection-profile-list"),
        );
        let active_drop_target = state.connection_drop_target.clone();
        let dragged_id = state.connection_drag_profile_id.clone();
        let mut rendered_groups = Vec::new();

        for group in groups {
            let target = folder_from_group(&group.name);
            let mut header = row()
                .key(format!("connection-group-header-{}", group.name))
                .w_full()
                .h(24.0)
                .px(8.0)
                .radius(5.0)
                .center_y()
                .gap(5.0);
            // The root group lives under the sidebar's own "Connections"
            // header, so its row keeps the drop target and count but repeats
            // no title.
            if folder_from_group(&group.name).is_some() {
                header = header.child(
                    text(group.name.clone())
                        .font(kit.ty.text_xsmall_medium)
                        .color(kit.c.text_muted),
                );
            }
            header = header.child(spacer()).child(
                text(format!("{}", group.profiles.len()))
                    .font(kit.ty.text_xsmall_medium)
                    .color(kit.c.text_faint),
            );
            if let Some(hex) = state
                .folder_colors
                .get(&group.name)
                .and_then(|token| crate::profile_editor::color_tag(token))
            {
                header = header.fill(kit.alpha(color(hex), 0.14));
            }
            if active_drop_target.as_ref() == Some(&target) {
                header = header
                    .border(1.5, kit.c.text_accent)
                    .fill(kit.alpha(kit.c.text_accent, 0.12));
            }
            let folder_for_menu = group.name.clone();
            let header =
                kit.interactive(header)
                    .on_secondary_press(move |state: &mut State, _, _| {
                        profile_actions_host::close_menu(state);
                        state.folder_color_menu = (state.folder_color_menu.as_deref()
                            != Some(folder_for_menu.as_str()))
                        .then_some(folder_for_menu.clone());
                    });
            let mut group_column = col()
                .key(format!("connection-group-{}", group.name))
                .w_full()
                .gap(2.0)
                .child(header);
            if state.folder_color_menu.as_deref() == Some(group.name.as_str()) {
                group_column = group_column.child(folder_color_menu(
                    &group.name,
                    state.folder_colors.get(&group.name).map(String::as_str),
                    kit,
                ));
            }

            let mut rows = Vec::new();
            for profile in group.profiles {
                let id = profile.id.clone();
                let selected = state.profile.as_deref() == Some(profile.id.as_str());
                let profile_name = profile.name.clone();
                let row_key = format!("connection-profile-{}", profile.id);
                let menu_anchor = cx
                    .window_layout(&row_key)
                    .map(|rect| [rect[0] + 8.0, rect[1] + rect[3]])
                    .unwrap_or([0.0, 0.0]);
                let mut profile_row = row()
                    .key(row_key)
                    .w_full()
                    .h(32.0)
                    .gap(7.0)
                    .px(8.0)
                    .center_y()
                    .radius(6.0)
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label(profile_name.clone())
                    .focusable(true)
                    .focus_selected(selected);
                let display_hex =
                    connection_display_color(&profile, &state.color_tags, &state.folder_colors)
                        .and_then(crate::profile_editor::color_tag);
                if let Some(hex) = display_hex {
                    profile_row =
                        profile_row.fill(kit.alpha(color(hex), if selected { 0.26 } else { 0.14 }));
                    if selected {
                        profile_row = profile_row.border(1.0, color(hex));
                    }
                }
                profile_row = profile_row
                    .child(
                        icon(&rune_theme_opencode::icons::MONITOR, 15.0)
                            .color(display_hex.map(color).unwrap_or(kit.c.icon_muted)),
                    )
                    .child(
                        text(profile_name.clone())
                            .font(kit.ty.ui)
                            .color(if selected {
                                kit.c.text_base
                            } else {
                                kit.c.text_muted
                            })
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if let Some((badge, hex)) = state
                    .environment_labels
                    .get(&id)
                    .and_then(|token| crate::profile_editor::environment_badge(token))
                {
                    profile_row = profile_row.child(
                        text(badge)
                            .key(format!("profile-environment-{id}"))
                            .font(kit.ty.text_xsmall_medium)
                            .color(color(hex))
                            .ml(4.0),
                    );
                }
                if selected && state.loading {
                    profile_row =
                        profile_row.child(text("…").font(kit.ty.small).color(kit.c.text_faint));
                }
                if dragged_id.as_deref() == Some(id.as_str()) {
                    profile_row = profile_row.opacity(0.4).cursor(Cursor::Grabbing);
                } else {
                    profile_row = profile_row.cursor(Cursor::Grab);
                }
                let id_for_press = id.clone();
                let id_for_context = id.clone();
                let id_for_key = id.clone();
                let id_for_menu = id.clone();
                let profile_row = kit
                    .interactive(profile_row)
                    .on_press(move |state: &mut State| {
                        profile_actions_host::close_menu(state);
                        state.quick_connect_pending = None;
                        crate::choose_profile(state, id_for_press.clone());
                    })
                    .on_secondary_press(move |state: &mut State, point, _| {
                        profile_actions_host::toggle_menu(
                            state,
                            id_for_context.clone(),
                            [point.x, point.y],
                        );
                    })
                    .on_key(move |state: &mut State, event, _| {
                        if crate::keybind_catalog::is_context_menu_key(event) {
                            profile_actions_host::toggle_menu(
                                state,
                                id_for_menu.clone(),
                                menu_anchor,
                            );
                            return true;
                        }
                        if event.key == Key::Escape {
                            clear_connection_drag(state);
                            return true;
                        }
                        if event.key != Key::Enter {
                            return false;
                        }
                        profile_actions_host::close_menu(state);
                        state.quick_connect_pending = None;
                        crate::choose_profile(state, id_for_key.clone());
                        true
                    })
                    .on_drag({
                        let id = id.clone();
                        let bounds = group_bounds.clone();
                        let root = root_bounds;
                        move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
                            let travelled = drag.dx.abs() >= 4.0 || drag.dy.abs() >= 4.0;
                            let finished = drag.phase == Phase::Up || drag.cancelled();
                            if !finished {
                                if travelled {
                                    state.connection_drag_profile_id = Some(id.clone());
                                    state.connection_drag_point = Some(drag.window_point());
                                    state.connection_drop_target =
                                        resolve_drop_target(drag.window_point(), &bounds, root);
                                }
                                return;
                            }
                            let target = resolve_drop_target(drag.window_point(), &bounds, root);
                            if drag.phase == Phase::Up
                                && !drag.cancelled()
                                && travelled
                                && state.connection_drag_profile_id.as_deref() == Some(id.as_str())
                            {
                                if let Some(target) = target {
                                    crate::profile_actions_host::request_move(
                                        state, &id, target, tx,
                                    );
                                }
                            }
                            clear_connection_drag(state);
                        }
                    });
                rows.push(col().w_full().child(profile_row).w_full());
            }
            rendered_groups.push(group_column.children(rows));
        }
        content = content.child(
            col()
                .key("connection-sidebar-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("connection-profile-list")
                        .role("list")
                        .label("Connections")
                        .focus_group()
                        .w_full()
                        .gap(8.0)
                        .children(rendered_groups),
                ),
        );
    }

    let status_footer = state
        .profile
        .as_deref()
        .and_then(|id| state.profiles.iter().find(|profile| profile.id == id))
        .map(|profile| {
            // Dedicated connection health, never derived from the shared
            // `error`/`loading` flags: a copy or query failure must not turn a
            // healthy connection red, nor must an idle app look connected.
            let badge = connection_status_badge(state.connection_status, kit);
            let help = connection_status_help(state);
            row()
                .key("connection-status-footer")
                .w_full()
                .h(36.0)
                .gap(6.0)
                .px(8.0)
                .center_y()
                .border(1.0, kit.c.border_muted)
                .child(icon(&rune_theme_opencode::icons::MONITOR, 14.0).color(kit.c.icon_muted))
                .child(
                    text(profile.name.clone())
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .truncate()
                        .min_w(0.0),
                )
                .child(spacer())
                .child(crate::overview::access_mode_badge(
                    profile.access_mode,
                    kit,
                    "connection-access-mode",
                ))
                .child(
                    row()
                        .key("connection-status-badge")
                        .gap(4.0)
                        .center_y()
                        .px(7.0)
                        .py(3.0)
                        .radius(10.0)
                        .fill(badge.tint.alpha(0.14))
                        .help(help)
                        .child(icon(badge.icon, 9.0).color(badge.tint))
                        .child(text(badge.label).font(kit.ty.small).color(badge.tint)),
                )
        });

    let import_notice = state.import_notice.as_ref().map(|notice| {
        let is_error = !state.import_busy && !notice.starts_with("Imported ");
        let message = text(notice.clone())
            .font(kit.ty.small)
            .color(if is_error {
                kit.c.danger.fg
            } else {
                kit.c.text_muted
            })
            .wrap()
            .min_w(0.0);
        if is_error {
            row()
                .key("connection-import-notice")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    icon(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION, 14.0)
                        .color(kit.c.danger.icon),
                )
                .child(message)
        } else {
            message.key("connection-import-notice")
        }
    });

    let action_status = profile_actions_host::status_view(state, kit);
    let settings = row()
        .key("route-settings")
        .w_full()
        .h(32.0)
        .gap(8.0)
        .px(8.0)
        .center_y()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .role("button")
        .label("Settings")
        .focusable(true)
        .child(icon(&rune_theme_opencode::icons::SETTINGS_GEAR, 15.0).color(kit.c.icon_muted))
        .child(text("Settings").font(kit.ty.ui).color(kit.c.text_muted))
        .on_press_tx(|state: &mut State, tx: &mut Tx| show_settings(state, tx));
    let mut sidebar = col()
        .key("connection-sidebar")
        .w_full()
        .min_w(0.0)
        .h_full()
        .fill(if kit.dark {
            color("#191919")
        } else {
            color("#ececec")
        })
        .child(header.padding(8.0).pt(18.0).pb(12.0))
        .child(content.padding(8.0).min_w(0.0));
    if let Some(status_footer) = status_footer {
        sidebar = sidebar.child(status_footer.padding(8.0).min_w(0.0));
    }
    if let Some(import_notice) = import_notice {
        sidebar = sidebar.child(import_notice.padding(8.0).min_w(0.0));
    }
    if let Some(status) = action_status {
        sidebar = sidebar.child(status.px(8.0).py(4.0).wrap());
    }
    let sidebar = sidebar.child(
        kit.interactive(settings)
            .padding(8.0)
            .border(1.0, kit.c.border_muted),
    );
    if let (Some(point), Some(profile_id)) = (
        state.connection_drag_point,
        state.connection_drag_profile_id.as_deref(),
    ) {
        if let Some(profile) = state
            .profiles
            .iter()
            .find(|profile| profile.id == profile_id)
        {
            layer.push(connection_drag_ghost(point, &profile.name, kit));
        }
    }
    if let Some(profile_id) = state.profile_action_menu_profile_id.as_deref() {
        let point = state.profile_action_menu_point.unwrap_or([12.0, 160.0]);
        profile_actions_host::menu(profile_id, point, kit, layer);
    }
    sidebar
}

pub fn landing(state: &State, cx: &Cx<State>, kit: &Kit, columns: usize) -> El {
    let colors = StartColors::new(kit);
    let destinations = available_destinations(&state.profiles, &state.quick_connects);
    let first_run = state.quick_connects_loaded && state.profiles.is_empty();
    let mut body = col().w_full().gap(26.0).padding(44.0).max_w(1600.0);

    let hero = row()
        .key("quick-connect-hero")
        .w_full()
        .gap(18.0)
        .padding(18.0)
        .radius(16.0)
        .radial_gradient(
            [0.18, 0.1],
            420.0,
            &[
                (0.0, colors.accent.alpha(0.13)),
                (1.0, colors.accent.alpha(0.0)),
            ],
        )
        .child(
            row()
                .key("quick-connect-hero-icon")
                .w(64.0)
                .h(64.0)
                .center()
                .radius(15.0)
                .fill(colors.accent_wash)
                .child(icon(&rune_theme_opencode::icons::MONITOR, 29.0).color(colors.accent)),
        )
        .child(
            col()
                .gap(6.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(el().w(6.0).h(6.0).radius(3.0).fill(colors.accent))
                        .child(
                            text("Quick connect")
                                .font(TextStyle::new(12.0, 650.0))
                                .color(colors.accent),
                        ),
                )
                .child(
                    text(if first_run {
                        "Start with a connection"
                    } else {
                        "Pick up where you left off"
                    })
                    .role("heading")
                    .level(1)
                    .font(TextStyle::new(27.0, 650.0))
                    .color(colors.text),
                )
                .child(
                    text(if first_run {
                        "Add a connection to browse its databases and tables. Recent destinations will appear here as you work."
                    } else {
                        "Jump straight back into a cluster, database, and the table you were investigating."
                    })
                    .font(kit.ty.body)
                    .color(colors.muted)
                    .wrap(),
                ),
        );
    body = body.child(hero);

    if let Some(message) = &state.quick_connect_error {
        body = body.child(
            row()
                .w_full()
                .gap(10.0)
                .padding(14.0)
                .radius(9.0)
                .fill(colors.warning_wash)
                .child(
                    icon(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION, 16.0)
                        .color(colors.warning),
                )
                .child(
                    col()
                        .gap(3.0)
                        .child(text("Recent destination unavailable").color(colors.text))
                        .child(text(message.clone()).font(kit.ty.small).color(colors.muted)),
                ),
        );
    }

    // The primary actions sit with the hero instead of under the recent list:
    // at 900x620 a pinned footer cut the last card row in half.
    let first_profile = state.profiles.first().map(|profile| profile.id.clone());
    let choose_database = Button::new("Browse databases")
        .variant(ButtonVariant::Submit)
        .disabled(state.profiles.is_empty() || state.loading)
        .on_press(move |state: &mut State| {
            if let Some(profile) = state.profile.clone().or_else(|| first_profile.clone()) {
                if state.profile.as_deref() == Some(profile.as_str()) && !state.databases.is_empty()
                {
                    state.database_select_open = true;
                } else {
                    crate::choose_profile(state, profile);
                }
            }
        })
        .build(kit);
    let add_connection = Button::new("Add connection")
        .variant(ButtonVariant::Neutral)
        .disabled(state.profile_editor.is_some())
        .on_press(crate::open_new_profile)
        .build(kit);
    body = body.child(
        row()
            .key("quick-connect-footer")
            .w_full()
            .gap(10.0)
            .flex_wrap()
            .center_y()
            .child(choose_database)
            .child(add_connection),
    );

    let recent_heading = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(icon(&rune_theme_opencode::icons::BRANCH_OUT, 16.0).color(kit.c.icon_base))
        .child(
            text("Recent destinations")
                .font(kit.ty.ui_medium)
                .color(colors.text),
        )
        .child(spacer())
        .child(
            text(if state.quick_connects_loaded {
                format!("{} of 10", destinations.len())
            } else {
                "Loading".to_owned()
            })
            .font(kit.ty.small)
            .color(colors.muted),
        );

    let mut recent_content = col().w_full().gap(12.0);
    if !state.quick_connects_loaded {
        recent_content = recent_content.child(
            row()
                .w_full()
                .h(110.0)
                .center()
                .radius(12.0)
                .fill(colors.raised)
                .border(1.0, colors.border)
                .child(text("Loading recent destinations…").color(colors.muted)),
        );
    } else if destinations.is_empty() {
        recent_content = recent_content.child(
            col()
                .w_full()
                .gap(12.0)
                .padding(22.0)
                .radius(12.0)
                .fill(colors.raised)
                .border(1.0, colors.border)
                .child(icon(&rune_theme_opencode::icons::WORKSPACE_NEW, 23.0).color(colors.accent))
                .child(
                    text("Your fast lane starts here")
                        .font(kit.ty.ui_medium)
                        .color(colors.text),
                )
                .child(
                    text("Open a table once and MyDBMS will remember its cluster, database, and last table here for next time. Filters and sort are intentionally left behind.")
                        .font(kit.ty.small)
                        .color(colors.muted)
                        .wrap(),
                ),
        );
    } else {
        let columns = columns.clamp(1, 5);
        // One roving group: Tab enters at the active profile's card, arrows
        // walk the grid, Enter opens and the Menu key shows the card menu.
        let mut cards_grid = col()
            .key("quick-connect-grid")
            .role("list")
            .label("Recent destinations")
            .w_full()
            .gap(12.0)
            .focus_group();
        for (row_index, chunk) in destinations.chunks(columns).enumerate() {
            let mut cards = row().w_full().equal_columns(columns).gap(12.0);
            for (column_index, destination) in chunk.iter().enumerate() {
                let profile = state
                    .profiles
                    .iter()
                    .find(|profile| profile.id == destination.profile_id)
                    .expect("destinations were filtered to saved profiles");
                let selected = state.profile.as_deref() == Some(destination.profile_id.as_str());
                cards = cards.child(
                    destination_card(
                        destination,
                        profile,
                        row_index * columns + column_index,
                        state.quick_connect_pending.is_some(),
                        cx,
                        kit,
                        colors,
                    )
                    .min_w(0.0)
                    .focus_selected(selected),
                );
            }
            cards_grid = cards_grid.child(cards);
        }
        recent_content = recent_content.child(cards_grid);
    }
    body = body.child(
        col()
            .grow(1.0)
            .min_h(0.0)
            .gap(14.0)
            .child(recent_heading)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .scroll_edge_fade(18.0)
                    .scroll_margin(18.0)
                    .child(recent_content),
            ),
    );

    body.w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .max_w(1600.0)
        .fill(colors.content)
        .key("quick-connect-landing")
}

/// Chooses the Swift-style adaptive card count for the available landing pane.
/// The landing content uses 44 pt horizontal insets and 12 pt card spacing.
pub fn columns_for_pane_width(pane_width: f32) -> usize {
    let card_min_width = 255.0;
    let horizontal_insets = 88.0;
    let gap = 12.0;
    let available = (pane_width - horizontal_insets).max(0.0);
    (((available + gap) / (card_min_width + gap)).floor() as usize).clamp(1, 5)
}

fn destination_card(
    destination: &RecentQuickConnectRecord,
    profile: &ConnectionProfileRecord,
    index: usize,
    is_opening: bool,
    cx: &Cx<State>,
    kit: &Kit,
    colors: StartColors,
) -> El {
    let read_only = profile.access_mode == ProfileAccessMode::ReadOnly;
    let badge_color = crate::theme::access_mode_tone(profile.access_mode, kit);
    let access = if read_only { "Read only" } else { "Read/write" };
    let label = format!(
        "{}, {}, {}",
        profile.name, destination.database_name, destination.table_name
    );
    let saved_for_mouse = destination.clone();
    let saved_for_key = destination.clone();
    let menu_profile_id = profile.id.clone();
    let key_menu_profile_id = profile.id.clone();
    let menu_anchor = cx
        .window_layout(&format!("quick-connect-card-{index}"))
        .map(|rect| [rect[0] + 8.0, rect[1] + rect[3]])
        .unwrap_or([0.0, 0.0]);
    col()
        .key(format!("quick-connect-card-{index}"))
        .w_full()
        .h(120.0)
        .gap(8.0)
        .padding(12.0)
        .radius(12.0)
        .fill(colors.raised)
        .border(1.0, colors.border)
        .hover(colors.hover)
        .press(colors.pressed)
        .cursor(Cursor::Pointer)
        .opacity(if is_opening { 0.6 } else { 1.0 })
        .role("button")
        .label(label)
        .help(quick_connect_help(destination))
        .on_press(move |state: &mut State| {
            if state.quick_connect_pending.is_none() {
                crate::open_quick_connect(state, saved_for_mouse.clone());
            }
        })
        .on_secondary_press(move |state: &mut State, point, _| {
            profile_actions_host::toggle_menu(state, menu_profile_id.clone(), [point.x, point.y]);
        })
        .focusable(true)
        .on_key(move |state: &mut State, event, _| {
            if crate::keybind_catalog::is_context_menu_key(event) {
                profile_actions_host::toggle_menu(state, key_menu_profile_id.clone(), menu_anchor);
                return true;
            }
            let activate = match &event.key {
                Key::Enter => true,
                Key::Text(value) => value == " ",
                _ => false,
            };
            if activate && state.quick_connect_pending.is_none() {
                crate::open_quick_connect(state, saved_for_key.clone());
            }
            activate
        })
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row()
                        .w(30.0)
                        .h(30.0)
                        .center()
                        .radius(8.0)
                        .fill(colors.accent_wash)
                        .child(
                            icon(&rune_theme_opencode::icons::SERVER, 16.0).color(colors.accent),
                        ),
                )
                .child(
                    col()
                        .gap(2.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(profile.name.clone())
                                .key(format!("quick-connect-card-{index}-name"))
                                .font(kit.ty.ui_medium)
                                .color(colors.text)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(profile.host.clone())
                                .key(format!("quick-connect-card-{index}-host"))
                                .font(kit.ty.small)
                                .color(colors.muted)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    text(access)
                        .key(format!("quick-connect-card-{index}-access"))
                        .font(kit.ty.small)
                        .color(badge_color)
                        .px(7.0)
                        .py(4.0)
                        .radius(10.0)
                        .fill(badge_color.alpha(0.15)),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&rune_theme_opencode::icons::CUBE, 13.0).color(colors.muted))
                .child(
                    text(format!(
                        "Last used: {} · {}",
                        destination.database_name, destination.table_name
                    ))
                    .key(format!("quick-connect-card-{index}-last-used"))
                    .font(kit.ty.small)
                    .color(colors.muted)
                    .min_w(0.0)
                    .truncate(),
                ),
        )
}

/// Swift's `NewTabView` help text names the exact destination. Keep the
/// database and table names from the saved record in the tooltip.
fn quick_connect_help(destination: &RecentQuickConnectRecord) -> String {
    format!(
        "Open {}.{} with fresh browse controls",
        destination.database_name, destination.table_name
    )
}

#[derive(Clone, Copy)]
struct StartColors {
    accent: Color,
    accent_wash: Color,
    content: Color,
    raised: Color,
    border: Color,
    hover: Color,
    pressed: Color,
    text: Color,
    muted: Color,
    warning: Color,
    warning_wash: Color,
}

impl StartColors {
    fn new(kit: &Kit) -> Self {
        let brand = if kit.dark {
            theme::dark()
        } else {
            theme::light()
        };
        let mut colors = Self {
            accent: brand.signal,
            accent_wash: brand.signal.alpha(0.15),
            content: brand.base,
            raised: brand.surface,
            border: brand.rule,
            hover: brand.rule.alpha(0.5),
            pressed: brand.rule,
            text: brand.text,
            muted: kit.c.text_muted,
            warning: brand.signal,
            warning_wash: brand.signal.alpha(0.12),
        };
        colors.accent = kit.c.text_accent;
        colors.accent_wash = kit.alpha(kit.c.text_accent, 0.15);
        colors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{ProfileEngine, ProfileTlsMode};
    use rune::{Env, KeyEvent, Runtime};

    fn profile(id: &str, name: &str, folder: Option<&str>) -> ConnectionProfileRecord {
        ConnectionProfileRecord {
            id: id.into(),
            name: name.into(),
            host: "db.invalid".into(),
            port: 3306,
            username: "test".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: folder.map(str::to_owned),
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    #[test]
    fn groups_default_first_and_uses_natural_numeric_profile_order() {
        let profiles = vec![
            profile("prod-10", "stage-10", Some(" J2 ")),
            profile("root", "local", None),
            profile("prod-2", "stage-2", Some("J2")),
            profile("group", "archive", Some("Archive")),
        ];
        let groups = group_profiles(&profiles);
        assert_eq!(groups[0].name, "Connections");
        assert_eq!(groups[1].name, "Archive");
        assert_eq!(groups[2].name, "J2");
        assert_eq!(groups[2].profiles[0].name, "stage-2");
        assert_eq!(groups[2].profiles[1].name, "stage-10");
    }

    #[test]
    fn saved_profiles_remain_visible_when_a_catalog_error_is_present() {
        assert_eq!(
            profile_list_presentation(1, false, true),
            ProfileListPresentation::Profiles
        );
        assert_eq!(
            profile_list_presentation(0, false, true),
            ProfileListPresentation::Error
        );
    }

    #[test]
    fn adaptive_landing_columns_fit_the_available_pane() {
        assert_eq!(columns_for_pane_width(500.0), 1);
        // 900x620 and 1280x800 windows keep their existing column counts.
        assert_eq!(columns_for_pane_width(640.0), 2);
        assert_eq!(columns_for_pane_width(1020.0), 3);
        assert_eq!(columns_for_pane_width(1300.0), 4);
        // A ~1920px window reaches five compact cards; the cap holds on ultra-wide panes.
        assert_eq!(columns_for_pane_width(1493.0), 5);
        assert_eq!(columns_for_pane_width(2200.0), 5);
    }

    #[test]
    fn mounted_landing_focuses_active_profile_and_cards_form_one_group() {
        let mut state = fixture_state();
        state.profile = Some("fixture-profile-02".into());
        let mut runtime = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.poll = Some(crate::shell_poll);
        runtime.on_key = Some(crate::copy_shortcut);
        runtime.set_system_reduced_motion(true);
        runtime.frame(0.0);
        runtime.frame(1.0 / 60.0);
        let focused = |runtime: &Runtime<State>| {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
        };
        assert_eq!(
            focused(&runtime).as_deref(),
            Some("connection-profile-fixture-profile-02"),
            "the landing puts the keyboard on the active connection"
        );

        // The Menu key opens the focused profile's menu, like a right-click.
        runtime.key(KeyEvent {
            key: Key::ContextMenu,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert_eq!(
            runtime.state.profile_action_menu_profile_id.as_deref(),
            Some("fixture-profile-02")
        );

        // The quick-connect cards are one roving group: Tab enters at the
        // active profile's card, arrows walk inside, and Tab leaves the grid.
        profile_actions_host::close_menu(&mut runtime.state);
        runtime.invalidate();
        runtime.frame(0.15);
        let mut entered = None;
        for step in 0..20 {
            runtime.key(KeyEvent {
                key: Key::Tab,
                mods: Default::default(),
            });
            runtime.frame(0.2 + step as f64 * 0.05);
            if let Some(key) = focused(&runtime) {
                if key.starts_with("quick-connect-card-") {
                    entered = Some(key);
                    break;
                }
            }
        }
        assert_eq!(
            entered.as_deref(),
            Some("quick-connect-card-1"),
            "Tab enters the card grid at the active profile's card"
        );
        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        runtime.frame(1.5);
        assert_eq!(
            focused(&runtime).as_deref(),
            Some("quick-connect-card-2"),
            "arrows walk the card grid"
        );
        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: Default::default(),
        });
        runtime.frame(2.0);
        assert!(
            !focused(&runtime)
                .unwrap_or_default()
                .starts_with("quick-connect-card-"),
            "the card grid is a single Tab stop: {:?}",
            focused(&runtime)
        );
        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods {
                shift: true,
                ..Default::default()
            },
        });
        runtime.frame(2.5);
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(3.0);
        assert!(
            runtime.state.quick_connect_error.is_some(),
            "Enter activates the focused card (the fixture has no connection store)"
        );

        runtime.key(KeyEvent {
            key: Key::Command('n'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(4.0);
        assert!(
            runtime.state.profile_editor.is_some(),
            "Cmd-N opens a new connection editor"
        );
    }

    #[test]
    fn header_import_and_add_actions_share_one_optical_row() {
        for size in SIZES {
            let runtime = mounted(size);
            let import = rect_of(&runtime, "connection-import");
            let add = rect_of(&runtime, "connection-add");
            assert_eq!(import[1], add[1], "header actions start on one line");
            assert_eq!(import[3], add[3], "header actions share one height");
            let icons = runtime
                .elements()
                .into_iter()
                .filter(|element| {
                    element.role == "icon"
                        && element.rect[0] >= import[0]
                        && element.rect[0] < add[0] + add[2]
                        && element.rect[1] >= import[1]
                        && element.rect[1] < import[1] + import[3]
                })
                .map(|element| element.rect)
                .collect::<Vec<_>>();
            assert_eq!(icons.len(), 2, "both header glyphs are mounted");
            assert_eq!(icons[0][1], icons[1][1], "glyph boxes share one center");
            assert_eq!(icons[0][3], icons[1][3]);
        }
    }

    #[test]
    fn recent_card_hover_is_distinct_from_resting_and_pressed_states() {
        for dark in [false, true] {
            let kit = rune_theme_opencode::kit(dark);
            let colors = StartColors::new(&kit);
            assert_ne!(
                colors.hover, colors.raised,
                "hover must not match the card's resting fill (dark={dark})"
            );
            assert_ne!(
                colors.hover, colors.pressed,
                "hover must not match the pressed fill (dark={dark})"
            );
        }
    }

    #[test]
    fn quick_connects_for_deleted_profiles_are_not_actionable() {
        let profiles = vec![profile("kept", "Sandbox", None)];
        let destinations = vec![
            RecentQuickConnectRecord {
                profile_id: "missing".into(),
                database_name: "tenant".into(),
                table_name: "events".into(),
            },
            RecentQuickConnectRecord {
                profile_id: "kept".into(),
                database_name: "tenant".into(),
                table_name: "events".into(),
            },
        ];
        let available = available_destinations(&profiles, &destinations);
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].profile_id, "kept");
    }

    #[test]
    fn quick_connect_help_names_the_saved_destination() {
        let destination = RecentQuickConnectRecord {
            profile_id: "p".into(),
            database_name: "tenant_07".into(),
            table_name: "audit_log".into(),
        };
        assert_eq!(
            quick_connect_help(&destination),
            "Open tenant_07.audit_log with fresh browse controls"
        );
    }

    #[test]
    fn custom_accent_reaches_quick_connect_landing_style() {
        let mut state = State::default();
        state.settings.initialize_accent(Some("#9255D9"));
        let kit = crate::settings_view::appearance::kit_with_accent(
            &rune_theme_opencode::kit(false),
            Some("#9255D9"),
        );
        let expected = rune::theme::with_blend(false, || kit.alpha(kit.c.text_accent, 0.15));
        let mut runtime = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);

        let hero_icon = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("quick-connect-hero-icon"))
            .expect("Quick Connect hero icon is mounted");
        assert_eq!(hero_icon.fill, expected);
    }

    fn badge_of(runtime: &rune::Runtime<State>) -> (String, rune::Color) {
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("connection-status-footer")),
            "footer still reserves space for the badge"
        );
        let label = elements
            .iter()
            .find(|element| {
                matches!(
                    element.text.as_deref(),
                    Some("Connected" | "Failed" | "Disconnected" | "Connecting…")
                )
            })
            .expect("connection status badge label is mounted");
        (
            label.text.clone().unwrap_or_default(),
            label.text_color.expect("badge label has a text color"),
        )
    }

    #[test]
    fn connection_badge_stays_connected_despite_an_unrelated_copy_error() {
        let kit = rune_theme_opencode::kit(false);
        let mut state = fixture_state();
        state.profile = Some("fixture-profile-01".into());
        state.connection_status = ConnectionStatus::Connected;
        state.loading = false;
        state.error = Some("Select one or more rows to copy".into());
        let mut runtime = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);

        let (label, color) = badge_of(&runtime);
        assert_eq!(label, "Connected");
        assert_eq!(color, kit.c.success.fg);
        let texts = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .collect::<Vec<_>>();
        assert!(!texts.iter().any(|text| text == "Unavailable"));
        assert!(!texts.iter().any(|text| text == "Ready"));
    }

    #[test]
    fn connection_badge_shows_failed_and_connecting_from_dedicated_status() {
        let kit = rune_theme_opencode::kit(false);
        let mut state = fixture_state();
        state.profile = Some("fixture-profile-01".into());
        state.loading = false;
        state.error = None;

        state.connection_status = ConnectionStatus::Failed;
        let mut runtime = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let (label, color) = badge_of(&runtime);
        assert_eq!(label, "Failed");
        assert_eq!(color, kit.c.danger.fg);

        runtime.update(|state, _| {
            state.connection_status = ConnectionStatus::Connecting;
        });
        runtime.frame(0.0);
        let (label, _) = badge_of(&runtime);
        assert_eq!(label, "Connecting…");
    }

    #[test]
    fn import_notice_and_profile_footer_reserve_space_below_catalog_at_both_sizes() {
        use rune::{Env, Runtime};

        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            for (busy, notice) in [
                (true, "Importing connections…"),
                (false, "Could not open the import file."),
            ] {
                let mut state = fixture_state();
                state.profile = Some("fixture-profile-07".into());
                state.import_busy = busy;
                state.import_notice = Some(notice.into());
                let mut runtime =
                    Runtime::new(state, crate::view, (width, height), Env::new(true, 1.0));
                runtime.frame(0.0);
                let elements = runtime.elements();
                let element = |key: &str| {
                    elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("missing element {key}"))
                };
                let scroll = element("connection-sidebar-scroll");
                let footer = element("connection-status-footer");
                let import_notice = element("connection-import-notice");
                let settings = element("route-settings");
                assert!(
                    scroll.rect[1] + scroll.rect[3] <= footer.rect[1] + 1.0,
                    "catalog overlaps profile footer at {width}x{height}: {scroll:?} {footer:?}"
                );
                assert!(
                    footer.rect[1] + footer.rect[3] <= import_notice.rect[1] + 1.0,
                    "profile footer overlaps import notice at {width}x{height}: {footer:?} {import_notice:?}"
                );
                assert!(
                    import_notice.rect[1] + import_notice.rect[3] <= settings.rect[1] + 1.0,
                    "import notice overlaps Settings at {width}x{height}: {import_notice:?} {settings:?}"
                );
                let last_row = element("connection-profile-fixture-profile-07");
                assert!(
                    last_row.visible[3] <= 1.0
                        || last_row.visible[1] + last_row.visible[3]
                            <= scroll.rect[1] + scroll.rect[3] + 1.0,
                    "catalog row paints below viewport at {width}x{height}: {last_row:?} {scroll:?}"
                );
            }
        }
    }

    const SIZES: [(f32, f32); 2] = [(900.0, 620.0), (1280.0, 800.0)];

    fn mounted(size: (f32, f32)) -> Runtime<State> {
        let mut state = fixture_state();
        state.profile = Some("fixture-profile-01".into());
        let mut runtime = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.frame(0.0);
        runtime.frame(0.0);
        runtime
    }

    fn rect_of(runtime: &Runtime<State>, key: &str) -> [f32; 4] {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("mounted element {key}"))
            .rect
    }

    fn fill_of(runtime: &Runtime<State>, key: &str) -> Color {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("mounted element {key}"))
            .fill
    }

    fn opacity_of(runtime: &Runtime<State>, key: &str) -> f32 {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("mounted element {key}"))
            .opacity
    }

    fn center(rect: [f32; 4]) -> (f32, f32) {
        (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0)
    }

    fn secondary_click(runtime: &mut Runtime<State>, key: &str) {
        let point = center(rect_of(runtime, key));
        runtime.secondary_down(point.0, point.1);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn primary_click(runtime: &mut Runtime<State>, key: &str) {
        let point = center(rect_of(runtime, key));
        runtime.pointer_move(point.0, point.1);
        runtime.frame(0.1);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn start_drag(runtime: &mut Runtime<State>, from_key: &str, to: (f32, f32)) {
        let start = center(rect_of(runtime, from_key));
        runtime.pointer_move(start.0, start.1);
        runtime.pointer_down(start.0, start.1);
        runtime.pointer_move(to.0, to.1);
        runtime.frame(0.05);
    }

    #[test]
    fn color_inheritance_prefers_own_tag_then_folder_then_none() {
        let tagged = profile("own", "Own", Some("Staging"));
        let inherited = profile("inherited", "Inherited", Some("Staging"));
        let root = profile("root", "Root", None);
        let mut tags = HashMap::new();
        tags.insert("own".to_owned(), "red".to_owned());
        let mut folders = HashMap::new();
        folders.insert("Staging".to_owned(), "blue".to_owned());
        folders.insert(ROOT_GROUP.to_owned(), "green".to_owned());
        assert_eq!(
            connection_display_color(&tagged, &tags, &folders),
            Some("red")
        );
        assert_eq!(
            connection_display_color(&inherited, &tags, &folders),
            Some("blue")
        );
        assert_eq!(
            connection_display_color(&root, &tags, &folders),
            Some("green")
        );
        tags.remove("own");
        assert_eq!(
            connection_display_color(&tagged, &tags, &folders),
            Some("blue"),
            "clearing the own tag inherits the folder color"
        );
        folders.remove("Staging");
        assert_eq!(connection_display_color(&tagged, &tags, &folders), None);
        folders.remove(ROOT_GROUP);
        assert_eq!(connection_display_color(&root, &tags, &folders), None);
    }

    #[test]
    fn folder_color_json_round_trip_and_malformed_payload_degrades() {
        let mut colors = HashMap::new();
        colors.insert("Staging".to_owned(), "blue".to_owned());
        colors.insert(ROOT_GROUP.to_owned(), "green".to_owned());
        let json = encode_folder_colors(&colors);
        assert_eq!(decode_folder_colors(Some(&json)), colors);
        assert!(decode_folder_colors(None).is_empty());
        assert!(decode_folder_colors(Some("not-json")).is_empty());
        assert!(decode_folder_colors(Some("[1,2]")).is_empty());
        let partial = decode_folder_colors(Some(r#"{"A":"red","B":7,"C":null}"#));
        assert_eq!(partial.len(), 1);
        assert_eq!(partial.get("A").map(String::as_str), Some("red"));
    }

    #[test]
    fn folder_and_connection_colors_resolve_at_both_sizes() {
        for size in SIZES {
            let mut state = fixture_state();
            state
                .folder_colors
                .insert("Staging".to_owned(), "purple".to_owned());
            state
                .color_tags
                .insert("fixture-profile-07".to_owned(), "red".to_owned());
            let mut runtime = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let fill = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("mounted element {key}"))
                    .fill
            };
            assert_eq!(
                {
                    let header = fill("connection-group-header-Staging");
                    (header.r, header.g, header.b)
                },
                {
                    let tint = color("#8E4EC6");
                    (tint.r, tint.g, tint.b)
                }
            );
            // Connection rows carry the color as a full-row wash, never a dot.
            for (key, hex) in [
                ("connection-profile-fixture-profile-05", "#8E4EC6"),
                ("connection-profile-fixture-profile-07", "#E5484D"),
            ] {
                let wash = fill(key);
                let tint = color(hex);
                assert_eq!((wash.r, wash.g, wash.b), (tint.r, tint.g, tint.b));
                assert!(wash.a > 0.0 && wash.a <= 0.14, "{key}: {wash:?}");
            }
            assert_eq!(
                fill("connection-profile-fixture-profile-01"),
                Color::TRANSPARENT
            );
            assert_eq!(
                fill("connection-group-header-Connections"),
                Color::TRANSPARENT
            );
        }
    }

    #[test]
    fn folder_color_menu_sets_and_clears_at_both_sizes() {
        for size in SIZES {
            let mut runtime = mounted(size);
            secondary_click(&mut runtime, "connection-group-header-Connections");
            assert_eq!(runtime.state.folder_color_menu.as_deref(), Some(ROOT_GROUP));
            assert!(runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("folder-color-menu-Connections")));
            primary_click(&mut runtime, "folder-color-option-Connections-5");
            assert_eq!(
                runtime
                    .state
                    .folder_colors
                    .get(ROOT_GROUP)
                    .map(String::as_str),
                Some("blue")
            );
            assert_eq!(runtime.state.folder_color_menu, None);
            runtime.frame(1.0);
            runtime.frame(1.0);
            assert!(!runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("folder-color-menu-Connections")));
            secondary_click(&mut runtime, "connection-group-header-Connections");
            primary_click(&mut runtime, "folder-color-option-Connections-0");
            assert_eq!(runtime.state.folder_colors.get(ROOT_GROUP), None);
        }
    }

    #[test]
    fn drag_into_folder_and_back_to_root_at_both_sizes() {
        for size in SIZES {
            crate::profile_actions_host::clear_move_requests();
            let mut runtime = mounted(size);
            let header_fill_before = fill_of(&runtime, "connection-group-header-Staging");
            let target = center(rect_of(&runtime, "connection-group-header-Staging"));
            start_drag(
                &mut runtime,
                "connection-profile-fixture-profile-01",
                target,
            );
            assert_eq!(
                runtime.state.connection_drag_profile_id.as_deref(),
                Some("fixture-profile-01")
            );
            assert_eq!(
                runtime.state.connection_drop_target,
                Some(Some("Staging".to_owned()))
            );
            assert_ne!(
                fill_of(&runtime, "connection-group-header-Staging"),
                header_fill_before,
                "the hovered folder must show visible feedback"
            );
            assert!(
                opacity_of(&runtime, "connection-profile-fixture-profile-01") < 1.0,
                "the dragged row must dim while it is in flight"
            );
            let ghost = rect_of(&runtime, "connection-drag-ghost");
            let root = rect_of(&runtime, "kit-root");
            let point = runtime.state.connection_drag_point.expect("drag point");
            assert_eq!(ghost[0], point[0] + 14.0);
            assert_eq!(ghost[1], root[1] + point[1] + 6.0);
            runtime.pointer_up(target.0, target.1);
            runtime.frame(0.1);
            assert_eq!(runtime.state.connection_drag_profile_id, None);
            assert_eq!(runtime.state.connection_drop_target, None);
            assert_eq!(runtime.state.connection_drag_point, None);
            assert!(!runtime.elements().iter().any(|element| {
                element.key.as_deref() == Some("connection-drag-ghost") && !element.exiting
            }));
            assert_eq!(
                crate::profile_actions_host::move_requests(),
                vec![("fixture-profile-01".to_owned(), Some("Staging".to_owned()))]
            );

            crate::profile_actions_host::clear_move_requests();
            let root = center(rect_of(&runtime, "connection-group-header-Connections"));
            start_drag(&mut runtime, "connection-profile-fixture-profile-05", root);
            runtime.pointer_up(root.0, root.1);
            runtime.frame(0.1);
            assert_eq!(
                crate::profile_actions_host::move_requests(),
                vec![("fixture-profile-05".to_owned(), None)]
            );
        }
    }

    #[test]
    fn root_header_accepts_a_drop_when_every_connection_is_in_a_folder() {
        for size in SIZES {
            crate::profile_actions_host::clear_move_requests();
            let mut state = fixture_state();
            for profile in &mut state.profiles {
                profile.folder = Some("Only folder".into());
            }
            state.profile = Some("fixture-profile-01".into());
            let mut runtime = Runtime::new(state, crate::view, size, Env::new(true, 1.0));
            for _ in 0..3 {
                runtime.frame(0.0);
            }
            assert!(!runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("connection-group-Connections")));
            let target = center(rect_of(&runtime, "connection-root-drop"));
            start_drag(
                &mut runtime,
                "connection-profile-fixture-profile-01",
                target,
            );
            runtime.pointer_up(target.0, target.1);
            runtime.frame(0.1);
            assert_eq!(
                crate::profile_actions_host::move_requests(),
                vec![("fixture-profile-01".to_owned(), None)]
            );
        }
    }

    #[test]
    fn escape_and_cancelled_drag_clear_state_without_moving() {
        for size in SIZES {
            crate::profile_actions_host::clear_move_requests();
            let mut runtime = mounted(size);
            let target = center(rect_of(&runtime, "connection-group-header-Staging"));
            start_drag(
                &mut runtime,
                "connection-profile-fixture-profile-01",
                target,
            );
            assert!(runtime.state.connection_drag_profile_id.is_some());
            runtime.key(KeyEvent {
                key: Key::Escape,
                mods: Default::default(),
            });
            runtime.pointer_up(target.0, target.1);
            runtime.frame(0.2);
            assert_eq!(runtime.state.connection_drag_profile_id, None);
            assert_eq!(runtime.state.connection_drop_target, None);
            assert!(crate::profile_actions_host::move_requests().is_empty());
        }
    }
}
