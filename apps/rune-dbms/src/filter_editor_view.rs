//! Rune view for the reusable multi-row table filter editor.
//! The host owns retained [`FilterEditorModel`] state and schedules effects.

use super::filter_editor::{
    available_operators, FilterEditorEffect, FilterEditorModel, FilterOperator,
};
use crate::theme;
use my_dbms_ffi::TableColumnRecord;
use rune::{
    col, el, icon, row, spacer, text, Cx, El, Key, KeyEvent, LoopSpec, ScrollSpec, TextStyle, Tx,
};
use rune_kit::{
    popover::anchored, scrim, scroll_bar, Button, ButtonVariant, Checkbox, ControlSize, IconButton,
    IconButtonVariant, Keybind, Kit, Placement, Select, SelectAppearance, TextInput,
};
use std::rc::Rc;

/// The column picker never gets narrower than this, nor than its longest option.
const COLUMN_SELECT_MIN_WIDTH: f32 = 150.0;
/// Option inset, gap, indicator and popup padding around a column name, plus slack.
const COLUMN_SELECT_CHROME: f32 = 54.0;
/// The picker list's tallest: its 4-point padding, six 30-point rows and most of a seventh.
const COLUMN_LIST_MAX_HEIGHT: f32 = 4.0 + 6.0 * 30.0 + 22.0;
/// Floor for a filter value field so long IDs and JSON snippets stay readable.
const FILTER_VALUE_MIN_WIDTH: f32 = 320.0;

fn column_select_width(columns: &[TableColumnRecord], label: TextStyle) -> f32 {
    columns
        .iter()
        .map(|c| rune::text::measure(&c.name, &[], label, None).0 + COLUMN_SELECT_CHROME)
        .fold(COLUMN_SELECT_MIN_WIDTH, f32::max)
}

/// Apply, Enter, Remove, and Cmd+R share one path. A valid draft is promoted
/// and an emptied applied value clears the filter; an invalid draft keeps the
/// last applied filters and its validation message on screen. Every branch
/// dispatches an effect, so a half-typed draft can never suppress a refresh.
pub fn apply_filter_draft<H: FilterEditorHost>(h: &mut H) {
    let cols = h.filter_columns();
    let every_enabled_value_cleared = h.has_applied_filters()
        && h.filter_editor()
            .rows
            .iter()
            .filter(|row| row.enabled)
            .all(|row| row.operator.requires_value() && row.displayed_value().trim().is_empty());
    if every_enabled_value_cleared {
        h.filter_editor_mut().mark_applied(Vec::new());
        h.filter_editor_effect(FilterEditorEffect::Apply(Vec::new()));
        return;
    }
    let prepared = {
        let m = h.filter_editor();
        m.prepare(&cols, |col, val| h.convert_filter_value(col, val))
    };
    match prepared {
        Ok(filters) => {
            h.filter_editor_mut().mark_applied(filters.clone());
            h.filter_editor_effect(FilterEditorEffect::Apply(filters));
        }
        Err(error) => {
            h.filter_editor_mut().validation = Some(error);
            h.filter_editor_effect(FilterEditorEffect::Refresh);
        }
    }
}

/// Swift's `RefreshProgressStrip`: a 2px full-width indeterminate bar that
/// slides left/right under the filter section. The loop is renderer-owned, so
/// no per-frame Rust state or timer is added. Reduce Motion keeps the same
/// footprint with a static subtle segment and no animation loop.
pub(crate) fn filter_loading_bar(kit: &Kit, reduced_motion: bool) -> El {
    let segment = el()
        .key("filter-loading-segment")
        .h_full()
        .w_frac(0.22)
        .radius(2.0)
        .fill(kit.c.text_accent);
    let segment = if reduced_motion {
        segment.opacity(0.55)
    } else {
        segment.looping(LoopSpec::slide(1.2, [-1.0, 0.0], [4.5, 0.0]))
    };
    let key = if reduced_motion {
        "filter-loading-progress-static"
    } else {
        "filter-loading-progress"
    };
    el().key(key)
        .role("progressbar")
        .label("Loading rows")
        .w_full()
        .h(2.0)
        .radius(2.0)
        .fill(kit.c.border_weak)
        .child(segment)
}

fn focus_value_field(row: &mut super::filter_editor::FilterRow) {
    let edit = &mut row.value_edit;
    edit.focused = true;
    edit.anchor = edit.text.len();
    edit.focus = edit.text.len();
}

fn close_column_picker<H: FilterEditorHost>(h: &mut H, id: u64) {
    if let Some(r) = h.filter_editor_mut().row_mut(id) {
        r.column_open = false;
    }
    h.filter_column_select_open_changed(false);
}

fn choose_column<H: FilterEditorHost>(h: &mut H, id: u64, value: &str) {
    let cols = h.filter_columns();
    h.filter_editor_mut()
        .set_column(id, value.to_owned(), &cols);
    h.filter_column_changed(value);
    if let Some(r) = h.filter_editor_mut().row_mut(id) {
        r.column_open = false;
        r.column_typed.clear();
        if r.operator.requires_value() {
            focus_value_field(r);
        }
    }
    h.filter_column_select_open_changed(false);
}

/// The column picker's wide popup: each column at its natural width inside a
/// sideways viewport capped to the window, so a very long name scrolls rather
/// than truncating. It is modal and anchored to the trigger, so arrows, Enter,
/// Escape and focus return behave as they did inside the Select's own listbox.
fn column_picker_popup<H: FilterEditorHost>(
    id: u64,
    columns: &[TableColumnRecord],
    current: &str,
    list_width: f32,
    max_width: f32,
    kit: &Kit,
    overlays: &mut Vec<El>,
) {
    let anchor = format!("filter-column-{id}-trigger");
    overlays.push(scrim(
        format!("filter-column-{id}-scrim"),
        move |h: &mut H| close_column_picker(h, id),
    ));
    let mut items = col().key("rows").padding(4.0).items_stretch();
    for (index, column) in columns.iter().enumerate() {
        let name = column.name.clone();
        let selected = current == name.as_str();
        let chosen = name.clone();
        items = items.child(
            row()
                .key(format!("option{index}"))
                .role("option")
                .focusable(true)
                .focus_selected(selected)
                .label(name.clone())
                .position_in_set(index + 1, columns.len())
                .h(28.0)
                .pl(12.0)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(4.0)
                .mt(if index == 0 { 0.0 } else { 2.0 })
                .focus_highlight(kit.c.hover)
                .on_press(move |h: &mut H| choose_column(h, id, &chosen))
                .child(
                    text(name)
                        .key("label")
                        .font(kit.ty.ui_compact)
                        .color(kit.c.text_base)
                        .grow(1.0)
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    el().key("indicator")
                        .size(16.0, 16.0)
                        .center()
                        .a11y_hidden()
                        .child(
                            icon(kit.glyph.check_small, 14.0)
                                .color(kit.c.icon_base)
                                .opacity(if selected { 1.0 } else { 0.0 }),
                        ),
                ),
        );
    }
    let mut content = col()
        .key(format!("filter-column-{id}-content"))
        .label("Column")
        .focus_return(anchor.clone())
        .w(max_width)
        .radius(6.0)
        .fill(kit.c.layer_01)
        .child(
            col()
                .key("listbox")
                .role("listbox")
                .label("Column")
                .focus_group()
                .max_h(COLUMN_LIST_MAX_HEIGHT)
                .min_h(0.0)
                .shrink()
                .child(
                    scroll_bar(
                        kit,
                        &format!("filter-column-{id}-scroll-area"),
                        "scroll",
                        col()
                            .key("scroll")
                            .w_full()
                            .shrink()
                            .min_h(0.0)
                            .scroll_xy()
                            .child(items.w(list_width)),
                    )
                    .w_full()
                    .shrink()
                    .min_h(0.0),
                ),
        );
    for shadow in kit.shadow_layers(&kit.elevation.floating) {
        content = content.box_shadow(shadow);
    }
    let content = content.modal(true, move |h: &mut H| close_column_picker(h, id));
    overlays.push(anchored(kit, content, &anchor, Placement::BottomEnd, 2.0));
}

