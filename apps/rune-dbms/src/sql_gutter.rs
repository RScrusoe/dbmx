//! Passive line labels from the same editor's shaped, clipped visual fragments.
use rune::{col, el, text, Color, Cx, El, TextStyle};

pub(super) fn view<S>(cx: &Cx<S>, color: Color) -> El {
    let fragments = cx.visible_text_fragments("sql-editor");
    let frame = cx.window_layout("query-editor-frame");
    let mut gutter = col()
        .key("sql-line-gutter")
        // Geometry labels must track the editor immediately, without exit ghosts.
        .instant_changes()
        .absolute(2.0, 2.0)
        .w(44.0)
        .h(0.0);
    if let Some(frame) = frame {
        for (index, fragment) in fragments.iter().enumerate().filter(|(_, f)| f.starts_line) {
            gutter = gutter.child(
                text(fragment.logical_number.to_string())
                    .key(format!("sql-line-number-{index}"))
                    .font(TextStyle::new(13.0, 450.0).mono().lh(20.0))
                    .color(color)
                    .align(rune::Align::End)
                    .absolute(8.0, fragment.window_rect[1] - frame[1] - 2.0)
                    .w(32.0)
                    .h(fragment.window_rect[3]),
            );
        }
    }
    gutter
}

/// Full-width, low-contrast band behind the caret's logical line. Placed by
/// the shaped caret and fragment geometry so it tracks edits, wrap and scroll
/// without estimating text metrics. Hidden until the editor has a drawn caret.
pub(super) fn current_line_band<S>(cx: &Cx<S>, color: Color) -> El {
    let hidden = || el().key("sql-current-line-hidden").h(0.0);
    let (Some(caret), Some(frame)) = (
        cx.caret("sql-editor"),
        cx.window_layout("query-editor-frame"),
    ) else {
        return hidden();
    };
    let line = cx
        .visible_text_fragments("sql-editor")
        .into_iter()
        .find(|f| caret[1] >= f.window_rect[1] && caret[1] < f.window_rect[1] + f.window_rect[3]);
    let (y, height) = line
        .map(|f| (f.window_rect[1], f.window_rect[3]))
        .unwrap_or((caret[1], caret[3]));
    el().key("sql-current-line")
        .instant_changes()
        .absolute(0.0, y - frame[1])
        .w(frame[2])
        .h(height.max(1.0))
        .fill(color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{text_input, Env, Ime, Runtime, ScrollSpec, TextEdit};

    fn editor() -> TextEdit {
        let mut edit = TextEdit::new(
            (1..=90)
                .map(|n| format!("SELECT {n}, {};", "column_name, ".repeat(16)))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        edit.set_caret(0);
        edit
    }

    fn screen(edit: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
        let gutter = rune::memo("gutter", 0, || view(cx, Color::WHITE));
        col()
            .key("query-editor-frame")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .h_full()
                    .padding(12.0)
                    .pl(54.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text_input(edit, TextStyle::new(13.0, 450.0).mono().lh(20.0))
                            .key("sql-editor")
                            .w_full()
                            .on_edit(|e: &mut TextEdit| e),
                    ),
            )
            .child(gutter)
    }

    fn labels(rt: &Runtime<TextEdit>) -> Vec<(String, [f32; 4])> {
        rt.elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("sql-line-number-"))
            })
            .map(|e| (e.text.clone().unwrap_or_default(), e.rect))
            .collect()
    }

    #[test]
    fn runtime_gutter_tracks_wrap_scroll_resize_and_ime_without_changing_source() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut rt = Runtime::new(editor(), screen, size, Env::new(true, 2.0));
            rt.frame(0.0);
            let first = labels(&rt);
            assert!(!first.is_empty());
            assert!(first.len() < 90, "bounded visible lines");
            assert_eq!(first[0].0, "1");
            assert!(
                first[1].1[1] - first[0].1[1] > 20.0,
                "soft wraps have no repeated number"
            );
            let source = rt.state.text.clone();
            rt.wheel(500.0, 300.0, -460.0);
            rt.frame(0.1);
            assert_ne!(
                labels(&rt),
                first,
                "unfocused scrolling invalidates fragments"
            );
            assert_eq!(rt.state.text, source);
            rt.set_viewport((500.0, 400.0), 2.0);
            rt.frame(0.1);
            let resized = labels(&rt);
            assert!(
                resized.iter().all(|(_, r)| r[1] >= 0.0 && r[1] < 400.0),
                "{resized:?}"
            );
            rt.update(|e, _| {
                e.focused = true;
                e.set_selection(0, 6);
            });
            rt.frame(0.1);
            rt.ime(Ime::Preedit("日😀本".into(), Some((3, 3))));
            rt.frame(0.1);
            assert_eq!(
                rt.state.text, source,
                "composition is not committed by gutter"
            );
            assert_eq!(labels(&rt)[0].0, "1");
            rt.ime(Ime::Commit("値".into()));
            rt.frame(0.1);
            assert!(rt.state.text.starts_with("値 "));
        }
    }

    #[test]
    fn wrapped_preedit_does_not_repeat_line_number() {
        let mut rt = Runtime::new(
            TextEdit::new("SELECT 1"),
            screen,
            (300.0, 300.0),
            Env::new(true, 2.0),
        );
        rt.update(|e, _| {
            e.focused = true;
            e.set_caret(0);
        });
        rt.frame(0.0);
        rt.ime(Ime::Preedit("日本語".repeat(80), None));
        rt.frame(0.1);
        let numbers = labels(&rt);
        assert_eq!(numbers.iter().filter(|(n, _)| n == "1").count(), 1);
        assert_eq!(rt.state.text, "SELECT 1");
    }

    #[test]
    fn headless_sql_gutter_png_and_tree() {
        use rune::tooling::{headless, Args};
        let dir = std::env::temp_dir().join("mydbms-sql-gutter");
        std::fs::create_dir_all(&dir).unwrap();
        for (w, h) in [(900, 620), (1280, 800)] {
            let png = dir.join(format!("{w}x{h}.png"));
            let tree = dir.join(format!("{w}x{h}.json"));
            let args = Args::parse_from(vec![
                "--snap".into(),
                png.to_string_lossy().into_owned(),
                "--tree".into(),
                tree.to_string_lossy().into_owned(),
                "--size".into(),
                format!("{w}x{h}"),
                "--scale".into(),
                "1".into(),
            ]);
            headless(
                rune::App::new(rune::AppSpec::new(
                    "SQL gutter",
                    (w as f32, h as f32),
                    editor,
                    screen,
                ))
                .windowless(),
                args,
            );
            assert!(std::fs::read_to_string(tree)
                .unwrap()
                .contains("sql-line-number-0"));
            assert_eq!(&std::fs::read(png).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        }
    }
}
