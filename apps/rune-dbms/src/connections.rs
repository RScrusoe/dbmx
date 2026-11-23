//! Presentation for the Connections sidebar and Quick Connect landing screen.
//!
//! The hierarchy and copy follow the Swift start screen. These functions only
//! render current typed state; opening a destination is dispatched by the host.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use my_dbms_ffi::{ConnectionProfileRecord, ProfileAccessMode, RecentQuickConnectRecord};
use rune::{col, el, icon, row, spacer, text, Color, Cursor, El, Key, ScrollSpec, TextStyle};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit};

use crate::profile_actions_host;
use crate::{show_settings, theme, ConnectionStatus, State};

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
#[cfg(debug_assertions)]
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

fn color(hex: &str) -> Color {
    rune::color::hex(hex).expect("valid fixed palette color")
}

/// Process-lifetime display mirror of the durable, Rune-only environment
/// labels. The host loads it from `ExplorerEngine::all_environment_labels` at
/// startup and after any profile/label change; it is never a durable cache and
/// never influences access policy. Absent entries render no badge.
static ENVIRONMENT_LABELS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn environment_label_store() -> &'static Mutex<HashMap<String, String>> {
    ENVIRONMENT_LABELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Replace the display-only profile-id → environment-token map.
#[allow(dead_code)] // wiring API: main.rs loads labels from the engine at startup
pub fn set_environment_labels(labels: HashMap<String, String>) {
    if let Ok(mut store) = environment_label_store().lock() {
        *store = labels;
    }
}

