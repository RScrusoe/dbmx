//! Rune SQL console view and its deliberately small host integration contract.
//!
//! The view owns only editor/display state. A host supplies the active profile
//! context and handles worker dispatch/result installation; no engine or I/O
//! call is made from a Rune event callback.
//!
//! Host hookup:
//! 1. Add `query: QueryConsoleModel` to the persistent Rune app state and
//!    implement [`QueryConsoleHost`] by returning that model, the active
//!    profile/database/access mode, and host callbacks.
//! 2. In `dispatch_query`, spawn a worker, create `FfiQueryApi` from the host's
//!    `Arc<ExplorerEngine>`, and call `execute_request`. Marshal a successful
//!    `Some(result)` back through the app handle and call [`query_completed`]
//!    there. A `None` means cancellation; do not install a page.
//! 3. In `install_query_page`, prepare and install the returned bounded page
//!    in the existing host grid. Keep rendering that grid in the lower pane of
//!    the host's existing splitter; mount [`view`] in its editor pane.
//! 4. In `stop_query_worker`, cancel any host-owned task for that generation.
//!    The request token is also cancelled by the controller and prevents later
//!    statements from starting; an in-flight synchronous FFI call may finish.

use super::query_completion::{handle_key, CompletionHost, CompletionState};
use super::{
    PrepareQuery, QueryConsoleController, QueryConsoleState, QueryContext, QueryExecutionRequest,
    QueryExecutionToken, StatementSelection, MAX_QUERY_ROWS,
};
use rune::{col, row, text, Cx, El, Icon, ScrollSpec, TextEdit, TextStyle};
use rune_kit::{Button, ButtonVariant, Kit};

#[path = "sql_gutter.rs"]
mod sql_gutter;
#[path = "sql_highlighter.rs"]
mod sql_highlighter;

const ROW_LIMITS: [u32; 5] = [25, 50, 100, 200, MAX_QUERY_ROWS];

fn completion_message(statements: usize, rows: usize, has_more: bool) -> String {
    format!(
        "{} statement{} complete · {} {}{}",
        statements,
        if statements == 1 { "" } else { "s" },
        rows,
        if rows == 1 { "row" } else { "rows" },
        if has_more { " shown" } else { "" }
    )
}
static RUN_ICON: Icon = Icon {
    name: "query-run",
    view: 16.0,
    body: r#"<path d="M5 3.5v9l7-4.5-7-4.5Z" fill="currentColor"/>"#,
};

/// State a host embeds in its Rune application state. Keep this value alive
/// while switching destinations to preserve the user's draft and caret.
pub struct QueryConsoleModel {
    pub editor: TextEdit,
    pub row_limit: u32,
    pub controller: QueryConsoleController,
    pub message: String,
    pub error: Option<String>,
    pub result_rows: usize,
    pub has_more: bool,
    pub active_token: Option<QueryExecutionToken>,
    pub completion: CompletionState,
}

impl Default for QueryConsoleModel {
    fn default() -> Self {
        Self {
            editor: TextEdit::new(""),
            row_limit: 100,
            controller: QueryConsoleController::new(),
            message: "Write a query, then run the statement at the caret.".into(),
            error: None,
            result_rows: 0,
            has_more: false,
            active_token: None,
            completion: CompletionState::default(),
        }
    }
}

/// Host contract. `dispatch_query` must enqueue work off the UI thread and
/// later call `query_completed` on the Rune app thread. A successful page is
/// bounded by the request's row limit and should be handed to the host grid.
pub trait QueryConsoleHost: 'static {
    fn query_model(&self) -> &QueryConsoleModel;
    fn query_model_mut(&mut self) -> &mut QueryConsoleModel;
    fn query_context(&self) -> Option<QueryContext>;
    fn dispatch_query(&mut self, request: QueryExecutionRequest);
    fn stop_query_worker(&mut self, generation: u64);
    fn install_query_page(&mut self, page: my_dbms_ffi::TablePageRecord);
}