fn open_operator<H: FilterEditorHost>(h: &mut H, id: u64, tx: &Tx) -> bool {
    let Some(row) = h
        .filter_editor_mut()
        .row_mut(id)
        .filter(|r| !r.column.is_empty())
    else {
        return false;
    };
    if !tx.key_repeat() {
        row.operator_open = true;
    }
    true
}

fn operator_focus_chord(event: &KeyEvent) -> bool {
    let mods = event.mods;
    event.key == Key::Tab && mods.ctrl && mods.shift && !mods.alt && !mods.cmd && !mods.logo
}

fn value_shortcut<H: FilterEditorHost>(
    h: &mut H,
    id: u64,
    second_value: bool,
    event: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let mods = event.mods;
    if event.key == Key::Escape && mods == Default::default() {
        // One contract for every text field: Escape first clears what the
        // field holds, then a second press releases focus to the grid. The
        // editor itself stays mounted.
        let filled = h.filter_editor().row(id).is_some_and(|row| {
            let edit = if second_value {
                &row.second_value_edit
            } else {
                &row.value_edit
            };
            !edit.text.is_empty()
        });
        if filled {
            if let Some(row) = h.filter_editor_mut().row_mut(id) {
                let edit = if second_value {
                    &mut row.second_value_edit
                } else {
                    &mut row.value_edit
                };
                edit.replace_text(String::new());
            }
            return true;
        }
        if let Some(row) = h.filter_editor_mut().row_mut(id) {
            let edit = if second_value {
                &mut row.second_value_edit
            } else {
                &mut row.value_edit
            };
            edit.focused = false;
        }
        tx.focus("browse-grid", false);
        return true;
    }
    // The global Command-Backspace "clear all filters" chord cannot win while a
    // filter value field owns focus: Rune's text editor consumes the key first
    // (delete to line start). Claim it here so the documented chord works from
    // inside the field, exactly as Command-R applies the draft there.
    if event.key == Key::Backspace && mods.cmd && !mods.shift && !mods.alt && !mods.ctrl {
        clear_applied_filters(h);
        return true;
    }
    if operator_focus_chord(event) {
        if !tx.key_repeat() {
            // Reuse Rune's focus traversal. "To" passes the "From" input first.
            let backwards = KeyEvent {
                key: Key::Tab,
                mods: rune::Mods {
                    shift: true,
                    ..Default::default()
                },
            };
            if second_value {
                tx.send_key(backwards.clone());
            }
            tx.send_key(backwards);
        }
        return true;
    }
    event.key == Key::Down
        && mods.alt
        && !mods.ctrl
        && !mods.shift
        && !mods.cmd
        && !mods.logo
        && open_operator(h, id, tx)
}

pub trait FilterEditorHost: 'static {
    fn filter_editor(&self) -> &FilterEditorModel;
    fn filter_editor_mut(&mut self) -> &mut FilterEditorModel;
    /// The installed table's column metadata, shared rather than cloned: the
    /// editor hands it to every row's key handlers on every frame.
    fn filter_columns(&self) -> Rc<[TableColumnRecord]>;
    /// Whether the full editor is mounted. The host owns this UI-only flag;
    /// the default keeps a plain host showing the editor as before.
    fn filter_editor_expanded(&self) -> bool {
        true
    }
    fn set_filter_editor_expanded(&mut self, _expanded: bool) {}
    /// Whether a filter is currently applied. Only an applied filter whose
    /// value was emptied means "clear"; a brand-new empty row reports the
    /// validation error instead.
    fn has_applied_filters(&self) -> bool {
        !self.filter_editor().applied.is_empty()
    }
    /// Called only at Apply/Clear/Refresh. Implementations enqueue work off-thread.
    fn filter_editor_effect(&mut self, effect: FilterEditorEffect);
    /// Mirrors the text field for older shell shortcuts while edits remain local.
    fn filter_value_changed(&mut self, _value: &str) {}
    fn filter_column_changed(&mut self, _value: &str) {}
    fn filter_column_select_open_changed(&mut self, _open: bool) {}
    /// Apply column-aware time conversion here; identity conversion is valid
    /// for ordinary columns and keeps this reusable component timezone-free.
    fn convert_filter_value(&self, column: &str, value: &str) -> String {
        let _ = column;
        value.to_owned()
    }
    /// Changes whenever [`Self::convert_filter_value`] could return something
    /// different for the same input, so the memoized draft probe invalidates.
    fn filter_conversion_revision(&self) -> u64 {
        0
    }
    /// Supply the Swift-style local-time/UTC note only when the host has
    /// authoritative datetime-column metadata and timezone context.
    fn filter_value_hint(&self, column: &str) -> Option<String> {
        let _ = column;
        None
    }
}

fn expand_editor<H: FilterEditorHost>(h: &mut H) {
    h.set_filter_editor_expanded(true);
    h.filter_editor_mut().focus_selected_row();
}

fn remove_applied_chip<H: FilterEditorHost>(h: &mut H, index: usize) {
    let columns = h.filter_columns();
    if h.filter_editor_mut()
        .remove_applied(index, &columns)
        .is_none()
    {
        return;
    }
    let remaining = h.filter_editor().applied.clone();
    h.filter_editor_effect(FilterEditorEffect::Apply(remaining));
}

pub(crate) fn clear_applied_filters<H: FilterEditorHost>(h: &mut H) {
    let columns = h.filter_columns();
    {
        let m = h.filter_editor_mut();
        m.applied.clear();
        m.reset_default(&columns);
    }
    h.filter_editor_effect(FilterEditorEffect::Clear);
}

/// The resting filter surface: one compact row with the editor opener, one
/// chip per applied filter, and a bulk clear. The full editor mounts only when
/// the host says it is expanded, so an unfiltered table keeps a 30 px band.
fn chip_bar<H: FilterEditorHost>(host: &H, kit: &Kit) -> El {
    let m = host.filter_editor();
    let count = m.applied.len();
    let mut bar = row()
        .w_full()
        .center_y()
        .gap(theme::size::gap_xs)
        .px(6.0)
        .child(
            Button::new("+ Filter")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Add or edit filters (/)")
                .on_press(|h: &mut H| expand_editor(h))
                .build(kit)
                .key("filter-add"),
        )
        .child(Keybind::new(&["/"]).build(kit).key("filter-add-keybind"));
    for chip in m.applied_chips() {
        let index = chip.index;
        bar = bar.child(
            row()
                .key(format!("filter-chip-{index}"))
                .center_y()
                .gap(2.0)
                .h(22.0)
                .radius(4.0)
                .px(4.0)
                .fill(theme::surface::raised(kit))
                .opacity(if chip.enabled { 1.0 } else { 0.5 })
                .child(
                    Button::new(chip.label)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Edit filters")
                        .on_press(|h: &mut H| expand_editor(h))
                        .build(kit)
                        .key(format!("filter-chip-label-{index}")),
                )
                .child(
                    IconButton::new(&rune_theme_opencode::icons::CLOSE)
                        .variant(IconButtonVariant::Ghost)
                        .label("Remove filter")
                        .help("Remove this filter")
                        .on_press(move |h: &mut H| remove_applied_chip(h, index))
                        .build(kit)
                        .key(format!("filter-chip-remove-{index}")),
                ),
        );
    }
    if count > 0 {
        bar = bar.child(
            Button::new("Clear all")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Remove every filter")
                .on_press(|h: &mut H| clear_applied_filters(h))
                .build(kit)
                .key("filter-clear-all"),
        );
    }
    col()
        .key("filter-chip-scroll")
        .w_full()
        .h(theme::size::filter_bar)
        .scroll_x()
        .scroll_edge_fade(12.0)
        .child(bar)
}