/// Look up a profile's environment token for badge rendering.
pub fn environment_label(profile_id: &str) -> Option<String> {
    environment_label_store()
        .lock()
        .ok()?
        .get(profile_id)
        .cloned()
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

/// Mirrors Swift's default-first folder grouping and natural numeric ordering.
pub fn group_profiles(profiles: &[ConnectionProfileRecord]) -> Vec<ProfileGroup> {
    let mut grouped = BTreeMap::<String, Vec<ConnectionProfileRecord>>::new();
    for profile in profiles {
        let folder = profile
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|folder| !folder.is_empty())
            .unwrap_or("Connections");
        grouped
            .entry(folder.to_owned())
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
        |left, right| match (left.name == "Connections", right.name == "Connections") {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => natural_cmp(&left.name, &right.name),
        },
    );
    groups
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

pub fn sidebar(state: &State, kit: &Kit) -> El {
    let add = IconButton::new(&rune_theme_opencode::icons::PLUS)
        .variant(IconButtonVariant::Ghost)
        .label("Add connection")
        .help("Create a connection profile")
        .disabled(state.profile_editor.is_some())
        .on_press(crate::open_new_profile)
        .build(kit)
        .key("connection-add");
    let import = IconButton::new(&rune_theme_opencode::icons::DOWNLOAD)
        .variant(IconButtonVariant::Ghost)
        .label("Import Sequel Ace Favorites")
        .help("Import Sequel Ace or Sequel Pro favorites")
        .disabled(state.profile_editor.is_some() || state.loading || state.import_busy)
        .on_press_tx(crate::request_connection_import)
        .build(kit)
        .key("connection-import");
    let header = col()
        .gap(2.0)
        .child(
            row()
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
                .child(add),
        )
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
        let mut groups = Vec::new();
        for group in group_profiles(&state.profiles) {
            let mut rows = Vec::new();
            for profile in group.profiles {
                let id = profile.id.clone();
                let selected = state.profile.as_deref() == Some(profile.id.as_str());
                let profile_name = profile.name.clone();
                let row_key = format!("connection-profile-{}", profile.id);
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
                    .focus_selected(selected)
                    .child(icon(&rune_theme_opencode::icons::MONITOR, 15.0).color(kit.c.icon_muted))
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
                if let Some(token) = environment_label(&id) {
                    if let Some((badge, hex)) = crate::profile_editor::environment_badge(&token) {
                        profile_row = profile_row.child(
                            text(badge)
                                .font(kit.ty.text_xsmall_medium)
                                .color(color(hex))
                                .ml(4.0),
                        );
                    }
                }
                if selected && state.loading {
                    profile_row =
                        profile_row.child(text("…").font(kit.ty.small).color(kit.c.text_faint));
                }
                let id_for_press = id.clone();
                let id_for_context = id.clone();
                let id_for_key = id.clone();
                let profile_row = kit
                    .interactive(profile_row)
                    .on_press(move |state: &mut State| {
                        profile_actions_host::close_menu(state);
                        state.quick_connect_pending = None;
                        crate::choose_profile(state, id_for_press.clone());
                    })
                    .on_secondary_press(move |state: &mut State, _, _| {
                        profile_actions_host::toggle_menu(state, id_for_context.clone());
                    })
                    .on_key(move |state: &mut State, event, _| {
                        if event.key != Key::Enter {
                            return false;
                        }
                        profile_actions_host::close_menu(state);
                        state.quick_connect_pending = None;
                        crate::choose_profile(state, id_for_key.clone());
                        true
                    });
                let mut row_content = col().w_full().child(profile_row);
                if state.profile_action_menu_profile_id.as_deref() == Some(id.as_str()) {
                    row_content = row_content.child(profile_actions_host::menu(&id, kit).ml(18.0));
                }
                rows.push(row_content.w_full());
            }
            groups.push(
                col()
                    .key(format!("connection-group-{}", group.name))
                    .w_full()
                    .gap(2.0)
                    .child(
                        row()
                            .w_full()
                            .h(24.0)
                            .px(8.0)
                            .center_y()
                            .gap(5.0)
                            .child(
                                text(group.name)
                                    .font(kit.ty.text_xsmall_medium)
                                    .color(kit.c.text_muted),
                            )
                            .child(
                                text(format!("{}", rows.len()))
                                    .font(kit.ty.text_xsmall_medium)
                                    .color(kit.c.text_faint),
                            ),
                    )
                    .children(rows),
            );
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
                        .children(groups),
                ),
        );
    }

    let status_footer = state
        .profile
        .as_deref()
        .and_then(|id| state.profiles.iter().find(|profile| profile.id == id))
        .map(|profile| {
            let access = access_mode_label(profile.access_mode);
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
                .child(text(access).font(kit.ty.small).color(kit.c.text_faint))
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
        .on_press(show_settings);
    let mut sidebar = col()
        .key("connection-sidebar")
        .w(260.0)
        .h_full()
        .fill(if kit.dark {
            color("#191919")
        } else {
            color("#ececec")
        })
        .child(header.padding(12.0).pt(18.0).pb(12.0))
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
    sidebar.child(
        kit.interactive(settings)
            .padding(8.0)
            .border(1.0, kit.c.border_muted),
    )
}

pub fn landing(state: &State, kit: &Kit, columns: usize) -> El {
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
        for (row_index, chunk) in destinations.chunks(columns).enumerate() {
            let mut cards = row().w_full().equal_columns(columns).gap(12.0);
            for (column_index, destination) in chunk.iter().enumerate() {
                let profile = state
                    .profiles
                    .iter()
                    .find(|profile| profile.id == destination.profile_id)
                    .expect("destinations were filtered to saved profiles");
                cards = cards.child(
                    destination_card(
                        destination,
                        profile,
                        row_index * columns + column_index,
                        state.quick_connect_pending.is_some(),
                        kit,
                        colors,
                    )
                    .grow(1.0)
                    .min_w(255.0)
                    .max_w(390.0),
                );
            }
            recent_content = recent_content.child(cards);
        }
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
                    .child(recent_content),
            ),
    );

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
    let footer = row()
        .key("quick-connect-footer")
        .w_full()
        .gap(10.0)
        .flex_wrap()
        .center_y()
        .child(choose_database)
        .child(add_connection)
        .child(spacer().grow(1.0))
        .child(
            text("Double-click a tile to open a fresh table view")
                .font(kit.ty.small)
                .color(colors.muted),
        );
    body = body.child(footer);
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
    kit: &Kit,
    colors: StartColors,
) -> El {
    let profile_group = profile
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|folder| !folder.is_empty())
        .unwrap_or("Connection");
    let read_only = profile.access_mode == ProfileAccessMode::ReadOnly;
    let badge_color = if read_only {
        colors.warning
    } else {
        colors.accent
    };
    let access = if read_only { "Read only" } else { "Read/write" };
    let label = format!(
        "{}, {}, {}",
        profile.name, destination.database_name, destination.table_name
    );
    let saved_for_mouse = destination.clone();
    let saved_for_key = destination.clone();
    col()
        .key(format!("quick-connect-card-{index}"))
        .w_full()
        .min_h(190.0)
        .gap(22.0)
        .padding(16.0)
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
        .on_double_press_tx(move |state: &mut State, _| {
            if state.quick_connect_pending.is_none() {
                crate::open_quick_connect(state, saved_for_mouse.clone());
            }
        })
        .focusable(true)
        .on_key(move |state: &mut State, event, _| {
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
                .gap(10.0)
                .center_y()
                .child(
                    row()
                        .w(42.0)
                        .h(42.0)
                        .center()
                        .radius(10.0)
                        .fill(colors.accent_wash)
                        .child(
                            icon(&rune_theme_opencode::icons::MONITOR, 19.0).color(colors.accent),
                        ),
                )
                .child(
                    col()
                        .gap(3.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(profile_group).font(kit.ty.small).color(colors.muted))
                        .child(
                            text(profile.name.clone())
                                .font(kit.ty.ui_medium)
                                .color(colors.text)
                                .truncate_middle(),
                        ),
                )
                .child(
                    text(access)
                        .font(kit.ty.small)
                        .color(badge_color)
                        .px(7.0)
                        .py(4.0)
                        .radius(10.0)
                        .fill(badge_color.alpha(0.15)),
                ),
        )
        .child(
            col()
                .gap(7.0)
                .child(
                    row()
                        .gap(7.0)
                        .center_y()
                        .child(icon(&rune_theme_opencode::icons::CUBE, 14.0).color(colors.accent))
                        .child(
                            text(destination.database_name.clone())
                                .font(kit.ty.ui_medium)
                                .color(colors.text)
                                .truncate_middle(),
                        ),
                )
                .child(
                    row()
                        .gap(7.0)
                        .center_y()
                        .child(
                            icon(&rune_theme_opencode::icons::GRID_PLUS, 14.0).color(colors.muted),
                        )
                        .child(
                            text(destination.table_name.clone())
                                .font(kit.ty.small)
                                .color(colors.muted)
                                .truncate_middle(),
                        ),
                ),
        )
}

