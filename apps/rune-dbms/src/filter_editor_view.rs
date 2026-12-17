//! Rune view for the reusable multi-row table filter editor.
//! The host owns retained [`FilterEditorModel`] state and schedules effects.

use super::filter_editor::{
    available_operators, FilterEditorEffect, FilterEditorModel, FilterOperator,
};
use crate::theme;
use my_dbms_ffi::TableColumnRecord;
use rune::{
    col, el, row, spacer, text, Cx, El, Key, KeyEvent, LoopSpec, ScrollSpec, TextStyle, Tx,
};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, IconButton, IconButtonVariant, Keybind, Kit,
    Select, SelectAppearance, TextInput,
};

/// The column select never gets narrower than this, nor than its longest option.
const COLUMN_SELECT_MIN_WIDTH: f32 = 150.0;
/// Field inset, gap, chevron cell and trailing padding around the selected label.
const COLUMN_SELECT_CHROME: f32 = 54.0;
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
    let cols = h.filter_columns().to_vec();
    let every_enabled_value_cleared = h.has_applied_filters()
        && h.filter_editor()
            .rows
            .iter()
            .filter(|row| row.enabled)
            .all(|row| row.operator.requires_value() && row.displayed_value().trim().is_empty());
    if every_enabled_value_cleared {
        h.filter_editor_mut().mark_applied(Vec::new());
        h.set_filter_editor_expanded(false);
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
            h.set_filter_editor_expanded(false);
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
        h.set_filter_editor_expanded(false);
        tx.blur();
        return true;
    }
    // The global Command-Backspace "clear all filters" chord cannot win while a
    // filter value field owns focus: Rune's text editor consumes the key first
    // (delete to line start). Claim it here so the documented chord works from
    // inside the field, exactly as Command-R applies the draft there.
    if event.key == Key::Backspace && mods.cmd && !mods.shift && !mods.alt && !mods.ctrl {
        clear_applied_filters(h);
        h.set_filter_editor_expanded(false);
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
    fn filter_columns(&self) -> Vec<TableColumnRecord>;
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
    let columns = h.filter_columns().to_vec();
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
    let columns = h.filter_columns().to_vec();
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
    let popup_max_width = cx
        .layout_size("filter-header-scroll")
        .map_or(250.0, |size| size[0]);
    let c = &kit.c;
    // Keep the compact checkbox legible on the filter surface without changing
    // the shared theme or other uses of the control.
    let mut checkbox_kit = kit.clone();
    checkbox_kit.c.border_weak = c.text_muted;
    checkbox_kit.c.std_border = c.text_accent;
    checkbox_kit.c.std_icon = c.text_accent;
    let all_enabled = !m.rows.is_empty() && m.rows.iter().all(|r| r.enabled);
    let enabled_count = m.rows.iter().filter(|r| r.enabled).count();
    let draft_matches_applied = m
        .prepare(&columns, |column, value| {
            host.convert_filter_value(column, value)
        })
        .is_ok_and(|filters| filters == m.applied);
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
                let cols = h.filter_columns().to_vec();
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
    for row_state in &m.rows {
        let id = row_state.id;
        let first_row = m.rows.first().is_some_and(|r| r.id == id);
        let current_column = (!row_state.column.is_empty()).then_some(row_state.column.as_str());
        let column_select = Select::new(format!("filter-column-{id}"), &columns_names)
            .label("Column")
            .placeholder("Column")
            .appearance(SelectAppearance::Field)
            .width(column_width)
            .popup_width(column_width)
            .popup_max_width(popup_max_width)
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
            .on_close(move |h: &mut H| {
                if let Some(r) = h.filter_editor_mut().row_mut(id) {
                    r.column_open = false;
                }
                h.filter_column_select_open_changed(false);
            })
            .on_choose(move |h: &mut H, value: &str, _| {
                let cols = h.filter_columns().to_vec();
                h.filter_editor_mut()
                    .set_column(id, value.to_owned(), &cols);
                h.filter_column_changed(value);
                if let Some(r) = h.filter_editor_mut().row_mut(id) {
                    r.column_open = false;
                    if r.operator.requires_value() {
                        focus_value_field(r);
                    }
                }
                h.filter_column_select_open_changed(false);
            })
            .build(kit, overlays)
            .on_key(move |h: &mut H, event, tx| {
                if event.key != Key::Enter || event.mods != Default::default() {
                    return false;
                }
                if !tx.key_repeat() {
                    if let Some(row) = h.filter_editor_mut().row_mut(id) {
                        row.column_open = true;
                    }
                    h.filter_column_select_open_changed(true);
                }
                true
            });
        let operators = available_operators(columns.iter().find(|c| c.name == row_state.column));
        let op_labels = operators.iter().map(|op| op.label()).collect::<Vec<_>>();
        let operator_select = Select::new(format!("filter-operator-{id}"), &op_labels)
            .label("Operator")
            .placeholder("Operator")
            .appearance(SelectAppearance::Field)
            .width(155.0)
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
                }
            })
            .build(kit, overlays)
            .help("Change operator · ⌥↓ from the value field")
            // Return opens the focused picker and makes it a regular Tab stop.
            .on_key(move |h: &mut H, event, tx| {
                if tx.key_repeat() && operator_focus_chord(event) {
                    return true;
                }
                if event.key != Key::Enter || event.mods != Default::default() {
                    return false;
                }
                open_operator(h, id, tx)
            });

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
                    let cols = h.filter_columns().to_vec();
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
        fn filter_columns(&self) -> Vec<TableColumnRecord> {
            self.columns.clone()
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
    fn collapsed_bar_expands_applies_and_collapses_again() {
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
        assert!(!rt.state.expanded, "Apply collapses the editor");
        assert!(
            matches!(rt.state.effects.last(), Some(FilterEditorEffect::Apply(v)) if v.len() == 1)
        );
        assert!(
            has(&rt, "filter-chip-0"),
            "the applied filter becomes a chip in the collapsed bar"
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
        assert!(!rt.state.expanded);
        click(&mut rt, "filter-add");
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
    fn column_select_fits_the_longest_column_name() {
        let mut host = synthetic_host();
        host.columns.push(TableColumnRecord {
            name: "internal_recruiter_placement_owner_email".into(),
            data_type: "varchar(255)".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        let id = host.model.rows[0].id;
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
        let trigger = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(format!("filter-column-{id}-trigger").as_str()))
            .expect("column select")
            .rect;
        assert!(
            trigger[2] >= widest + COLUMN_SELECT_CHROME,
            "column select {trigger:?} cuts off a {widest} point name"
        );
    }

    #[test]
    fn filter_rows_share_one_column_select_width() {
        let host = synthetic_host();
        let ids = host.model.rows.iter().map(|r| r.id).collect::<Vec<_>>();
        assert!(ids.len() >= 2, "fixture needs multiple rows");
        let mut rt = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let kit = crate::settings_view::appearance::kit_with_accent(
            &rune_theme_opencode::kit(true),
            None,
        );
        let expected = column_select_width(&rt.state.columns, kit.ty.ui_compact);
        let widths = ids
            .iter()
            .map(|id| {
                rt.elements()
                    .into_iter()
                    .find(|e| {
                        e.key.as_deref() == Some(format!("filter-column-{id}-trigger").as_str())
                    })
                    .expect("column select trigger")
                    .rect[2]
            })
            .collect::<Vec<_>>();
        for width in &widths {
            assert!(
                *width >= expected - 0.5,
                "column select {width} narrower than computed {expected}"
            );
        }
        assert!(
            widths.iter().all(|w| (w - widths[0]).abs() < 0.5),
            "all filter rows share the hoisted column width: {widths:?}"
        );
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
        let mut option = rt
            .elements()
            .into_iter()
            .find(|e| e.text.as_deref() == Some("Between"))
            .unwrap_or_else(|| {
                panic!(
                    "Between option; operator={:?}; elements={:?}",
                    rt.state.model.rows[0].operator,
                    rt.elements()
                        .iter()
                        .map(|e| (&e.key, &e.text))
                        .collect::<Vec<_>>()
                )
            })
            .rect;
        for _ in 0..3 {
            rt.wheel(320.0, 160.0, -100.0);
            rt.frame(0.1);
            option = rt
                .elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some("Between"))
                .expect("Between stays in popup")
                .rect;
            if option[1] + option[3] < 275.0 {
                break;
            }
        }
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
        // Apply now collapses the editor; the bar's + Filter reopens it.
        click(&mut rt, "filter-add");
        rt.frame(0.1);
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