pub fn view<H: FilterEditorHost>(
    host: &H,
    cx: &mut Cx<H>,
    kit: &Kit,
    overlays: &mut Vec<El>,
) -> El {
    if !host.filter_editor_expanded() {
        return chip_bar(host, kit);
    }
    let m = host.filter_editor();
    let columns = host.filter_columns();
    let c = &kit.c;
    // Keep the compact checkbox legible on the filter surface without changing
    // the shared theme or other uses of the control.
    let mut checkbox_kit = kit.clone();
    checkbox_kit.c.border_weak = c.text_muted;
    checkbox_kit.c.std_border = c.text_accent;
    checkbox_kit.c.std_icon = c.text_accent;
    let all_enabled = !m.rows.is_empty() && m.rows.iter().all(|r| r.enabled);
    let enabled_count = m.rows.iter().filter(|r| r.enabled).count();
    let draft_matches_applied = m.draft_matches_applied(
        &columns,
        host.filter_conversion_revision(),
        |column, value| host.convert_filter_value(column, value),
    );
    let mut header = row()
        .w_full()
        .center_y()
        .gap(5.0)
        .child(text("Filters"))
        .child(text("All enabled rows use AND").color(c.text_muted))
        .child(spacer().grow(1.0));
    let any_enabled = m.rows.iter().any(|r| r.enabled);
    header = header.child(
        Checkbox::new(all_enabled)
            .label("Enable all filters")
            .hide_label()
            .indeterminate(any_enabled && !all_enabled)
            .disabled(m.rows.is_empty())
            .on_toggle(|h: &mut H| {
                let enabled = !h.filter_editor().rows.iter().all(|r| r.enabled);
                h.filter_editor_mut().set_all_enabled(enabled);
            })
            .build(&checkbox_kit)
            .key("filter-editor-toggle-all"),
    );
    header = header.child(
        Button::new("Add filter")
            .variant(ButtonVariant::Neutral)
            .help("Add another filter row")
            .disabled(!m.can_add_row())
            .on_press(|h: &mut H| {
                let cols = h.filter_columns();
                h.filter_editor_mut().add_row(&cols);
            })
            .build(kit)
            .key("filter-editor-add"),
    );
    header = header.child(
        Button::new("Clear filters")
            .variant(ButtonVariant::Neutral)
            .on_press(|h: &mut H| clear_applied_filters(h))
            .build(kit)
            .key("filter-editor-clear"),
    );
    header = header.child(
        Button::new(if draft_matches_applied {
            "Apply".to_owned()
        } else {
            format!("Apply ({enabled_count})")
        })
        .variant(ButtonVariant::Submit)
        .disabled(draft_matches_applied)
        .on_press(|h: &mut H| apply_filter_draft(h))
        .build(kit)
        .key("filter-editor-apply"),
    );

    let header = col()
        .w_full()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .key("filter-header-scroll")
        .child(header);
    // The host caps the editor at ~158pt in a compact window. Four 28pt rows
    // plus the header only fit with a tighter pitch; the viewport still scrolls
    // to rows beyond that.
    let mut content = col()
        .w_full()
        .min_h(0.0)
        .gap(4.0)
        .padding(6.0)
        .child(header);
    let columns_names = columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
    let column_width = column_select_width(&columns, kit.ty.ui_compact);
    let popup_max_width = cx
        .layout_size("filter-header-scroll")
        .map_or(250.0, |size| size[0]);
    for row_state in &m.rows {
        let id = row_state.id;
        let first_row = m.rows.first().is_some_and(|r| r.id == id);
        let current_column = (!row_state.column.is_empty()).then_some(row_state.column.as_str());
        let columns_for_column_keys = columns.clone();
        let column_select = Select::new(format!("filter-column-{id}"), &columns_names)
            .label("Column")
            .placeholder("Column")
            .appearance(SelectAppearance::Inline)
            .current(current_column)
            .open(row_state.column_open)
            .on_toggle(move |h: &mut H| {
                let open = h
                    .filter_editor_mut()
                    .row_mut(id)
                    .map(|r| {
                        r.column_open = !r.column_open;
                        r.column_open
                    })
                    .unwrap_or(false);
                h.filter_column_select_open_changed(open);
            })
            .trigger(kit)
            .on_key(move |h: &mut H, event, tx| {
                if h.filter_editor()
                    .rows
                    .iter()
                    .find(|r| r.id == id)
                    .is_some_and(|r| r.column_open)
                {
                    return false;
                }
                if operator_focus_chord(event) {
                    let needs_value = h
                        .filter_editor()
                        .rows
                        .iter()
                        .find(|r| r.id == id)
                        .is_some_and(|r| r.operator.requires_value());
                    if !tx.key_repeat() {
                        let forward = KeyEvent {
                            key: Key::Tab,
                            mods: Default::default(),
                        };
                        tx.send_key(forward.clone());
                        if needs_value {
                            tx.send_key(forward);
                        }
                    }
                    return true;
                }
                if event.mods != Default::default() {
                    return false;
                }
                match &event.key {
                    Key::Down => {
                        h.filter_editor_mut()
                            .cycle_column(id, true, &columns_for_column_keys)
                    }
                    Key::Up => {
                        h.filter_editor_mut()
                            .cycle_column(id, false, &columns_for_column_keys)
                    }
                    Key::Text(typed) => {
                        h.filter_editor_mut()
                            .type_column(id, typed, &columns_for_column_keys);
                        true
                    }
                    Key::Backspace => {
                        h.filter_editor_mut().backspace_column_typeahead(id);
                        true
                    }
                    Key::Escape => {
                        if let Some(r) = h.filter_editor_mut().row_mut(id) {
                            r.column_typed.clear();
                        }
                        false
                    }
                    Key::Enter => {
                        if !tx.key_repeat() {
                            if let Some(row) = h.filter_editor_mut().row_mut(id) {
                                row.column_open = true;
                            }
                            h.filter_column_select_open_changed(true);
                        }
                        true
                    }
                    _ => false,
                }
            });
        let column_select = row()
            .key(format!("filter-column-{id}-field"))
            .center_y()
            .radius(kit.radius.sm)
            .fill(kit.c.layer_02)
            .hover(kit.c.hover)
            .focus_within_ring(1.0, -1.0, kit.c.border_focus)
            .child(column_select);
        if row_state.column_open {
            column_picker_popup::<H>(
                id,
                &columns,
                &row_state.column,
                column_width,
                column_width.min(popup_max_width).max(160.0),
                kit,
                overlays,
            );
        }
        let operators = available_operators(columns.iter().find(|c| c.name == row_state.column));
        let op_labels = operators.iter().map(|op| op.label()).collect::<Vec<_>>();
        let columns_for_operator_keys = columns.clone();
        let operator_select = Select::new(format!("filter-operator-{id}"), &op_labels)
            .label("Operator")
            .placeholder("Operator")
            .appearance(SelectAppearance::Inline)
            .current(Some(row_state.operator.label()))
            .open(row_state.operator_open)
            .disabled(row_state.column.is_empty())
            .on_toggle(move |h: &mut H| {
                if let Some(r) = h.filter_editor_mut().row_mut(id) {
                    r.operator_open = !r.operator_open
                }
            })
            .on_close(move |h: &mut H| {
                if let Some(r) = h.filter_editor_mut().row_mut(id) {
                    r.operator_open = false
                }
            })
            .on_choose(move |h: &mut H, value: &str, _| {
                if let Some(op) = operators.iter().copied().find(|op| op.label() == value) {
                    h.filter_editor_mut().set_operator(id, op);
                }
                if let Some(r) = h.filter_editor_mut().row_mut(id) {
                    r.operator_open = false;
                    r.operator_typed.clear();
                }
            })
            .build(kit, overlays)
            .help("Change operator · type to match, ↑↓ to cycle")
            // Return opens the focused picker and makes it a regular Tab stop.
            .on_key(move |h: &mut H, event, tx| {
                if h.filter_editor()
                    .rows
                    .iter()
                    .find(|r| r.id == id)
                    .is_some_and(|r| r.operator_open)
                {
                    return false;
                }
                if operator_focus_chord(event) {
                    if !tx.key_repeat() {
                        tx.send_key(KeyEvent {
                            key: Key::Tab,
                            mods: rune::Mods {
                                shift: true,
                                ..Default::default()
                            },
                        });
                    }
                    return true;
                }
                if event.mods != Default::default() {
                    return false;
                }
                match &event.key {
                    Key::Down => {
                        h.filter_editor_mut()
                            .cycle_operator(id, true, &columns_for_operator_keys)
                    }
                    Key::Up => {
                        h.filter_editor_mut()
                            .cycle_operator(id, false, &columns_for_operator_keys)
                    }
                    Key::Text(typed) => {
                        h.filter_editor_mut()
                            .type_operator(id, typed, &columns_for_operator_keys);
                        true
                    }
                    Key::Backspace => {
                        h.filter_editor_mut().backspace_operator_typeahead(id);
                        true
                    }
                    Key::Escape => {
                        if let Some(r) = h.filter_editor_mut().row_mut(id) {
                            r.operator_typed.clear();
                        }
                        false
                    }
                    Key::Enter => open_operator(h, id, tx),
                    _ => false,
                }
            });
        // The fields read as pickers, not as two more text inputs: a filled box
        // with the chevron beside the value, sized to its content.
        let operator_select = row()
            .key(format!("filter-operator-{id}-field"))
            .center_y()
            .radius(kit.radius.sm)
            .fill(kit.c.layer_02)
            .hover(kit.c.hover)
            .focus_within_ring(1.0, -1.0, kit.c.border_focus)
            .child(operator_select);

        let column_select = if first_row {
            rune::el().key("filter-column-trigger").child(column_select)
        } else {
            column_select
        };
        let mut line = row()
            .w_full()
            .center_y()
            .gap(5.0)
            .child(
                Checkbox::new(row_state.enabled)
                    .label("Filter enabled")
                    .hide_label()
                    .on_toggle(move |h: &mut H| {
                        let enabled = h
                            .filter_editor()
                            .rows
                            .iter()
                            .find(|r| r.id == id)
                            .is_some_and(|r| !r.enabled);
                        h.filter_editor_mut().set_enabled(id, enabled);
                    })
                    .build(&checkbox_kit)
                    .size(24.0, 24.0)
                    .key(format!("filter-enabled-{id}")),
            )
            .child(column_select)
            .child(operator_select);
        if row_state.operator.requires_value() {
            let edit = TextInput::new(&row_state.value_edit)
                .label(
                    if matches!(
                        row_state.operator,
                        FilterOperator::InList | FilterOperator::NotInList
                    ) {
                        "Values, comma-separated"
                    } else if row_state.operator.requires_second_value() {
                        "From"
                    } else {
                        "Value"
                    },
                )
                .placeholder(
                    if matches!(
                        row_state.operator,
                        FilterOperator::InList | FilterOperator::NotInList
                    ) {
                        "Values, comma-separated"
                    } else if row_state.operator.requires_second_value() {
                        "From"
                    } else {
                        "Value"
                    },
                )
                .width(None)
                .on_edit(move |h: &mut H| {
                    &mut h
                        .filter_editor_mut()
                        .row_mut(id)
                        .expect("filter row retained")
                        .value_edit
                })
                .on_change(move |h: &mut H, _| {
                    let value = h
                        .filter_editor_mut()
                        .row_mut(id)
                        .map(|r| r.cap_value_edit(false))
                        .unwrap_or_default();
                    h.filter_editor_mut().edit_value(id, false, value.clone());
                    h.filter_value_changed(&value);
                })
                .on_key(move |h: &mut H, event, tx| value_shortcut(h, id, false, event, tx))
                .on_submit(move |h: &mut H, _| apply_filter_draft(h))
                .build(kit)
                .grow(1.0)
                .min_w(FILTER_VALUE_MIN_WIDTH)
                .key(format!("filter-value-{id}"));
            line = if first_row {
                line.child(
                    rune::el()
                        .key("filter-value")
                        .grow(1.0)
                        .min_w(FILTER_VALUE_MIN_WIDTH)
                        .child(edit),
                )
            } else {
                line.child(edit)
            };
            if row_state.operator.requires_second_value() {
                let second = TextInput::new(&row_state.second_value_edit)
                    .label("To")
                    .placeholder("To")
                    .width(None)
                    .on_edit(move |h: &mut H| {
                        &mut h
                            .filter_editor_mut()
                            .row_mut(id)
                            .expect("filter row retained")
                            .second_value_edit
                    })
                    .on_change(move |h: &mut H, _| {
                        let value = h
                            .filter_editor_mut()
                            .row_mut(id)
                            .map(|r| r.cap_value_edit(true))
                            .unwrap_or_default();
                        h.filter_editor_mut().edit_value(id, true, value.clone());
                        h.filter_value_changed(&value);
                    })
                    .on_key(move |h: &mut H, event, tx| value_shortcut(h, id, true, event, tx))
                    .on_submit(move |h: &mut H, _| apply_filter_draft(h))
                    .build(kit)
                    .grow(1.0)
                    .min_w(FILTER_VALUE_MIN_WIDTH)
                    .key(format!("filter-second-value-{id}"));
                line = line.child(second);
            }
        }
        line = line.child(
            IconButton::new(&rune_theme_opencode::icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .label("Remove filter row")
                .help("Remove this filter row")
                .on_press(move |h: &mut H| {
                    let cols = h.filter_columns();
                    h.filter_editor_mut().remove_row(id, &cols);
                    apply_filter_draft(h);
                })
                .build(kit)
                .key(format!("filter-remove-{id}")),
        );
        let line = col()
            .w_full()
            .scroll_x()
            .scroll_edge_fade(12.0)
            .key(format!("filter-row-scroll-{id}"))
            .child(line.key(format!("filter-row-{id}")));
        let mut row_content = col().w_full().child(line);
        if row_state.operator.requires_value() && !row_state.displayed_value().is_empty() {
            if let Some(hint) = host.filter_value_hint(&row_state.column) {
                row_content =
                    row_content.child(text(hint).font(kit.ty.ui_compact).color(c.text_muted));
            }
        }
        content = content.child(row_content);
    }
    if let Some(error) = m.validation {
        content = content.child(text(error.message()).color(c.danger.fg));
    }
    content.scroll_edge_fade(12.0).scroll(ScrollSpec {
        stick_bottom: false,
    })
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use my_dbms_ffi::TableFilterOperator;
    use rune::tooling::{headless, Args};
    use rune::{App, AppSpec, Env, Key, KeyEvent, Runtime};

    struct Host {
        model: FilterEditorModel,
        columns: Vec<TableColumnRecord>,
        effects: Vec<FilterEditorEffect>,
        expanded: bool,
    }
    impl Default for Host {
        fn default() -> Self {
            // Existing editor fixtures start expanded; the collapsed-bar tests
            // opt out explicitly.
            Self {
                model: FilterEditorModel::default(),
                columns: Vec::new(),
                effects: Vec::new(),
                expanded: true,
            }
        }
    }
    impl FilterEditorHost for Host {
        fn filter_editor(&self) -> &FilterEditorModel {
            &self.model
        }
        fn filter_editor_mut(&mut self) -> &mut FilterEditorModel {
            &mut self.model
        }
        fn filter_columns(&self) -> Rc<[TableColumnRecord]> {
            Rc::from(self.columns.clone())
        }
        fn filter_editor_expanded(&self) -> bool {
            self.expanded
        }
        fn set_filter_editor_expanded(&mut self, expanded: bool) {
            self.expanded = expanded;
        }
        fn filter_editor_effect(&mut self, e: FilterEditorEffect) {
            self.effects.push(e)
        }
    }
    fn runtime_view(h: &Host, cx: &mut Cx<Host>) -> El {
        let kit = crate::settings_view::appearance::kit_with_accent(
            &crate::settings_view::appearance::base_kit_for_cx(cx),
            None,
        );
        let mut overlays = Vec::new();
        let mut root = col().child(view(h, cx, &kit, &mut overlays));
        for overlay in overlays {
            root = root.child(overlay);
        }
        root
    }
    fn synthetic_host() -> Host {
        let mut h = Host::default();
        h.columns = vec![
            TableColumnRecord {
                name: "id".into(),
                data_type: "int".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "email".into(),
                data_type: "varchar(255)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "created_at".into(),
                data_type: "datetime".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "amount".into(),
                data_type: "decimal(8,2)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        h.model
            .rows
            .push(super::super::filter_editor::FilterRow::new(
                "amount".into(),
                FilterOperator::Between,
                true,
                "10".into(),
                "20".into(),
            ));
        h.model
            .rows
            .push(super::super::filter_editor::FilterRow::new(
                "email".into(),
                FilterOperator::Equal,
                false,
                "example".into(),
                "".into(),
            ));
        h.model.selected_row = h.model.rows.first().map(|r| r.id);
        h
    }

    #[test]
    fn shared_filter_apply_path_promotes_valid_refreshes_invalid_and_clears_emptied_values() {
        let mut host = synthetic_host();
        host.model.applied = vec![my_dbms_ffi::TableFilterInput {
            column: "email".into(),
            operator: TableFilterOperator::Equal,
            value: Some("kept@example.com".into()),
            second_value: None,
        }];

        apply_filter_draft(&mut host);
        assert_eq!(host.model.applied.len(), 1);
        assert_eq!(host.model.applied[0].column, "amount");
        assert!(host.model.validation.is_none());
        assert!(
            matches!(&host.effects[..], [FilterEditorEffect::Apply(v)] if v == &host.model.applied),
            "a valid draft is promoted and fetched: {:?}",
            host.effects
        );
        let promoted = host.model.applied.clone();

        host.effects.clear();
        host.model.rows[0].second_value = String::new();
        apply_filter_draft(&mut host);
        assert_eq!(
            host.model.applied, promoted,
            "an invalid draft never changes the applied filters"
        );
        assert!(host.model.validation.is_some());
        assert!(
            matches!(&host.effects[..], [FilterEditorEffect::Refresh]),
            "an invalid draft still requests a refresh: {:?}",
            host.effects
        );

        host.effects.clear();
        host.model.rows[0].value = String::new();
        apply_filter_draft(&mut host);
        assert!(host.model.applied.is_empty());
        assert!(host.model.validation.is_none());
        assert!(
            matches!(&host.effects[..], [FilterEditorEffect::Apply(v)] if v.is_empty()),
            "emptying an applied value clears the filter and fetches: {:?}",
            host.effects
        );
    }

    fn headless_view(h: &Host, cx: &mut Cx<Host>) -> El {
        runtime_view(h, cx)
    }
    fn click(rt: &mut Runtime<Host>, key: &str) {
        let r = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .expect(key)
            .rect;
        let p = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_down(p.0, p.1);
        rt.pointer_up(p.0, p.1);
        rt.frame(1.0 / 60.0);
    }
    #[test]
    fn row_checkbox_pointer_keyboard_and_check_all_preserve_state() {
        let host = synthetic_host();
        let first = host.model.rows[0].id;
        let second = host.model.rows[1].id;
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        fn node<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
            if value["key"] == key {
                return Some(value);
            }
            value["children"]
                .as_array()?
                .iter()
                .find_map(|child| node(child, key))
        }
        let tree = rt.accessibility_json();
        for (id, state) in [(first, "checked"), (second, "unchecked")] {
            let key = format!("filter-enabled-{id}");
            let checkbox = node(&tree, &key).expect("accessible checkbox");
            assert_eq!(checkbox["role"], "check-box");
            assert_eq!(checkbox["name"], "Filter enabled");
            assert!(checkbox["states"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == state));
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(&key))
                .unwrap()
                .rect;
            assert!(rect[2] >= 24.0 && rect[3] >= 24.0, "{rect:?}");
        }
        click(&mut rt, &format!("filter-enabled-{first}"));
        assert!(!rt.state.model.rows[0].enabled);
        click(&mut rt, &format!("filter-enabled-{second}"));
        assert!(rt.state.model.rows[1].enabled);
        rt.key(KeyEvent {
            key: Key::Text(" ".into()),
            mods: Default::default(),
        });
        rt.frame(0.0);
        assert!(
            !rt.state.model.rows[1].enabled,
            "Space toggles focused checkbox"
        );
        click(&mut rt, "filter-editor-toggle-all");
        assert!(rt.state.model.rows.iter().all(|row| row.enabled));
        click(&mut rt, "filter-editor-toggle-all");
        assert!(rt.state.model.rows.iter().all(|row| !row.enabled));
        assert!(rt.state.effects.is_empty());
    }

    #[test]
    fn collapsed_bar_expands_and_stays_open_after_apply() {
        let mut host = synthetic_host();
        host.expanded = false;
        host.model.rows.truncate(1);
        host.model.applied.clear();
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let has = |rt: &Runtime<Host>, key: &str| {
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
        };
        assert!(has(&rt, "filter-add"), "the resting bar shows + Filter");
        assert!(
            !has(&rt, "filter-editor-apply"),
            "the full editor is not mounted while collapsed"
        );

        click(&mut rt, "filter-add");
        assert!(rt.state.expanded, "+ Filter expands the editor");
        assert!(has(&rt, "filter-editor-apply"));

        click(&mut rt, "filter-editor-apply");
        assert!(
            rt.state.expanded,
            "Apply keeps the editor mounted instead of collapsing it"
        );
        assert!(
            matches!(rt.state.effects.last(), Some(FilterEditorEffect::Apply(v)) if v.len() == 1)
        );
    }

    #[test]
    fn chip_remove_drops_that_filter_and_refetches_the_rest() {
        let mut host = synthetic_host();
        host.expanded = false;
        let filters = vec![
            my_dbms_ffi::TableFilterInput {
                column: "amount".into(),
                operator: my_dbms_ffi::TableFilterOperator::Between,
                value: Some("10".into()),
                second_value: Some("20".into()),
            },
            my_dbms_ffi::TableFilterInput {
                column: "email".into(),
                operator: my_dbms_ffi::TableFilterOperator::Equal,
                value: Some("example".into()),
                second_value: None,
            },
        ];
        host.model.install_applied(&host.columns, &filters);
        host.model.rows[1].enabled = false;
        let mut rt = Runtime::new(host, runtime_view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let opacity = |rt: &Runtime<Host>, key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("{key}"))
                .opacity
        };
        assert!(
            opacity(&rt, "filter-chip-1") < opacity(&rt, "filter-chip-0"),
            "a disabled filter's chip is dimmed"
        );

        click(&mut rt, "filter-chip-remove-0");
        assert_eq!(rt.state.model.applied.len(), 1);
        assert_eq!(rt.state.model.applied[0].column, "email");
        assert!(
            matches!(rt.state.effects.last(), Some(FilterEditorEffect::Apply(v)) if v.len() == 1 && v[0].column == "email")
        );
        assert!(
            !rt.state.expanded,
            "removing a chip keeps the bar collapsed"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("filter-chip-0") && !e.exiting),
            "the remaining chip is renumbered from zero"
        );
    }

    #[test]
    fn apply_label_counts_enabled_rows_and_a_clean_draft_is_inert() {
        let mut host = synthetic_host();
        host.model.rows.truncate(1);
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let apply_label = |rt: &Runtime<Host>| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("filter-editor-apply"))
                .expect("apply button")
                .label
        };
        assert_eq!(apply_label(&rt).as_deref(), Some("Apply (1)"));
        click(&mut rt, "filter-editor-apply");
        assert_eq!(rt.state.effects.len(), 1);
        assert!(rt.state.expanded, "Apply keeps the editor mounted");
        assert_eq!(
            apply_label(&rt).as_deref(),
            Some("Apply"),
            "a draft that matches the applied filters is not counted"
        );
        click(&mut rt, "filter-editor-apply");
        assert_eq!(
            rt.state.effects.len(),
            1,
            "the disabled Apply does not dispatch again"
        );
    }

    #[test]
    fn column_select_shows_the_longest_column_name_uncut() {
        let mut host = synthetic_host();
        host.columns.push(TableColumnRecord {
            name: "internal_recruiter_placement_owner_email".into(),
            data_type: "varchar(255)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        let id = host.model.rows[0].id;
        let long_name = "internal_recruiter_placement_owner_email".to_owned();
        host.columns.push(TableColumnRecord {
            name: long_name.clone(),
            data_type: "varchar(255)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        let columns = host.columns.clone();
        host.model.set_column(id, long_name, &columns);
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let kit = crate::settings_view::appearance::kit_with_accent(
            &rune_theme_opencode::kit(true),
            None,
        );
        let widest = rt
            .state
            .columns
            .iter()
            .map(|c| rune::text::measure(&c.name, &[], kit.ty.ui_compact, None).0)
            .fold(0.0, f32::max);
        let value = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.key.as_deref() == Some("value")
                    && e.path.contains(&format!("filter-column-{id}-trigger"))
            })
            .expect("column select label");
        assert!(
            value.rect[2] >= widest - 0.5,
            "the widest column name is cut: {} < {widest}",
            value.rect[2]
        );
    }

    #[test]
    fn each_filter_row_sizes_its_column_picker_to_its_own_label() {
        let host = synthetic_host();
        let targets = host
            .model
            .rows
            .iter()
            .map(|r| (r.id, r.column.clone()))
            .collect::<Vec<_>>();
        assert!(targets.len() >= 2, "fixture needs multiple rows");
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let kit = crate::settings_view::appearance::kit_with_accent(
            &rune_theme_opencode::kit(true),
            None,
        );
        for (id, column) in targets {
            let expected = rune::text::measure(&column, &[], kit.ty.ui_compact, None).0;
            let value = rt
                .elements()
                .into_iter()
                .find(|e| {
                    e.key.as_deref() == Some("value")
                        && e.path.contains(&format!("filter-column-{id}-trigger"))
                })
                .unwrap_or_else(|| panic!("column select for row {id}"));
            assert!(
                value.rect[2] >= expected - 0.5,
                "row {id} cuts {column:?}: {} < {expected}",
                value.rect[2]
            );
        }
    }

    #[test]
    fn long_column_option_fits_popup_at_both_window_sizes() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut host = synthetic_host();
            let name = "widest_recruiter_placement_owner_email_address_identifier_column";
            host.columns.push(TableColumnRecord {
                name: name.into(),
                data_type: "varchar(255)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            });
            let id = host.model.rows[0].id;
            let mut rt = Runtime::new(host, runtime_view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            click(&mut rt, &format!("filter-column-{id}-trigger"));
            let option = rt
                .elements()
                .into_iter()
                .find(|e| e.label.as_deref() == Some(name))
                .expect("long option");
            let kit = crate::settings_view::appearance::kit_with_accent(
                &rune_theme_opencode::kit(true),
                None,
            );
            let measured = rune::text::measure(name, &[], kit.ty.ui_compact, None).0;
            assert!(
                option.rect[2] >= measured + 42.0,
                "option {:?}, label width {measured}",
                option.rect
            );
            assert!(
                option.rect[0] >= 0.0 && option.rect[0] + option.rect[2] <= size.0 + 1.0,
                "option outside viewport: {:?}",
                option.rect
            );
        }
    }

    #[test]
    fn oversized_column_popup_scrolls_horizontally() {
        let mut host = synthetic_host();
        let name = "widest_recruiter_placement_owner_email_address_identifier_column";
        host.columns.push(TableColumnRecord {
            name: name.into(),
            data_type: "varchar".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        let id = host.model.rows[0].id;
        let mut rt = Runtime::new(host, runtime_view, (293.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        click(&mut rt, &format!("filter-column-{id}-trigger"));
        let option = |rt: &Runtime<Host>| {
            rt.elements()
                .into_iter()
                .find(|e| e.label.as_deref() == Some(name))
                .expect("long option")
                .rect
        };
        let before = option(&rt);
        rt.wheel_xy(145.0, before[1] + before[3] / 2.0, -500.0, 0.0);
        rt.frame(0.1);
        let after = option(&rt);
        assert!(
            after[0] < before[0],
            "popup must scroll: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn choosing_a_column_focuses_the_value_and_enter_applies() {
        let mut host = synthetic_host();
        host.model.rows.truncate(1);
        host.model.rows[0].column = String::new();
        host.model.rows[0].value_edit = rune::TextEdit::new("");
        let id = host.model.rows[0].id;
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(!rt.state.model.rows[0].value_edit.focused);
        click(&mut rt, &format!("filter-column-{id}-trigger"));
        let option = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.key.as_deref().is_some_and(|k| k.starts_with("option"))
                    && e.label.as_deref() == Some("email")
            })
            .expect("email option")
            .rect;
        let p = (option[0] + option[2] / 2.0, option[1] + option[3] / 2.0);
        rt.pointer_down(p.0, p.1);
        rt.pointer_up(p.0, p.1);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.model.rows[0].column, "email");
        assert!(
            rt.state.model.rows[0].value_edit.focused,
            "the value field takes focus after choosing a column"
        );
        rt.frame(1.0 / 60.0);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.path.contains(&format!("filter-value-{id}/"))),
            "the value field holds keyboard focus"
        );
        rt.key(KeyEvent {
            key: Key::Text("example".into()),
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.model.rows[0].value_edit.text, "example");
        assert!(rt.state.effects.is_empty(), "typing does not apply");
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(
            matches!(
                rt.state.effects.as_slice(),
                [FilterEditorEffect::Apply(v)]
                    if v.len() == 1
                        && v[0].column == "email"
                        && v[0].value.as_deref() == Some("example")
            ),
            "{:?}",
            rt.state.effects
        );
    }

    #[test]
    fn runtime_filter_value_operator_shortcuts_and_mouse_choice_follow_row_order() {
        let mut host = synthetic_host();
        host.model.rows.truncate(1);
        let id = host.model.rows[0].id;
        let mut rt = Runtime::new(host, runtime_view, (1200.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let operator = format!("filter-operator-{id}-trigger");
        let value = format!("filter-value-{id}");
        let second = format!("filter-second-value-{id}");
        let press = |rt: &mut Runtime<Host>, key, mods| {
            rt.key(KeyEvent { key, mods });
            rt.frame(1.0 / 60.0);
        };
        let focused_in = |rt: &Runtime<Host>, key: &str| {
            rt.elements()
                .iter()
                .any(|e| e.focused && e.path.split('/').any(|part| part == key))
        };
        let backwards = rune::Mods {
            shift: true,
            ..Default::default()
        };

        click(&mut rt, &value);
        assert!(focused_in(&rt, &value));
        press(&mut rt, Key::Tab, backwards);
        assert!(focused_in(&rt, &operator));
        press(&mut rt, Key::Tab, backwards);
        assert!(focused_in(&rt, &format!("filter-column-{id}-trigger")));
        press(&mut rt, Key::Tab, Default::default());
        assert!(focused_in(&rt, &operator));
        press(&mut rt, Key::Enter, Default::default());
        assert!(focused_in(&rt, "listbox"));
        press(&mut rt, Key::Escape, Default::default());
        assert!(focused_in(&rt, &operator));
        press(&mut rt, Key::Tab, Default::default());
        assert!(focused_in(&rt, &value));

        let control_backwards = rune::Mods {
            ctrl: true,
            ..backwards
        };
        press(&mut rt, Key::Tab, control_backwards);
        rt.frame(1.0 / 60.0);
        assert!(focused_in(&rt, &operator));
        click(&mut rt, &second);
        press(&mut rt, Key::Tab, control_backwards);
        rt.frame(1.0 / 60.0);
        assert!(focused_in(&rt, &operator));
        click(&mut rt, &second);
        assert!(focused_in(&rt, &second));
        press(
            &mut rt,
            Key::Down,
            rune::Mods {
                alt: true,
                ..Default::default()
            },
        );
        assert!(focused_in(&rt, "listbox"));
        // Rune's first arrow reveals the focused option after pointer input.
        press(&mut rt, Key::Up, Default::default());
        press(&mut rt, Key::Up, Default::default());
        press(&mut rt, Key::Enter, Default::default());
        assert_eq!(rt.state.model.rows[0].operator, FilterOperator::LessOrEqual);
        assert!(focused_in(&rt, &operator));

        click(&mut rt, &operator);
        press(&mut rt, Key::Home, Default::default());
        click(&mut rt, "option0");
        assert_eq!(rt.state.model.rows[0].operator, FilterOperator::Equal);
        assert!(focused_in(&rt, &operator));
        press(&mut rt, Key::Tab, Default::default());
        assert!(focused_in(&rt, &value));
        assert!(rt.state.effects.is_empty());
    }

    #[test]
    fn pickers_match_typed_prefixes_and_cycle_with_arrows() {
        let mut host = synthetic_host();
        host.expanded = true;
        let id = host.model.rows[1].id;
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let value = format!("filter-value-{id}");
        let operator = format!("filter-operator-{id}-trigger");
        let column = format!("filter-column-{id}-trigger");
        let focused_in = |rt: &Runtime<Host>, key: &str| {
            rt.elements()
                .iter()
                .any(|e| e.focused && e.path.split('/').any(|part| part == key))
        };
        let backwards = rune::Mods {
            shift: true,
            ..Default::default()
        };
        let press = |rt: &mut Runtime<Host>, key, mods| {
            rt.key(KeyEvent { key, mods });
            rt.frame(1.0 / 60.0);
        };
        let type_text = |rt: &mut Runtime<Host>, text: &str| {
            for ch in text.chars() {
                rt.key(KeyEvent {
                    key: Key::Text(ch.to_string()),
                    mods: Default::default(),
                });
                rt.frame(0.0);
            }
        };

        click(&mut rt, &value);
        press(&mut rt, Key::Tab, backwards);
        assert!(focused_in(&rt, &operator));
        type_text(&mut rt, "sta");
        assert_eq!(rt.state.model.rows[1].operator, FilterOperator::StartsWith);
        assert_eq!(rt.state.model.rows[1].operator_typed, "sta");

        rt.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        rt.frame(0.0);
        assert_ne!(rt.state.model.rows[1].operator, FilterOperator::StartsWith);
        assert!(
            rt.state.model.rows[1].operator_typed.is_empty(),
            "an arrow starts a fresh type-ahead"
        );

        press(&mut rt, Key::Tab, backwards);
        assert!(focused_in(&rt, &column));
        type_text(&mut rt, "c");
        assert_eq!(rt.state.model.rows[1].column, "created_at");
        rt.key(KeyEvent {
            key: Key::Up,
            mods: Default::default(),
        });
        rt.frame(0.0);
        assert_ne!(rt.state.model.rows[1].column, "created_at");
        assert!(rt.state.model.rows[1].column_typed.is_empty());
    }

    #[test]
    fn runtime_second_value_operator_and_apply_keep_draft_apart_from_keystrokes() {
        let mut host = Host::default();
        host.columns = vec![TableColumnRecord {
            name: "amount".into(),
            data_type: "decimal(8,2)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }];
        host.model
            .rows
            .push(super::super::filter_editor::FilterRow::new(
                "amount".into(),
                FilterOperator::Equal,
                true,
                "".into(),
                "".into(),
            ));
        let id = host.model.rows[0].id;
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        click(&mut rt, &format!("filter-operator-{id}-trigger"));
        let rect = |rt: &Runtime<Host>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("{key}"))
                .rect
        };
        let between = |rt: &Runtime<Host>| {
            rt.elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some("Between"))
                .map(|e| e.rect)
        };
        let popup_key = format!("filter-operator-{id}-content");
        let mut option = between(&rt).expect("Between option");
        for _ in 0..12 {
            let popup = rect(&rt, &popup_key);
            if option[1] >= popup[1] && option[1] + option[3] <= popup[1] + popup[3] {
                break;
            }
            let dy = if option[1] < popup[1] { 30.0 } else { -30.0 };
            rt.wheel(popup[0] + popup[2] / 2.0, popup[1] + popup[3] / 2.0, dy);
            rt.frame(0.1);
            option = between(&rt).expect("Between stays in popup");
        }
        let popup = rect(&rt, &popup_key);
        assert!(
            option[1] >= popup[1] && option[1] + option[3] <= popup[1] + popup[3],
            "Between is reachable inside the popup: {option:?} / {popup:?}"
        );
        let p = (option[0] + option[2] / 2.0, option[1] + option[3] / 2.0);
        rt.pointer_down(p.0, p.1);
        rt.pointer_up(p.0, p.1);
        rt.frame(0.1);
        assert_eq!(rt.state.model.rows[0].operator, FilterOperator::Between);
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(format!("filter-second-value-{id}").as_str())));
        assert!(rt.state.effects.is_empty());
        click(&mut rt, &format!("filter-value-{id}"));
        rt.key(KeyEvent {
            key: Key::Text("1".into()),
            mods: Default::default(),
        });
        click(&mut rt, &format!("filter-second-value-{id}"));
        rt.key(KeyEvent {
            key: Key::Text("9".into()),
            mods: Default::default(),
        });
        rt.frame(0.2);
        click(&mut rt, "filter-editor-apply");
        assert_eq!(rt.state.effects.len(), 1);
        assert!(
            matches!(&rt.state.effects[0],FilterEditorEffect::Apply(v) if v[0].operator==TableFilterOperator::Between && v[0].value.as_deref()==Some("1") && v[0].second_value.as_deref()==Some("9"))
        );
    }
    #[test]
    fn both_reference_layout_sizes_render() {
        for size in [(620.0, 205.0), (900.0, 620.0), (1280.0, 800.0)] {
            let h = synthetic_host();
            let mut rt = Runtime::new(h, runtime_view, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            let id = rt.state.model.rows[0].id;
            for key in [
                "filter-editor-apply",
                "filter-editor-add",
                "filter-editor-clear",
            ] {
                assert!(
                    elements.iter().any(|e| e.key.as_deref() == Some(key)),
                    "missing {key} at {size:?}"
                );
            }
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some(format!("filter-column-{id}-trigger").as_str())));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some(format!("filter-second-value-{id}").as_str())));
            for key in [
                format!("filter-value-{id}"),
                format!("filter-second-value-{id}"),
            ] {
                let value = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key.as_str()))
                    .expect(&key);
                assert!(
                    value.rect[2] >= FILTER_VALUE_MIN_WIDTH,
                    "{key} too narrow at {size:?}: {:?}",
                    value.rect
                );
            }
            for key in ["filter-header-scroll", &format!("filter-row-scroll-{id}")] {
                let e = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .expect(key);
                assert!(
                    e.rect[0] >= 0.0 && e.rect[0] + e.rect[2] <= size.0 + 1.0,
                    "viewport {key} outside {size:?}: {:?}",
                    e.rect
                );
            }
            let header_center = |key: &str| {
                let rect = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key}"))
                    .rect;
                rect[1] + rect[3] / 2.0
            };
            let header_y = header_center("filter-editor-add");
            for key in [
                "filter-editor-toggle-all",
                "filter-editor-clear",
                "filter-editor-apply",
            ] {
                assert!(
                    (header_center(key) - header_y).abs() < 1.0,
                    "header wrapped at {size:?}"
                );
            }
            let artifact_dir = std::env::var_os("RUNE_FILTER_ARTIFACT_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("rune-filter-harness"));
            std::fs::create_dir_all(&artifact_dir).unwrap();
            let tree = elements
                .iter()
                .filter(|e| {
                    e.key.as_deref().is_some_and(|k| {
                        k.starts_with("filter-editor-")
                            || k.starts_with("filter-row-")
                            || k.starts_with("filter-column-")
                            || k.starts_with("filter-operator-")
                            || k.starts_with("filter-value-")
                            || k.starts_with("filter-second-value-")
                            || k.starts_with("filter-enabled-")
                            || k.starts_with("filter-remove-")
                    })
                })
                .map(|e| format!("{:?} {:?} {:?}", e.key, e.text, e.rect))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(
                artifact_dir.join(format!("tree-{}x{}.txt", size.0 as u32, size.1 as u32)),
                tree,
            )
            .unwrap();
        }
    }

    #[test]
    fn header_labels_all_enabled_rows_use_and() {
        let host = synthetic_host();
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts = rt
            .elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect::<Vec<_>>();
        assert!(texts.iter().any(|t| t == "All enabled rows use AND"));
        assert!(!texts.iter().any(|t| t == "Enabled rows use AND"));
    }

    #[test]
    fn narrow_editor_scrolls_to_values_remove_and_apply() {
        let host = synthetic_host();
        let id = host.model.rows[0].id;
        let initial_first = host.model.rows[0].value_edit.text.clone();
        let initial_second = host.model.rows[0].second_value_edit.text.clone();
        let mut rt = Runtime::new(host, runtime_view, (293.0, 205.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let rect = |rt: &Runtime<Host>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .expect(key)
                .rect
        };
        let row = rect(&rt, &format!("filter-row-scroll-{id}"));
        let header = rect(&rt, "filter-header-scroll");
        let row_y = row[1] + row[3] / 2.0;
        let header_y = header[1] + header[3] / 2.0;
        let first_key = format!("filter-value-{id}");
        let first_x = rect(&rt, &first_key)[0];
        rt.wheel_xy(145.0, row_y, -(first_x - row[0] - 10.0), 0.0);
        rt.frame(0.1);
        let first = rect(&rt, &first_key);
        assert!(
            first[0] >= row[0] - 1.0 && first[0] + first[2] >= row[0] + row[2] - 1.0,
            "first value does not cover the narrow viewport: {first:?} / {row:?}"
        );
        click(&mut rt, &first_key);
        rt.key(KeyEvent {
            key: Key::Text("1".into()),
            mods: Default::default(),
        });
        rt.frame(0.2);
        for key in [
            format!("filter-remove-{id}"),
            format!("filter-second-value-{id}"),
        ] {
            let r = rect(&rt, &key);
            let center = r[0] + r[2] / 2.0;
            let delta = if center < row[0] + 20.0 {
                row[0] + 20.0 - center
            } else if center > row[0] + row[2] - 20.0 {
                row[0] + row[2] - 20.0 - center
            } else {
                0.0
            };
            if delta != 0.0 {
                rt.wheel_xy(145.0, row_y, delta, 0.0);
                rt.frame(0.1);
            }
            let visible = rect(&rt, &key);
            let center = visible[0] + visible[2] / 2.0;
            assert!(
                center >= row[0] && center <= row[0] + row[2] + 1.0,
                "{key} is unreachable in the narrow viewport: {visible:?} / {row:?}"
            );
        }
        click(&mut rt, &format!("filter-second-value-{id}"));
        rt.key(KeyEvent {
            key: Key::Text("2".into()),
            mods: Default::default(),
        });
        rt.frame(0.2);
        assert_ne!(rt.state.model.rows[0].value_edit.text, initial_first);
        assert_ne!(
            rt.state.model.rows[0].second_value_edit.text,
            initial_second
        );
        rt.wheel_xy(145.0, header_y, -10_000.0, 0.0);
        rt.frame(0.1);
        let apply = rect(&rt, "filter-editor-apply");
        assert!(apply[0] >= header[0] && apply[0] + apply[2] <= header[0] + header[2] + 1.0);
        click(&mut rt, "filter-editor-apply");
        assert!(
            matches!(rt.state.effects.last(), Some(FilterEditorEffect::Apply(v)) if v.len() == 1)
        );
        // Apply keeps the editor mounted, so the remove control stays reachable.
        let remove_key = format!("filter-remove-{id}");
        let r = rect(&rt, &remove_key);
        let center = r[0] + r[2] / 2.0;
        if center < row[0] + 20.0 || center > row[0] + row[2] - 20.0 {
            let target = if center < row[0] + 20.0 {
                row[0] + 20.0
            } else {
                row[0] + row[2] - 20.0
            };
            rt.wheel_xy(145.0, row_y, target - center, 0.0);
            rt.frame(0.1);
        }
        click(&mut rt, &remove_key);
        assert!(
            matches!(rt.state.effects.last(), Some(FilterEditorEffect::Apply(v)) if v.is_empty())
        );
    }

    #[test]
    fn full_window_filter_fixture_exports() {
        fn fixture() -> crate::State {
            let mut state = crate::State::default();
            crate::fixture_grid_scene(&mut state);
            state.filter_editor_expanded = true;
            for _ in 0..4 {
                state.filter_editor.add_row(&state.grid.column_metadata());
            }
            state
        }
        let dir = std::env::var_os("RUNE_FILTER_ARTIFACT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("rune-filter-harness"));
        std::fs::create_dir_all(&dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut runtime = Runtime::new(
                fixture(),
                crate::view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let header_viewport = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("filter-header-scroll"))
                .expect("header viewport")
                .rect;
            let filter_viewport = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("browse-filter-editor"))
                .expect("filter editor viewport")
                .rect;
            let apply = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("filter-editor-apply"))
                .expect("Apply button")
                .rect;
            assert!(
                apply[0] >= header_viewport[0]
                    && apply[0] + apply[2] <= header_viewport[0] + header_viewport[2] + 1.0,
                "Apply clipped: {apply:?} in {header_viewport:?}"
            );
            let mut rows = elements
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("filter-row-scroll-"))
                })
                .map(|e| e.rect)
                .collect::<Vec<_>>();
            rows.sort_by(|a, b| a[1].total_cmp(&b[1]));
            assert!(rows.len() >= 4, "fixture needs four filter rows");
            assert!(
                rows[3][1] + rows[3][3] <= filter_viewport[1] + filter_viewport[3] + 1.0,
                "fourth filter row is cut at {width}x{height}: {:?} in {filter_viewport:?}",
                rows[3]
            );
            let path = dir.join(format!("filter-full-window-{width}x{height}.png"));
            let spec = AppSpec::new(
                "Filter fixture",
                (width as f32, height as f32),
                fixture,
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
            let png = std::fs::read(path).expect("full-window fixture PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }

    #[test]
    fn rune_headless_pngs_render_at_both_requested_sizes() {
        for (width, height) in [(620u32, 205u32), (900, 620), (1280, 800)] {
            let dir = std::env::var_os("RUNE_FILTER_ARTIFACT_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("rune-filter-harness"));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("filter-editor-{width}x{height}.png"));
            let spec = AppSpec::new(
                "Filter editor",
                (width as f32, height as f32),
                synthetic_host,
                headless_view,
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
            let png = std::fs::read(path).expect("Rune headless PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);

            let mut runtime = Runtime::new(
                synthetic_host(),
                runtime_view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let apply = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("filter-editor-apply"))
                .expect("rendered Apply filters button");
            let expected_fill = crate::settings_view::appearance::kit_with_accent(
                &rune_theme_opencode::kit(true),
                None,
            )
            .c
            .bg_icon_button_contrast;
            assert_eq!(apply.fill, expected_fill, "Apply keeps the accent fill");

            let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
            decoder.set_transformations(
                png::Transformations::EXPAND
                    | png::Transformations::STRIP_16
                    | png::Transformations::ALPHA,
            );
            let mut reader = decoder.read_info().expect("decode rendered filter PNG");
            let mut pixels = vec![0; reader.output_buffer_size().expect("PNG buffer size")];
            let info = reader
                .next_frame(&mut pixels)
                .expect("read rendered filter frame");
            assert_eq!(info.color_type, png::ColorType::Rgba);
            let pixel = |x: f32, y: f32| {
                let x = x.floor() as u32;
                let y = y.floor() as u32;
                let offset = ((y * info.width + x) * 4) as usize;
                [
                    pixels[offset],
                    pixels[offset + 1],
                    pixels[offset + 2],
                    pixels[offset + 3],
                ]
            };
            let x = apply.rect[0] + 9.0;
            let top = pixel(x, apply.rect[1] + 5.0);
            let bottom = pixel(x, apply.rect[1] + apply.rect[3] - 5.0);
            assert_eq!(
                top, bottom,
                "Apply filters has a flat rendered fill at {width}x{height}"
            );
        }
    }
}
