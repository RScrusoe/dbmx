//! Rune presentation for the native shell's bounded context-tab strip.
//!
//! This module owns no tabs and performs no workspace or engine operations. The host supplies
//! an immutable presentation snapshot, keeps the small menu state, and handles callbacks. The
//! view emits intent only: select, add, close, duplicate, and reorder.

use rune::{
    col, icon, row, text, Color, Cursor, Cx, Drag, Edge, El, Key, KeyEvent, Phase, Spring,
    SpringPair, TextStyle, Transition, Tx,
};
use rune_kit::{IconButton, IconButtonVariant, Kit, Menu, MenuItem};

pub const MAX_VISIBLE_TABS: usize = 8;
const TAB_MIN_WIDTH: f32 = 84.0;
const TAB_MAX_WIDTH: f32 = 176.0;
const TAB_HEIGHT: f32 = 30.0;
/// Leading colour stub an inactive connection-coloured tab keeps; the active
/// tab's indicator spans the whole tab instead.
const TAB_INDICATOR_STUB_WIDTH: f32 = 14.0;

/// Critically damped spring shared by the G10 panel reveal and the G11 shared-element
/// morphs. 160 ms, zero bounce: no scale overshoot, inside the 200 ms guardrail.
pub const PANEL_SPRING: Spring = Spring::new(0.16, 0.0);

/// Directional enter/exit for tab chrome, the tab panel and the row inspector.
///
/// A soft bottom-edge reveal never changes layout geometry, and springs stay
/// critically damped. Reduce Motion drops motion entirely so content lands whole
/// on the frame it mounts. This is the single motion policy for these surfaces;
/// page installs, grid rows and find results must not use it.
pub fn panel_transition(reduced_motion: bool) -> Transition {
    if reduced_motion {
        Transition::none()
    } else {
        Transition::reveal(Edge::Bottom).springs(SpringPair::with_exit_ratio(PANEL_SPRING, 0.85))
    }
}

/// Attach the shared panel motion to one shell element. Under Reduce Motion the
/// element also gets `Spring::NONE` so its own property springs cannot animate.
pub fn with_panel_motion(el: El, reduced_motion: bool) -> El {
    if reduced_motion {
        el.transition(panel_transition(true)).motion(Spring::NONE)
    } else {
        el.transition(panel_transition(false))
    }
}

/// Host-provided immutable data for one tab. `title` is the full Swift title
/// (`profile · database › table`) so this view can retain its current label rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabPresentation {
    pub id: String,
    pub title: String,
    pub can_duplicate: bool,
    /// Display color-token for the profile behind this tab (its own tag, else
    /// its folder's color), when one exists.
    pub color_token: Option<String>,
    /// Database appended to the compact label when another open tab shows the
    /// same table name, so two "orders" tabs stay distinguishable.
    pub database_label: Option<String>,
}

impl TabPresentation {
    pub fn new(id: impl Into<String>, title: impl Into<String>, can_duplicate: bool) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            can_duplicate,
            color_token: None,
            database_label: None,
        }
    }

    pub fn with_color_token(mut self, token: Option<String>) -> Self {
        self.color_token = token;
        self
    }

    pub fn with_database_label(mut self, database: Option<String>) -> Self {
        self.database_label = database;
        self
    }

    /// Swift shows the table name as the compact label, keeping the full path in its tooltip.
    pub fn label(&self) -> (&str, Option<&str>) {
        if let Some((_, table)) = self.title.split_once("› ") {
            (table, Some(self.title.as_str()))
        } else {
            (self.title.as_str(), None)
        }
    }
}

/// Active-tab accent and its quiet background wash, supplied by the shell's
/// existing user-configurable accent preference.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabsViewAccent {
    pub color: Color,
    pub wash: Color,
}

/// The only mutable state this presentation needs. Keep it in the host so a
/// redraw can retain an open context menu without giving the view tab ownership.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabsViewState {
    pub context_menu: Option<TabContextMenuState>,
    pub hovered_tab_id: Option<String>,
    /// Tab currently under the pointer during a reorder drag, stroked in accent.
    pub drag_target_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabContextMenuState {
    pub tab_id: String,
    pub point: [f32; 2],
}

/// Minimal state and event boundary required to mount [`view`]. Implementations
/// should update their tab/workspace model in response to the callbacks.
pub trait TabsViewHost: 'static {
    fn tabs_view_items(&self) -> &[TabPresentation];
    fn tabs_view_active_id(&self) -> &str;
    fn tabs_view_can_add(&self) -> bool;
    fn tabs_view_accent(&self, kit: &Kit) -> TabsViewAccent;
    fn tabs_view_state(&self) -> &TabsViewState;
    fn tabs_view_state_mut(&mut self) -> &mut TabsViewState;

    fn tabs_view_select(&mut self, id: &str, tx: &mut Tx);
    fn tabs_view_add(&mut self);
    fn tabs_view_close(&mut self, id: &str, tx: &mut Tx);
    fn tabs_view_duplicate(&mut self, id: &str, tx: &mut Tx);
    /// Request moving `id` to the supplied destination index in current order.
    fn tabs_view_reorder(&mut self, id: &str, destination_index: usize);
}