/// Swift's `NewTabView` help text names the exact destination. Keep the
/// database and table names from the saved record in the tooltip.
fn quick_connect_help(destination: &RecentQuickConnectRecord) -> String {
    format!(
        "Double-click to open {}.{} with fresh browse controls",
        destination.database_name, destination.table_name
    )
}

fn access_mode_label(mode: ProfileAccessMode) -> &'static str {
    match mode {
        ProfileAccessMode::ReadOnly => "Read only",
        ProfileAccessMode::ReadWrite => "Read/write",
    }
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
    use rune::{Env, Runtime};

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
    fn environment_badge_shows_only_when_a_label_is_set() {
        let id = "badge-regression-profile";
        set_environment_labels(HashMap::new());
        assert_eq!(environment_label(id), None);
        assert_eq!(
            crate::profile_editor::environment_badge(id),
            None,
            "an unlabeled profile renders no badge"
        );

        let mut labels = HashMap::new();
        labels.insert(id.to_owned(), "production".to_owned());
        set_environment_labels(labels);
        assert_eq!(environment_label(id).as_deref(), Some("production"));
        assert_eq!(
            crate::profile_editor::environment_badge(&environment_label(id).unwrap()),
            Some(("PROD", "#E5484D"))
        );

        set_environment_labels(HashMap::new());
        assert_eq!(environment_label(id), None);
    }

    #[test]
    fn environment_label_never_changes_profile_access_mode() {
        let mut record = profile("env-access", "Env access", None);
        record.access_mode = ProfileAccessMode::ReadWrite;
        let before = record.access_mode.clone();
        let mut labels = HashMap::new();
        labels.insert(record.id.clone(), "production".to_owned());
        set_environment_labels(labels);
        assert_eq!(record.access_mode, before);
        assert!(environment_label(&record.id).is_some());
        set_environment_labels(HashMap::new());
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
            "Double-click to open tenant_07.audit_log with fresh browse controls"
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
}