/// Called by the host's worker completion trampoline on the Rune app thread.
/// Stale/cancelled results are ignored by the controller.
pub fn query_completed<H: QueryConsoleHost>(
    host: &mut H,
    generation: u64,
    result: Result<super::QueryRunResult, my_dbms_ffi::ExplorerError>,
) {
    let (controller_result, completed) = match result {
        Ok(value) => (Ok(value.clone()), Some(value)),
        Err(error) => (Err(error), None),
    };
    let accepted = host
        .query_model_mut()
        .controller
        .accept_result(generation, controller_result);
    if !accepted {
        return;
    }
    let model = host.query_model_mut();
    model.active_token = None;
    match completed {
        Some(result) => {
            model.result_rows = result.page.row_count as usize;
            model.has_more = result.page.has_more;
            model.message = completion_message(
                result.statements_completed,
                model.result_rows,
                model.has_more,
            );
            model.error = None;
            host.install_query_page(result.page);
        }
        None => {
            if let QueryConsoleState::Failed { message, .. } = model.controller.state() {
                model.message = "Query could not run.".into();
                model.error = Some(message.clone());
            }
        }
    }
}

/// Mount inside the host's existing editor/results splitter.
pub fn view<H: QueryConsoleHost + CompletionHost>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    let model = host.query_model();
    let running = matches!(model.controller.state(), QueryConsoleState::Running { .. });
    let current_enabled =
        !running && !model.editor.text.trim().is_empty() && host.query_context().is_some();
    let all_enabled = current_enabled;
    let run_current = Button::new("Run current")
        .variant(ButtonVariant::Submit)
        .icon(&RUN_ICON)
        .shortcut("cmd+return")
        .disabled(!current_enabled)
        .on_press(|host: &mut H| run(host, StatementSelection::Current))
        .build(kit)
        .key("query-run-current");
    let run_all = Button::new("Run all")
        .variant(ButtonVariant::Neutral)
        .icon(&RUN_ICON)
        .disabled(!all_enabled)
        .on_press(|host: &mut H| run(host, StatementSelection::All))
        .build(kit)
        .key("query-run-all");
    let stop = Button::new("Stop")
        .variant(ButtonVariant::Neutral)
        .disabled(!running)
        .on_press(|host: &mut H| stop(host))
        .build(kit)
        .key("query-stop");
    let limit = Button::new(format!("Limit: {}", model.row_limit))
        .variant(ButtonVariant::Neutral)
        .help("Cycle the maximum rows returned by a query")
        .on_press(|host: &mut H| {
            let model = host.query_model_mut();
            let i = ROW_LIMITS
                .iter()
                .position(|limit| *limit == model.row_limit)
                .unwrap_or(1);
            model.row_limit = ROW_LIMITS[(i + 1) % ROW_LIMITS.len()];
        })
        .build(kit)
        .key("query-row-limit");
    let t = &kit.c;
    let status_color = if model.error.is_some() {
        t.danger.fg
    } else {
        t.text_muted
    };
    let context_label = host
        .query_context()
        .map(|context| {
            let access = if context.access_mode == my_dbms_ffi::ProfileAccessMode::ReadOnly {
                "Read only"
            } else {
                "Read/write"
            };
            format!("{} · {access}", context.database)
        })
        .unwrap_or_else(|| "Choose a profile and database".into());
    let status = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text(if running {
                "◌"
            } else if model.error.is_some() {
                "!"
            } else {
                "●"
            })
            .font(TextStyle::new(12.0, 650.0))
            .color(if running { t.text_accent } else { status_color }),
        )
        .child(
            text(model.error.as_deref().unwrap_or(&model.message))
                .font(TextStyle::new(12.0, 430.0))
                .color(status_color)
                .w_full(),
        );

    let completion_position = match (
        cx.caret("sql-editor"),
        cx.window_layout("query-editor-frame"),
        cx.window_layout("sql-editor-scroll"),
    ) {
        (Some(caret), Some(frame), Some(viewport)) if model.completion.visible => {
            Some(completion_placement(caret, frame, viewport, 360.0, 148.0))
        }
        (None, Some(frame), Some(viewport)) if model.completion.visible => Some(
            // An unfocused editor has no drawn caret to read. Preserve a visible
            // completion state at the viewport's leading edge without estimating text metrics.
            completion_placement(
                [viewport[0], viewport[1], 0.0, 0.0],
                frame,
                viewport,
                360.0,
                148.0,
            ),
        ),
        _ => None,
    };

    let gutter = sql_gutter::view(cx, t.text_faint);

    col()
        .key("query-console")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .padding(14.0)
        .fill(t.bg_base)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text("SQL console")
                        .role("heading")
                        .level(1)
                        .font(TextStyle::new(18.0, 650.0))
                        .color(t.text_base),
                )
                .child(
                    text(context_label)
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.text_muted),
                )
                .child(rune::spacer().grow(1.0))
                .child(limit),
        )
        .child(
            col()
                .key("query-editor-frame")
                .w_full()
                .grow(1.0)
                .min_h(120.0)
                .padding(2.0)
                .radius(9.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    col()
                        .key("sql-editor-scroll")
                        .w_full()
                        .h_full()
                        .min_h(0.0)
                        .padding(12.0)
                        .pl(54.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            rune::text_input(
                                &model.editor,
                                TextStyle::new(13.0, 450.0).mono().lh(20.0),
                            )
                            .key("sql-editor")
                            .w_full()
                            .spans(sql_highlighter::spans(&model.editor.text, cx.system_dark()))
                            .color(t.text_base)
                            .caret(t.text_base, kit.selection())
                            .placeholder(
                                "SELECT id, email FROM customers WHERE id = 42;",
                                t.text_faint,
                            )
                            .on_edit(|host: &mut H| &mut host.query_model_mut().editor)
                            // Rune's multiline paragraph submits plain Return by default.
                            // Keep the SQL editor multiline, while Command–Return follows
                            // the same current-statement action as the toolbar button.
                            .on_submit(|host: &mut H, _| {
                                host.query_model_mut().editor.insert("\n");
                            })
                            .on_input_key(|host: &mut H, event, _| {
                                if event.mods.cmd && matches!(&event.key, rune::Key::Enter) {
                                    run(host, StatementSelection::Current);
                                    true
                                } else {
                                    handle_key(host, event)
                                }
                            }),
                        ),
                )
                .child(gutter)
                .child(
                    if let Some(placement) =
                        completion_position.filter(|p| p.width > 0.0 && p.height > 0.0)
                    {
                        completion_popup(host, kit)
                            .w(placement.width)
                            .max_h(placement.height)
                            .absolute(placement.x, placement.y)
                    } else {
                        col().key("query-completion-hidden").h(0.0)
                    },
                ),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(run_current)
                .child(run_all)
                .child(stop)
                .child(rune::spacer().grow(1.0))
                .child(
                    text(format!("{} rows max", model.row_limit))
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.text_faint),
                ),
        )
        .child(status)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CompletionPlacement {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Convert Rune's shaped caret (window coordinates) into the editor frame's
/// local coordinates, then keep the popup inside the visible editor viewport.
fn completion_placement(
    caret: [f32; 4],
    frame: [f32; 4],
    viewport: [f32; 4],
    desired_width: f32,
    desired_height: f32,
) -> CompletionPlacement {
    let left = viewport[0].max(frame[0]);
    let top = viewport[1].max(frame[1]);
    let right = (viewport[0] + viewport[2]).min(frame[0] + frame[2]);
    let bottom = (viewport[1] + viewport[3]).min(frame[1] + frame[3]);
    let width = desired_width.max(0.0).min((right - left).max(0.0));
    let height_limit = desired_height.max(0.0).min((bottom - top).max(0.0));
    let below = (bottom - (caret[1] + caret[3]).max(top)).max(0.0);
    let above = (caret[1].min(bottom) - top).max(0.0);
    let use_below = below >= height_limit || below >= above;
    let height = height_limit.min(if use_below { below } else { above });
    let x = (caret[0] - frame[0]).clamp(left - frame[0], right - frame[0] - width);
    let desired_y = if use_below {
        caret[1] + caret[3]
    } else {
        caret[1] - height
    };
    let y = (desired_y - frame[1]).clamp(top - frame[1], bottom - frame[1] - height);
    CompletionPlacement {
        x,
        y,
        width,
        height,
    }
}

fn completion_popup<H: QueryConsoleHost + CompletionHost>(host: &H, kit: &Kit) -> El {
    let state = &host.query_model().completion;
    if !state.visible || state.items.is_empty() {
        return col().key("query-completion-hidden").h(0.0);
    }
    let t = &kit.c;
    let mut popup = col()
        .key("query-completion-popup")
        .w(360.0)
        .max_h(148.0)
        .padding(4.0)
        .radius(7.0)
        .fill(t.layer_02)
        .border(1.0, t.border_muted)
        .gap(2.0);
    for (index, item) in state.items.iter().take(6).enumerate() {
        let selected = index == state.selected_index;
        let label = item.label.clone();
        let detail = item.detail.clone();
        let color = match item.kind {
            my_dbms_ffi::SqlCompletionKind::Keyword => t.text_accent,
            my_dbms_ffi::SqlCompletionKind::Table => t.text_base,
            my_dbms_ffi::SqlCompletionKind::Column => t.text_muted,
        };
        popup = popup.child(
            row()
                .key(format!("query-completion-{index}"))
                .w_full()
                .h(22.0)
                .center_y()
                .gap(10.0)
                .px(7.0)
                .radius(4.0)
                .fill(if selected { t.layer_03 } else { t.layer_02 })
                .child(
                    text(label)
                        .font(TextStyle::new(12.0, 550.0).mono())
                        .color(color),
                )
                .child(
                    text(detail)
                        .font(TextStyle::new(11.0, 430.0))
                        .color(t.text_faint),
                )
                .on_press(move |host: &mut H| {
                    host.query_model_mut().completion.select_row(index);
                }),
        );
    }
    popup
}

fn run<H: QueryConsoleHost>(host: &mut H, selection: StatementSelection) {
    let Some(context) = host.query_context() else {
        let model = host.query_model_mut();
        model.error = Some("Choose a connected profile and database first.".into());
        return;
    };
    let model = host.query_model_mut();
    let caret_utf16 = caret_utf16(&model.editor);
    match model.controller.prepare(
        &context,
        &model.editor.text,
        caret_utf16,
        selection,
        model.row_limit,
    ) {
        PrepareQuery::NoStatements => {
            model.message = "Place the caret in a SQL statement to run it.".into();
            model.error = None;
        }
        PrepareQuery::Dispatch(request) => {
            model.active_token = Some(request.token.clone());
            model.message = if selection == StatementSelection::Current {
                "Running statement…"
            } else {
                "Running all statements…"
            }
            .into();
            model.error = None;
            host.dispatch_query(request);
        }
    }
}

fn stop<H: QueryConsoleHost>(host: &mut H) {
    let model = host.query_model_mut();
    let generation = model.controller.generation();
    model.controller.cancel();
    model.active_token = None;
    model.message = "Stop requested; an active database call may finish in the background.".into();
    model.error = None;
    host.stop_query_worker(generation);
}

/// Convert Rune's UTF-8 byte caret (its native edit model) to the UTF-16 unit
/// offset used by SQL statement selection and Swift's NSTextView contract.
pub fn caret_utf16(edit: &TextEdit) -> usize {
    edit.text[..edit.focus.min(edit.text.len())]
        .encode_utf16()
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::ProfileAccessMode;
    use rune::{Env, Ime, Runtime};

    #[test]
    fn completion_message_pluralizes_statements_and_rows_independently() {
        assert_eq!(
            completion_message(1, 1, false),
            "1 statement complete · 1 row"
        );
        assert_eq!(
            completion_message(1, 1, true),
            "1 statement complete · 1 row shown"
        );
        assert_eq!(
            completion_message(2, 1, false),
            "2 statements complete · 1 row"
        );
        assert_eq!(
            completion_message(1, 2, false),
            "1 statement complete · 2 rows"
        );
        assert_eq!(
            completion_message(0, 0, false),
            "0 statements complete · 0 rows"
        );
    }

    #[test]
    fn caret_uses_live_editor_focus_and_converts_astral_characters_to_utf16() {
        let mut edit = TextEdit::new("SELECT '😀'; SELECT 2");
        edit.set_caret("SELECT '😀';".len());
        assert_eq!(caret_utf16(&edit), "SELECT '😀';".encode_utf16().count());
    }

    #[test]
    fn completion_placement_uses_caret_window_rect_and_clamps_to_viewport() {
        let placement = completion_placement(
            [315.0, 175.0, 1.0, 20.0],
            [100.0, 80.0, 400.0, 240.0],
            [112.0, 100.0, 376.0, 200.0],
            360.0,
            148.0,
        );
        assert_eq!(
            placement,
            CompletionPlacement {
                x: 28.0,
                y: 115.0,
                width: 360.0,
                height: 105.0
            }
        );

        let narrow = completion_placement(
            [270.0, 260.0, 1.0, 20.0],
            [100.0, 100.0, 220.0, 180.0],
            [110.0, 110.0, 200.0, 160.0],
            360.0,
            148.0,
        );
        assert_eq!(narrow.width, 200.0);
        assert!(narrow.x >= 10.0 && narrow.x + narrow.width <= 210.0);
        assert!(narrow.y >= 10.0 && narrow.y + narrow.height <= 170.0);
        assert!(
            narrow.y < 160.0,
            "popup flips above a caret near the bottom: {narrow:?}"
        );
    }

    #[derive(Default)]
    struct CompletionRuntime {
        editor: TextEdit,
    }

    fn completion_runtime_view(state: &CompletionRuntime, cx: &mut Cx<CompletionRuntime>) -> El {
        let mut root = col().key("frame").w_full().h_full().padding(2.0).child(
            col()
                .key("viewport")
                .w_full()
                .h_full()
                .padding(12.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    rune::text_input(&state.editor, TextStyle::new(13.0, 450.0).mono().lh(20.0))
                        .key("sql-editor")
                        .w_full()
                        .spans(sql_highlighter::spans(&state.editor.text, true))
                        .on_edit(|s: &mut CompletionRuntime| &mut s.editor),
                ),
        );
        if let (Some(caret), Some(frame), Some(viewport)) = (
            cx.caret("sql-editor"),
            cx.window_layout("frame"),
            cx.window_layout("viewport"),
        ) {
            let p = completion_placement(caret, frame, viewport, 180.0, 80.0);
            root = root.child(
                rune::el()
                    .key("popup")
                    .absolute(p.x, p.y)
                    .size(p.width, p.height),
            );
        }
        root
    }

    fn runtime_element(rt: &Runtime<CompletionRuntime>, key: &str) -> rune::runtime::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn assert_runtime_popup_inside_viewport(rt: &Runtime<CompletionRuntime>, what: &str) {
        let popup = runtime_element(rt, "popup").rect;
        let viewport = runtime_element(rt, "viewport").rect;
        assert!(
            popup[0] >= viewport[0] - 0.01 && popup[1] >= viewport[1] - 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
        assert!(
            popup[0] + popup[2] <= viewport[0] + viewport[2] + 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
        assert!(
            popup[1] + popup[3] <= viewport[1] + viewport[3] + 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
    }

    #[test]
    fn runtime_completion_follows_soft_wrapping_and_later_scrolled_lines() {
        let mut editor = TextEdit::new("SELECT ".to_owned() + &"column_name, ".repeat(12));
        editor.set_caret(30);
        editor.focused = true;
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (280.0, 190.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let first = runtime_element(&rt, "sql-editor").caret.unwrap();
        rt.update(|s, _| s.editor.set_caret(s.editor.text.len()));
        rt.frame(1.0 / 60.0);
        let wrapped = runtime_element(&rt, "sql-editor").caret.unwrap();
        assert!(
            wrapped[1] > first[1] + 20.0,
            "caret follows a soft-wrapped long line: {first:?} -> {wrapped:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "soft wrap");

        rt.ime(Ime::Commit(
            (1..=18)
                .map(|n| format!("\nSELECT {n}"))
                .collect::<String>(),
        ));
        rt.frame(1.0 / 60.0);
        let later = runtime_element(&rt, "sql-editor").caret.unwrap();
        let editor_rect = runtime_element(&rt, "sql-editor").rect;
        assert!(
            editor_rect[1] < runtime_element(&rt, "viewport").rect[1] - 20.0,
            "later line is reached by scrolling: {editor_rect:?}"
        );
        assert!(
            later[1] >= runtime_element(&rt, "viewport").rect[1] - 0.01,
            "caret uses its scrolled window position: {later:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "scrolled later line");
    }

    #[test]
    fn runtime_completion_tracks_non_ascii_ime_caret_and_narrow_bounds() {
        let mut editor = TextEdit::new("SELECT ".to_owned() + &"x".repeat(70));
        editor.focused = true;
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (220.0, 130.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        rt.ime(Ime::Preedit("あ😀い".into(), Some((3, 3))));
        rt.frame(1.0 / 60.0);
        let mid = runtime_element(&rt, "sql-editor").caret.unwrap();
        rt.ime(Ime::Preedit("あ😀い".into(), Some((9, 9))));
        rt.frame(1.0 / 60.0);
        let end = runtime_element(&rt, "sql-editor").caret.unwrap();
        assert!(
            end[0] > mid[0] + 1.0 || end[1] > mid[1],
            "IME caret follows composed graphemes: {mid:?} -> {end:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "narrow IME composition");
    }

    #[test]
    fn highlighted_runtime_editor_keeps_typing_selection_undo_and_ime() {
        use rune::{Key, KeyEvent, Mods};

        let mut editor = TextEdit::new("SELECT name");
        editor.focused = true;
        editor.set_selection(7, 11);
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (320.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        rt.key(KeyEvent {
            key: Key::Text("x".into()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        rt.update(|state, _| assert_eq!(state.editor.text, "SELECT x"));

        rt.key(KeyEvent {
            key: Key::Command('z'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        });
        rt.frame(2.0 / 60.0);
        rt.update(|state, _| {
            assert_eq!(state.editor.text, "SELECT name");
            assert_eq!((state.editor.anchor, state.editor.focus), (7, 11));
        });

        rt.ime(rune::Ime::Preedit("値".into(), Some((0, 3))));
        rt.frame(3.0 / 60.0);
        rt.ime(rune::Ime::Commit("値".into()));
        rt.frame(4.0 / 60.0);
        rt.update(|state, _| assert_eq!(state.editor.text, "SELECT 値"));
    }

    #[test]
    fn current_run_uses_the_actual_editor_caret_and_preserves_the_buffer() {
        let source = "SELECT '😀';\nSELECT 2;";
        let mut editor = TextEdit::new(source);
        editor.set_caret(source.find("SELECT 2").unwrap());
        let before = editor.text.clone();
        let context = QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture-db".into(),
            access_mode: ProfileAccessMode::ReadWrite,
        };
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare(
            &context,
            &editor.text,
            caret_utf16(&editor),
            StatementSelection::Current,
            50,
        ) {
            PrepareQuery::Dispatch(request) => request,
            PrepareQuery::NoStatements => panic!("expected a current statement"),
        };
        assert_eq!(request.statements, ["SELECT 2"]);
        assert_eq!(request.row_limit, 50);
        assert_eq!(editor.text, before);
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Running { .. }
        ));
    }

    #[test]
    fn row_limit_cycle_stays_inside_engine_page_contract() {
        assert_eq!(ROW_LIMITS, [25, 50, 100, 200, MAX_QUERY_ROWS]);
        assert!(ROW_LIMITS
            .iter()
            .all(|limit| (1..=MAX_QUERY_ROWS).contains(limit)));
    }
}