/// Build a compact, horizontally scrolling tab strip. Append `overlays` to the
/// host's root after this element, following the pattern used by Rune menu views.
pub fn view<H: TabsViewHost>(host: &H, cx: &mut Cx<H>, kit: &Kit, overlays: &mut Vec<El>) -> El {
    let items = host.tabs_view_items();
    let active_id = host.tabs_view_active_id().to_owned();
    let accent = host.tabs_view_accent(kit);
    let count = items.len().min(MAX_VISIBLE_TABS);
    let tab_bounds: Vec<_> = items
        .iter()
        .take(count)
        .map(|item| cx.window_layout(&format!("context-tab-{}", item.id)))
        .collect();
    let drag_target_ids: Vec<String> = items
        .iter()
        .take(count)
        .map(|item| item.id.clone())
        .collect();
    let drop_target_id = host.tabs_view_state().drag_target_id.clone();
    let mut contents = row()
        .key("context-tab-strip-items")
        .h(TAB_HEIGHT)
        .gap(4.0)
        .center_y()
        .px(10.0);

    for (tab_index, item) in items.iter().take(MAX_VISIBLE_TABS).enumerate() {
        let id = item.id.clone();
        let active = id == active_id;
        let menu_anchor = tab_bounds
            .get(tab_index)
            .and_then(|rect| *rect)
            .map(|rect| [rect[0] + 8.0, rect[1] + rect[3]])
            .unwrap_or([0.0, 0.0]);
        // The connection's color owns the tab's accent when it has one; a tab
        // without a connection color keeps the shell's accent.
        let tag_color = item
            .color_token
            .as_deref()
            .and_then(crate::profile_editor::color_tag)
            .and_then(crate::theme::try_color);
        let tab_accent = tag_color.map_or(accent, |tag| TabsViewAccent {
            color: tag,
            wash: kit.alpha(tag, 0.15),
        });
        let (label, tooltip) = item.label();
        let label = match item.database_label.as_deref() {
            Some(database) => format!("{label} · {database}"),
            None => label.to_owned(),
        };
        let help = tooltip.map(str::to_owned).unwrap_or_else(|| label.clone());
        let close_visible =
            active || host.tabs_view_state().hovered_tab_id.as_deref() == Some(&item.id);
        let context_id = item.id.clone();
        let close = if close_visible {
            IconButton::new(&rune_theme_opencode::icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Mini)
                .label(format!("Close {label}"))
                .help(format!("Close {label}"))
                .on_press_tx({
                    let id = id.clone();
                    move |host: &mut H, tx: &mut Tx| host.tabs_view_close(&id, tx)
                })
                .build(kit)
                .key(format!("context-tab-close-{id}"))
                // The tab itself is the Tab stop. Closing stays on Cmd-W and
                // the tab's menu; the pointer can still press this affordance.
                .tab_index(-1)
        } else {
            row()
                .key(format!("context-tab-close-{id}"))
                .size(16.0, 16.0)
                .a11y_hidden()
        };

        let tab_id = item.id.clone();
        let key_tab_id = item.id.clone();
        let mut tab = col()
            .key(format!("context-tab-{}", item.id))
            .h(TAB_HEIGHT)
            .min_w(TAB_MIN_WIDTH)
            .max_w(TAB_MAX_WIDTH)
            .grow(1.0)
            .shrink()
            .radius(kit.radius.sm)
            // Every tab is a box on the strip, and the open tab carries the
            // connection's accent wash so it is unmistakably the active one.
            .fill(if active {
                tab_accent.wash
            } else {
                kit.c.layer_02
            })
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .role("tab")
            .focusable(true)
            .focus_selected(active)
            .on_key(move |host: &mut H, event, tx| {
                handle_tab_key(host, &key_tab_id, menu_anchor, event, tx)
            })
            .label(label.clone())
            .help(help)
            .on_press_tx({
                let id = item.id.clone();
                move |host: &mut H, tx: &mut Tx| host.tabs_view_select(&id, tx)
            })
            .on_drag({
                let id = item.id.clone();
                let bounds = tab_bounds.clone();
                let target_ids = drag_target_ids.clone();
                move |host: &mut H, drag: &mut Drag, _: &mut Tx| {
                    let finished = drag.phase == Phase::Up || drag.cancelled();
                    if finished {
                        host.tabs_view_state_mut().drag_target_id = None;
                    } else {
                        let [x, y] = drag.window_point();
                        host.tabs_view_state_mut().drag_target_id = bounds
                            .iter()
                            .position(|rect| {
                                rect.is_some_and(|r| {
                                    x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
                                })
                            })
                            .and_then(|index| target_ids.get(index).cloned());
                    }
                    if drag.phase != Phase::Up || drag.cancelled() || drag.dx.abs() < 4.0 {
                        return;
                    }
                    let [x, y] = drag.window_point();
                    if let Some(index) = bounds.iter().position(|rect| {
                        rect.is_some_and(|r| {
                            x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
                        })
                    }) {
                        host.tabs_view_reorder(&id, index);
                    }
                }
            })
            .on_hover_change(move |host: &mut H, hovering, _| {
                let state = host.tabs_view_state_mut();
                if hovering {
                    state.hovered_tab_id = Some(tab_id.clone());
                } else if state.hovered_tab_id.as_deref() == Some(&tab_id) {
                    state.hovered_tab_id = None;
                }
            })
            .on_secondary_press(move |host: &mut H, point, _| {
                host.tabs_view_state_mut().context_menu = Some(TabContextMenuState {
                    tab_id: context_id.clone(),
                    point: [point.x, point.y],
                });
            })
            .on_middle_press({
                let id = item.id.clone();
                move |host: &mut H, tx: &mut Tx| host.tabs_view_close(&id, tx)
            });
        if drop_target_id.as_deref() == Some(item.id.as_str()) {
            tab = tab.border(1.5, accent.color);
        }
        // A 2 px top line in the connection's colour, painted over the top edge
        // without taking layout space. Only the active tab spans the tab; an
        // inactive connection-coloured tab keeps a short leading stub, and an
        // untagged inactive tab carries no line at all.
        let cap = row()
            .key(format!("context-tab-color-cap-{}", item.id))
            .absolute(0.0, 0.0)
            .h(2.0)
            .radius(1.0)
            .fill(tab_accent.color);
        if active {
            tab = tab.child(cap.w_full());
        } else if tag_color.is_some() {
            tab = tab.child(cap.w(TAB_INDICATOR_STUB_WIDTH));
        }
        let body = row()
            .key(format!("context-tab-body-{}", item.id))
            .h(TAB_HEIGHT)
            .gap(5.0)
            .center_y()
            .px(8.0)
            .child(
                icon(&rune_theme_opencode::icons::OUTLINE_PAIR, 12.0).color(if active {
                    kit.c.icon_base
                } else {
                    kit.c.icon_muted
                }),
            )
            .child(
                text(label)
                    .font(TextStyle::new(11.0, if active { 500.0 } else { 400.0 }))
                    .color(if active {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .truncate_fade()
                    .min_w(0.0)
                    .grow(1.0),
            )
            .child(close);
        tab = tab.child(body);
        tab = with_panel_motion(tab, cx.is_reduced_motion());
        contents = contents.child(tab);
    }

    let add_enabled = host.tabs_view_can_add() && count < MAX_VISIBLE_TABS;
    let add = row()
        .key("add-context-tab")
        .size(crate::theme::size::control_sm, TAB_HEIGHT)
        .center_y()
        .items_center()
        .radius(kit.radius.sm)
        .cursor(if add_enabled {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .role("button")
        .focusable(true)
        .on_key(handle_key::<H>)
        .label(if add_enabled {
            "New tab"
        } else {
            "Maximum 8 tabs"
        })
        .help(if add_enabled {
            "New context tab (⌘T)"
        } else {
            "Maximum 8 tabs"
        })
        .dim(if add_enabled { 1.0 } else { 0.45 })
        .on_press_tx(move |host: &mut H, _: &mut Tx| {
            if add_enabled {
                host.tabs_view_add();
            }
        })
        .child(icon(&rune_theme_opencode::icons::PLUS, 14.0).color(kit.c.icon_muted));
    contents = contents.child(add);

    let mut strip = row()
        .key("context-tab-strip")
        // Keep this outside the scroller so tabs never slide under native controls.
        .pl(cx.titlebar_inset())
        .w_full()
        // Full titlebar height: the native traffic lights centre in this band,
        // so the tab row must centre here too (see TITLEBAR_CENTER_Y).
        .h(crate::theme::TITLEBAR_CENTER_Y * 2.0)
        .min_w(0.0)
        .items_center()
        .fill(crate::theme::surface::chrome(kit))
        .role("tablist")
        .label("Context tabs")
        .focusable(true)
        .focus_group()
        .on_key(handle_key::<H>);
    strip = strip.child(
        row()
            .key("context-tab-strip-scroll")
            .w_full()
            .h_full()
            .min_w(0.0)
            .center_y()
            .scroll_x()
            .child(contents),
    );

    let menu_state = host.tabs_view_state().context_menu.clone();
    if let Some(menu_state) = menu_state {
        if let Some(index) = items
            .iter()
            .take(MAX_VISIBLE_TABS)
            .position(|item| item.id == menu_state.tab_id)
        {
            let item = items[index].clone();
            let menu_key = format!("context-tab-menu-{}", item.id);
            let close_id = item.id.clone();
            let duplicate_id = item.id.clone();
            let left_id = item.id.clone();
            let right_id = item.id.clone();
            let menu = Menu::new(menu_key)
                .at(menu_state.point[0], menu_state.point[1])
                .open(true)
                .item(
                    MenuItem::new("Duplicate Tab")
                        .shortcut("⌘D")
                        .disabled(!item.can_duplicate || !host.tabs_view_can_add())
                        .on_select_tx(move |host: &mut H, tx| {
                            host.tabs_view_state_mut().context_menu = None;
                            host.tabs_view_duplicate(&duplicate_id, tx);
                        }),
                )
                .item(
                    MenuItem::new("Move Left")
                        .shortcut("⌘⇧[")
                        .disabled(index == 0)
                        .on_select_tx(move |host: &mut H, _| {
                            host.tabs_view_state_mut().context_menu = None;
                            host.tabs_view_reorder(&left_id, index.saturating_sub(1));
                        }),
                )
                .item(
                    MenuItem::new("Move Right")
                        .shortcut("⌘⇧]")
                        .disabled(index + 1 >= count)
                        .on_select_tx(move |host: &mut H, _| {
                            host.tabs_view_state_mut().context_menu = None;
                            host.tabs_view_reorder(
                                &right_id,
                                (index + 1).min(count.saturating_sub(1)),
                            );
                        }),
                )
                .separator()
                .item(MenuItem::new("Close Tab").shortcut("⌘W").on_select_tx(
                    move |host: &mut H, tx| {
                        host.tabs_view_state_mut().context_menu = None;
                        host.tabs_view_close(&close_id, tx);
                    },
                ))
                .on_close(|host: &mut H| host.tabs_view_state_mut().context_menu = None);
            let _ = menu.build(kit, overlays);
        }
    }
    col()
        .key("context-tab-strip-frame")
        .role("navigation")
        .w_full()
        .fill(crate::theme::surface::chrome(kit))
        .child(strip)
        .child(
            row()
                .key("context-tab-strip-hairline")
                .w_full()
                .h(crate::theme::size::divider)
                .fill(kit.c.border_muted),
        )
        // Breathing room so the tabs never touch the breadcrumb below.
        .pb(crate::theme::size::titlebar_strip_bottom)
}

/// Moves tab `id` one slot in `delta`'s direction among the visible tabs.
fn reorder_tab<H: TabsViewHost>(host: &mut H, id: &str, delta: isize) {
    let items = host
        .tabs_view_items()
        .iter()
        .take(MAX_VISIBLE_TABS)
        .collect::<Vec<_>>();
    let Some(current) = items.iter().position(|item| item.id == id) else {
        return;
    };
    let destination = if delta < 0 {
        current.checked_sub(1)
    } else {
        (current + 1 < items.len()).then_some(current + 1)
    };
    if let Some(destination) = destination {
        host.tabs_view_reorder(id, destination);
    }
}

/// Cmd-Shift-[ / Cmd-Shift-] reorder the tab, by the shifted character a
/// layout types or by the physical bracket key.
fn tab_reorder_delta(event: &KeyEvent, tx: &Tx) -> Option<isize> {
    let m = event.mods;
    if !m.cmd || !m.shift || m.alt || m.ctrl || m.logo {
        return None;
    }
    match event.key {
        Key::Command('[') | Key::Command('{') => Some(-1),
        Key::Command(']') | Key::Command('}') => Some(1),
        _ => match tx.physical_key() {
            Some(rune::PhysicalKeyCode::BracketLeft) => Some(-1),
            Some(rune::PhysicalKeyCode::BracketRight) => Some(1),
            _ => None,
        },
    }
}

/// One tab's keys: its own context menu first, then the strip-wide shortcuts.
fn handle_tab_key<H: TabsViewHost>(
    host: &mut H,
    tab_id: &str,
    anchor: [f32; 2],
    event: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if crate::keybind_catalog::is_context_menu_key(event) {
        host.tabs_view_state_mut().context_menu = Some(TabContextMenuState {
            tab_id: tab_id.to_owned(),
            point: anchor,
        });
        return true;
    }
    if let Some(delta) = tab_reorder_delta(event, tx) {
        reorder_tab(host, tab_id, delta);
        return true;
    }
    handle_key(host, event, tx)
}

fn handle_key<H: TabsViewHost>(host: &mut H, event: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(delta) = tab_reorder_delta(event, tx) {
        let active = host.tabs_view_active_id().to_owned();
        reorder_tab(host, &active, delta);
        return true;
    }
    if event.is_command('t') {
        if host.tabs_view_can_add() && host.tabs_view_items().len() < MAX_VISIBLE_TABS {
            host.tabs_view_add();
        }
        return true;
    }
    if event.is_command('w') {
        let id = host.tabs_view_active_id().to_owned();
        host.tabs_view_close(&id, tx);
        return true;
    }
    if event.is_command('d') {
        let id = host.tabs_view_active_id().to_owned();
        let can_duplicate = host
            .tabs_view_items()
            .iter()
            .take(MAX_VISIBLE_TABS)
            .find(|item| item.id == id)
            .is_some_and(|item| item.can_duplicate);
        if can_duplicate && host.tabs_view_can_add() {
            host.tabs_view_duplicate(&id, tx);
        }
        return true;
    }
    let active = host.tabs_view_active_id().to_owned();
    let items = host
        .tabs_view_items()
        .iter()
        .take(MAX_VISIBLE_TABS)
        .collect::<Vec<_>>();
    let Some(current) = items.iter().position(|item| item.id == active) else {
        return false;
    };
    let destination = match event.key {
        Key::Left => current.checked_sub(1),
        Key::Right => (current + 1 < items.len()).then_some(current + 1),
        Key::Home => Some(0),
        Key::End => items.len().checked_sub(1),
        Key::Tab if event.mods.ctrl => Some(if event.mods.shift {
            current
                .checked_sub(1)
                .unwrap_or(items.len().saturating_sub(1))
        } else {
            (current + 1) % items.len()
        }),
        _ => None,
    };
    if let Some(index) = destination {
        if let Some(id) = items.get(index).map(|item| item.id.clone()) {
            host.tabs_view_select(&id, tx);
        }
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Host {
        items: Vec<TabPresentation>,
        active: String,
        state: TabsViewState,
        actions: Vec<String>,
        add_ok: bool,
    }
    impl TabsViewHost for Host {
        fn tabs_view_items(&self) -> &[TabPresentation] {
            &self.items
        }
        fn tabs_view_active_id(&self) -> &str {
            &self.active
        }
        fn tabs_view_can_add(&self) -> bool {
            self.add_ok
        }
        fn tabs_view_accent(&self, kit: &Kit) -> TabsViewAccent {
            TabsViewAccent {
                color: kit.c.text_accent,
                wash: kit.alpha(kit.c.text_accent, 0.15),
            }
        }
        fn tabs_view_state(&self) -> &TabsViewState {
            &self.state
        }
        fn tabs_view_state_mut(&mut self) -> &mut TabsViewState {
            &mut self.state
        }
        fn tabs_view_select(&mut self, id: &str, _: &mut Tx) {
            self.actions.push(format!("select:{id}"));
            self.active = id.into();
        }
        fn tabs_view_add(&mut self) {
            self.actions.push("add".into());
        }
        fn tabs_view_close(&mut self, id: &str, _: &mut Tx) {
            self.actions.push(format!("close:{id}"));
        }
        fn tabs_view_duplicate(&mut self, id: &str, _: &mut Tx) {
            self.actions.push(format!("duplicate:{id}"));
        }
        fn tabs_view_reorder(&mut self, id: &str, to: usize) {
            self.actions.push(format!("reorder:{id}:{to}"));
        }
    }
    fn runtime_view(host: &Host, cx: &mut Cx<Host>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        let mut overlays = Vec::new();
        let strip = view(host, cx, kit, &mut overlays);
        let mut root = row().child(strip);
        for overlay in overlays {
            root = root.child(overlay);
        }
        root
    }
    #[test]
    fn runtime_tabs_clear_native_controls_and_follow_fullscreen_inset() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let host = Host {
                items: vec![TabPresentation::new("one", "New tab", true)],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            runtime.set_titlebar_inset(88.0);
            runtime.frame(0.0);
            for key in [
                "context-tab-one",
                "add-context-tab",
                "context-tab-strip-scroll",
            ] {
                let elements = runtime.elements();
                let item = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap();
                assert!(
                    item.rect[0] >= 88.0,
                    "{key} overlaps native controls: {:?}",
                    item.rect
                );
            }
            runtime.set_titlebar_inset(0.0);
            runtime.frame(0.1);
            let elements = runtime.elements();
            let tab = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("context-tab-one"))
                .unwrap();
            assert!(
                tab.rect[0] < 88.0,
                "fullscreen should release reserved space"
            );
        }
    }

    #[test]
    fn titlebar_controls_share_the_native_centre_line() {
        use rune::{Env, Runtime};
        // Same band roles the tree verifier checks: one row of controls.
        const BAND_ROLES: [&str; 5] = ["icon", "text", "button", "tab", "tablist"];
        let one = vec![TabPresentation::new("one", "New tab", true)];
        let many: Vec<_> = (0..MAX_VISIBLE_TABS)
            .map(|index| TabPresentation::new(format!("t{index}"), format!("table_{index}"), true))
            .collect();
        for items in [one, many] {
            for size in [(900.0, 620.0), (1280.0, 800.0)] {
                for inset in [88.0, 0.0] {
                    let host = Host {
                        active: items[0].id.clone(),
                        items: items.clone(),
                        add_ok: true,
                        ..Host::default()
                    };
                    let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
                    runtime.set_titlebar_inset(inset);
                    runtime.frame(0.0);
                    let mut checked = 0;
                    for element in runtime.elements() {
                        let [_, y, _, height] = element.rect;
                        if !BAND_ROLES.contains(&element.role)
                            || y < 0.0
                            || y + height > crate::theme::TITLEBAR_CENTER_Y * 2.0 + 0.5
                        {
                            continue;
                        }
                        let centre = y + height / 2.0;
                        assert!(
                            (centre - crate::theme::TITLEBAR_CENTER_Y).abs() <= 0.5,
                            "{} centre-y {centre} != {} at {size:?} inset {inset}",
                            element.key.as_deref().unwrap_or(&element.path),
                            crate::theme::TITLEBAR_CENTER_Y,
                        );
                        checked += 1;
                    }
                    assert!(checked >= 3, "expected titlebar controls, found {checked}");
                }
            }
        }
    }

    #[test]
    fn color_tag_decorates_the_top_indicator_without_moving_tabs_at_either_size() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let untagged = Host {
                items: vec![TabPresentation::new("one", "Prod · tenant › orders", true)],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let tagged = Host {
                items: vec![TabPresentation::new("one", "Prod · tenant › orders", true)
                    .with_color_token(Some("red".into()))],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut plain = Runtime::new(untagged, runtime_view, size, Env::new(true, 1.0));
            plain.frame(0.0);
            let mut decorated = Runtime::new(tagged, runtime_view, size, Env::new(true, 1.0));
            decorated.frame(0.0);
            let decorated_elements = decorated.elements();
            let tab_rect = decorated_elements
                .iter()
                .find(|element| element.key.as_deref() == Some("context-tab-one"))
                .unwrap()
                .rect;
            let mark = decorated_elements
                .iter()
                .find(|element| element.key.as_deref() == Some("context-tab-color-cap-one"))
                .expect("tagged tab shows its top indicator");
            assert_eq!(mark.fill, crate::theme::color("#E5484D"));
            assert_eq!(mark.rect[3], 2.0, "the indicator is a 2 pt line");
            assert_eq!(
                mark.rect[1], tab_rect[1],
                "the indicator sits on the top edge"
            );
            assert!(
                !decorated_elements.iter().any(|element| element
                    .key
                    .as_deref()
                    .is_some_and(|key| key.contains("tag-mark") || key.contains("tag-dot"))),
                "the old bottom tag stub is gone"
            );
            let plain_tab = plain
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("context-tab-one"))
                .unwrap()
                .rect;
            let tagged_tab = decorated
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("context-tab-one"))
                .unwrap()
                .rect;
            assert_eq!(plain_tab, tagged_tab, "tag must not change tab geometry");
        }
    }

    #[test]
    fn runtime_strip_renders_bounded_labels_add_and_context_menu() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let host = Host {
                items: vec![
                    TabPresentation::new("one", "Local · tenant › customers", true),
                    TabPresentation::new("two", "Local · tenant › orders", true),
                ],
                active: "one".into(),
                add_ok: true,
                state: TabsViewState {
                    context_menu: Some(TabContextMenuState {
                        tab_id: "one".into(),
                        point: [100.0, 40.0],
                    }),
                    ..TabsViewState::default()
                },
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("context-tab-one")));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("context-tab-close-one")));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("add-context-tab")));
            assert!(elements
                .iter()
                .any(|e| e.text.as_deref() == Some("customers")));
            runtime.frame(0.1);
            assert!(runtime
                .elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Move Right")));
            assert!(runtime
                .elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Duplicate Tab")));
            let target = runtime
                .elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some("Move Right"))
                .unwrap()
                .rect;
            let (x, y) = (target[0] + target[2] / 2.0, target[1] + target[3] / 2.0);
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(0.2);
            assert_eq!(runtime.state.actions, ["reorder:one:1"]);
            assert!(runtime.state.state.context_menu.is_none());
            let accessibility = runtime.accessibility_json();
            // window → strip frame → tab list → scroll → items → tab
            let tab = &accessibility["children"][0]["children"][0]["children"][0]["children"][0]
                ["children"][0];
            assert_eq!(tab["key"], "context-tab-one", "{accessibility}");
            assert_eq!(tab["states"][0], "selected", "{accessibility}");
        }
    }
    #[test]
    fn runtime_pointer_and_keyboard_emit_host_intents_only() {
        use rune::{Env, Runtime};
        let host = Host {
            items: vec![
                TabPresentation::new("one", "profile", true),
                TabPresentation::new("two", "profile2", true),
            ],
            active: "one".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let second_tab = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("context-tab-two"))
            .unwrap()
            .rect;
        let (x, y) = (
            second_tab[0] + second_tab[2] / 2.0,
            second_tab[1] + second_tab[3] / 2.0,
        );
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.05);
        let add = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("add-context-tab"))
            .unwrap()
            .rect;
        let (x, y) = (add[0] + add[2] / 2.0, add[1] + add[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.1);
        assert_eq!(runtime.state.actions, ["select:two", "add"]);
        runtime.key(KeyEvent {
            key: Key::Left,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        runtime.key(KeyEvent {
            key: Key::Command('d'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(0.1);
        assert_eq!(
            runtime.state.actions,
            ["select:two", "add", "select:one", "duplicate:one"]
        );
        runtime.key(KeyEvent {
            key: Key::Command('w'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(0.1);
        assert_eq!(
            runtime.state.actions,
            [
                "select:two",
                "add",
                "select:one",
                "duplicate:one",
                "close:one"
            ]
        );
        runtime.frame(0.2);
        let close = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("context-tab-close-one"))
            .unwrap()
            .rect;
        let (x, y) = (close[0] + close[2] / 2.0, close[1] + close[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.3);
        assert_eq!(
            runtime.state.actions,
            [
                "select:two",
                "add",
                "select:one",
                "duplicate:one",
                "close:one",
                "close:one"
            ]
        );
    }

    #[test]
    fn mounted_tabs_are_single_tab_stops_and_arrows_home_end_walk_them() {
        use rune::{Env, Mods, Runtime};
        let host = Host {
            items: vec![
                TabPresentation::new("one", "First", true),
                TabPresentation::new("two", "Second", true),
                TabPresentation::new("three", "Third", true),
            ],
            active: "one".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let press = |runtime: &mut Runtime<Host>, key: Key| {
            runtime.key(KeyEvent {
                key,
                mods: Mods::default(),
            });
            runtime.frame(0.05);
        };
        let focused_key = |runtime: &Runtime<Host>| {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
        };
        let mut stops = Vec::new();
        for _ in 0..4 {
            press(&mut runtime, Key::Tab);
            stops.push(focused_key(&runtime).expect("Tab lands on a stop"));
        }
        assert!(
            stops
                .iter()
                .all(|stop| !stop.starts_with("context-tab-close-")),
            "a tab's close button is never a Tab stop: {stops:?}"
        );
        assert_eq!(
            &stops[..2],
            ["context-tab-strip", "context-tab-one"],
            "each tab contributes exactly one stop, the tab itself"
        );
        assert_eq!(&stops[2..], &stops[..2], "the Tab cycle repeats");

        press(&mut runtime, Key::End);
        press(&mut runtime, Key::Home);
        press(&mut runtime, Key::Right);
        press(&mut runtime, Key::Left);
        assert_eq!(
            runtime.state.actions,
            ["select:three", "select:one", "select:two", "select:one"],
            "arrows and Home/End walk the visible tabs"
        );
        runtime.key(KeyEvent {
            key: Key::Command('w'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        });
        runtime.frame(0.05);
        assert_eq!(
            runtime.state.actions.last().map(String::as_str),
            Some("close:one"),
            "Cmd-W closes the active tab without a close button"
        );
    }

    #[test]
    fn runtime_drag_marks_and_clears_drop_target() {
        use rune::{Env, Runtime};
        let host = Host {
            items: vec![
                TabPresentation::new("one", "First", true),
                TabPresentation::new("two", "Second", true),
            ],
            active: "one".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let a = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-one"))
            .unwrap()
            .rect;
        let b = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-two"))
            .unwrap()
            .rect;
        let start = (a[0] + 20.0, a[1] + a[3] / 2.0);
        let end = (b[0] + 20.0, b[1] + b[3] / 2.0);
        runtime.pointer_move(start.0, start.1);
        runtime.pointer_down(start.0, start.1);
        runtime.pointer_move(end.0, end.1);
        runtime.frame(0.05);
        assert_eq!(runtime.state.state.drag_target_id.as_deref(), Some("two"));
        runtime.pointer_up(end.0, end.1);
        runtime.frame(0.1);
        assert!(runtime.state.state.drag_target_id.is_none());
        assert_eq!(runtime.state.actions, ["reorder:one:1"]);
    }

    #[test]
    fn runtime_drag_drops_on_another_tab_at_both_sizes() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let host = Host {
                items: vec![
                    TabPresentation::new("one", "First", true),
                    TabPresentation::new("two", "Second", true),
                ],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            runtime.frame(0.1);
            let elements = runtime.elements();
            let a = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("context-tab-one"))
                .unwrap()
                .rect;
            let b = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("context-tab-two"))
                .unwrap()
                .rect;
            let start = (a[0] + 20.0, a[1] + a[3] / 2.0);
            let end = (b[0] + 20.0, b[1] + b[3] / 2.0);
            runtime.pointer_move(start.0, start.1);
            runtime.pointer_down(start.0, start.1);
            runtime.pointer_move(end.0, end.1);
            runtime.pointer_up(end.0, end.1);
            runtime.frame(0.2);
            assert_eq!(runtime.state.actions, ["reorder:one:1"]);
        }
    }

    #[test]
    fn runtime_reverse_drag_and_cancelled_drag() {
        use rune::{Env, Runtime};
        let host = Host {
            items: vec![
                TabPresentation::new("one", "First", true),
                TabPresentation::new("two", "Second", true),
            ],
            active: "one".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let a = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-one"))
            .unwrap()
            .rect;
        let b = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-two"))
            .unwrap()
            .rect;
        let start = (b[0] + 20.0, b[1] + b[3] / 2.0);
        let end = (a[0] + 20.0, a[1] + a[3] / 2.0);
        runtime.pointer_down(start.0, start.1);
        runtime.pointer_move(end.0, end.1);
        runtime.pointer_up(end.0, end.1);
        runtime.frame(0.1);
        assert_eq!(runtime.state.actions, ["reorder:two:0"]);
        runtime.state.actions.clear();
        runtime.pointer_down(start.0, start.1);
        runtime.pointer_move(end.0, end.1);
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.pointer_up(end.0, end.1);
        runtime.frame(0.2);
        assert!(
            runtime.state.actions.is_empty(),
            "cancelled drag must not reorder or select"
        );
    }

    #[test]
    fn runtime_drag_uses_scrolled_tab_positions() {
        use rune::{Env, Runtime};
        let host = Host {
            items: (0..8)
                .map(|i| TabPresentation::new(format!("{i}"), format!("Tab {i}"), true))
                .collect(),
            active: "0".into(),
            add_ok: false,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (350.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.wheel_xy(150.0, 20.0, -10000.0, 0.0);
        runtime.frame(0.1);
        runtime.frame(0.2);
        let elements = runtime.elements();
        let a = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-5"))
            .unwrap()
            .rect;
        let b = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("context-tab-6"))
            .unwrap()
            .rect;
        assert!(
            a[0] >= 0.0 && b[0] + b[2] <= 350.0,
            "targets must be visible: {a:?}, {b:?}"
        );
        let start = (a[0] + 20.0, a[1] + a[3] / 2.0);
        let end = (b[0] + 20.0, b[1] + b[3] / 2.0);
        runtime.pointer_down(start.0, start.1);
        runtime.pointer_move(end.0, end.1);
        runtime.pointer_up(end.0, end.1);
        runtime.frame(0.3);
        assert_eq!(runtime.state.actions, ["reorder:5:6"]);
    }

    #[test]
    fn runtime_caps_rendered_tabs_at_eight_even_if_host_snapshot_is_larger() {
        use rune::{Env, Runtime};
        let host = Host {
            items: (0..10)
                .map(|index| {
                    TabPresentation::new(format!("{index}"), format!("profile {index}"), true)
                })
                .collect(),
            active: "0".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        for index in 0..MAX_VISIBLE_TABS {
            assert!(elements.iter().any(|element| {
                element.key.as_deref() == Some(&format!("context-tab-{index}"))
            }));
        }
        assert!(!elements
            .iter()
            .any(|element| { element.key.as_deref() == Some("context-tab-8") }));
        let add = elements
            .into_iter()
            .find(|element| element.key.as_deref() == Some("add-context-tab"))
            .unwrap()
            .rect;
        let (x, y) = (add[0] + add[2] / 2.0, add[1] + add[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.1);
        assert!(runtime.state.actions.is_empty());
    }

    #[test]
    fn faded_tab_title_stays_bounded_and_keeps_full_text_at_both_sizes() {
        use rune::{Env, Runtime};
        let long_table = "an_extremely_long_table_name_that_cannot_fit_a_tab";
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let host = Host {
                items: vec![TabPresentation::new(
                    "one",
                    format!("Local · tenant › {long_table}"),
                    true,
                )],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let tab = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("context-tab-one"))
                .unwrap()
                .rect;
            let label = elements
                .iter()
                .find(|e| e.text.as_deref() == Some(long_table))
                .expect("a faded tab keeps its whole title");
            assert!(
                label.rect[0] >= tab[0] - 0.1
                    && label.rect[0] + label.rect[2] <= tab[0] + tab[2] + 0.1,
                "faded tab title escaped its tab: {:?} / {:?}",
                label.rect,
                tab
            );
        }
    }

    #[test]
    fn only_the_active_tab_spans_the_top_indicator() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let host = Host {
                items: vec![
                    TabPresentation::new("one", "Local · tenant › customers", true),
                    TabPresentation::new("two", "Local · tenant › orders", true),
                    TabPresentation::new("three", "Local · tenant › invoices", true)
                        .with_color_token(Some("red".into())),
                ],
                active: "two".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"))
                    .rect
            };
            let cap = |id: &str| format!("context-tab-color-cap-{id}");

            assert!(
                !elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some(cap("one").as_str())),
                "an untagged inactive tab carries no indicator"
            );

            let active_tab = rect("context-tab-two");
            let active_cap = rect(&cap("two"));
            assert_eq!(active_cap[3], 2.0, "the indicator is a 2 pt line");
            assert_eq!(active_cap[1], active_tab[1], "the indicator sits on top");
            assert!(
                (active_cap[2] - active_tab[2]).abs() <= 0.5,
                "the active indicator spans the tab: {active_cap:?} vs {active_tab:?}"
            );

            let tagged_tab = rect("context-tab-three");
            let tagged_cap = rect(&cap("three"));
            assert_eq!(tagged_cap[3], 2.0, "the stub is a 2 pt line");
            assert_eq!(tagged_cap[1], tagged_tab[1], "the stub sits on top");
            assert_eq!(
                tagged_cap[2], TAB_INDICATOR_STUB_WIDTH,
                "an inactive tagged tab keeps a short stub"
            );
            assert_eq!(tagged_cap[0], tagged_tab[0], "the stub leads the tab");

            for id in ["one", "two", "three"] {
                assert!(
                    !elements.iter().any(|element| element
                        .key
                        .as_deref()
                        .is_some_and(|key| key.contains(&format!("-mark-{id}"))
                            || key.contains(&format!("-underline-{id}")))),
                    "no underline or mark on {id}"
                );
            }
            let fill = |id: &str| {
                elements
                    .iter()
                    .find(|element| {
                        element.key.as_deref() == Some(format!("context-tab-{id}").as_str())
                    })
                    .unwrap()
                    .fill
            };
            assert!(
                fill("one").a > 0.9 && fill("three").a > 0.9,
                "inactive tabs are boxed surfaces"
            );
            assert_ne!(fill("two"), fill("one"), "the active tab is accented");
            assert!(
                fill("two").a > 0.0 && fill("two").a < fill("one").a,
                "the active wash tints the tab over the strip"
            );
            let center = |key: &str| {
                let rect = rect(key);
                rect[1] + rect[3] / 2.0
            };
            let add = center("add-context-tab");
            assert!((center("context-tab-body-two") - add).abs() <= 1.0);
            assert!((center("context-tab-close-two") - add).abs() <= 1.0);
        }
    }

    #[test]
    fn the_active_tab_wears_its_connection_colour_wash() {
        use rune::{Env, Runtime};
        let host = Host {
            items: vec![
                TabPresentation::new("one", "Local · tenant › customers", true),
                TabPresentation::new("two", "Local · tenant › orders", true)
                    .with_color_token(Some("red".into())),
            ],
            active: "two".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let fill = |id: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|element| {
                    element.key.as_deref() == Some(format!("context-tab-{id}").as_str())
                })
                .unwrap()
                .fill
        };
        let red = crate::theme::color("#E5484D");
        let active = fill("two");
        assert_eq!(
            (active.r, active.g, active.b),
            (red.r, red.g, red.b),
            "the active box carries the connection colour"
        );
        assert!(
            active.a > 0.0 && active.a < 0.5,
            "as a wash, not a solid slab: {active:?}"
        );
        let inactive = fill("one");
        assert!(
            (inactive.r - inactive.g).abs() < f32::EPSILON
                && (inactive.g - inactive.b).abs() < f32::EPSILON,
            "inactive tabs stay neutral: {inactive:?}"
        );
        assert!(
            inactive.a > 0.9,
            "inactive tabs are solid boxes: {inactive:?}"
        );
        assert_ne!(active, inactive);
    }

    #[test]
    fn tab_strip_ends_with_a_hairline() {
        use rune::{Env, Runtime};
        let host = Host {
            items: vec![TabPresentation::new(
                "one",
                "Local · tenant › customers",
                true,
            )],
            active: "one".into(),
            add_ok: true,
            ..Host::default()
        };
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let hairline = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("context-tab-strip-hairline"))
            .expect("tab strip hairline");
        assert_eq!(hairline.rect[3], crate::theme::size::divider);
        assert!(hairline.rect[2] > 0.0);
    }

    #[test]
    fn headless_tab_strip_png_and_tree_render_at_both_shell_sizes() {
        use rune::tooling::{headless, Args};

        let dir = std::env::temp_dir().join(format!("mydbms-tabs-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let png_path = dir.join(format!("{width}x{height}.png"));
            let tree_path = dir.join(format!("{width}x{height}.json"));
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
            let spec = rune::AppSpec::new(
                "Context tabs",
                (width as f32, height as f32),
                || Host {
                    items: vec![
                        TabPresentation::new("one", "Local · tenant › customers", true),
                        TabPresentation::new("two", "Prod · tenant › email_audit", true)
                            .with_color_token(Some("purple".into())),
                    ],
                    active: "two".into(),
                    add_ok: true,
                    ..Host::default()
                },
                runtime_view,
            );
            headless(rune::App::new(spec).windowless(), args);
            let png = std::fs::read(png_path).expect("tab strip PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            let tree = std::fs::read_to_string(tree_path).expect("tab strip element tree");
            assert!(tree.contains("context-tab-one"), "{tree}");
            assert!(tree.contains("add-context-tab"), "{tree}");
        }
    }

    #[test]
    fn tabs_panel_transition_is_a_critical_sub_200ms_reveal() {
        let transition = panel_transition(false);
        let reveal = transition
            .insertion
            .reveal
            .expect("tab enter uses a soft directional reveal");
        assert_eq!(reveal.edge, Edge::Bottom);
        assert!(transition.removal.reveal.is_some());
        assert_eq!(transition.springs.enter.bounce, 0.0, "critically damped");
        assert_eq!(transition.springs.exit.bounce, 0.0);
        assert!(transition.springs.enter.duration <= 0.2);
        assert!(transition.springs.exit.duration <= 0.2);
        assert!(
            transition.springs.exit.duration < transition.springs.enter.duration,
            "exit is shorter than enter"
        );
        assert_eq!(transition.insertion.offset, rune::Vec2::ZERO);
        assert_eq!(transition.insertion.offset_fraction, rune::Vec2::ZERO);
        assert_eq!(transition.insertion.scale, 1.0, "no geometry change");
    }

    #[test]
    fn tabs_panel_transition_is_none_under_reduced_motion() {
        assert_eq!(panel_transition(true), Transition::none());
        assert_eq!(panel_transition(true).springs, SpringPair::NONE);
        assert_eq!(
            panel_transition(true).insertion,
            panel_transition(true).removal,
            "no directional bias without motion"
        );
    }

    #[test]
    fn tabs_enter_animates_only_under_normal_motion() {
        use rune::{Env, Runtime};
        for reduced in [false, true] {
            let host = Host {
                items: vec![TabPresentation::new("one", "Local · db › a", true)],
                active: "one".into(),
                add_ok: true,
                ..Host::default()
            };
            let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
            runtime.set_system_reduced_motion(reduced);
            runtime.frame(0.0);
            runtime.update(|host, _| {
                host.items
                    .push(TabPresentation::new("two", "Local · db › b", true));
            });
            runtime.frame(0.016);
            let tab = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("context-tab-two"))
                .expect("new tab is mounted");
            assert_eq!(tab.moving, !reduced, "reduced motion lands the tab whole");
            assert_eq!(tab.opacity, 1.0, "reveal is a mask, not a fade");
            assert!(!tab.exiting);
        }
    }
}
