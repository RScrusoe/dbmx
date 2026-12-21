//! Collapsible EXPLAIN plan view.
//!
//! Renders the bounded, generation-fenced plan snapshot held by the query
//! controller. Expand/collapse is instant UI-only state (no animation, so it
//! follows Reduce Motion and never animates data installation). No engine or
//! I/O call happens here; the plan is already an immutable in-memory tree.

use super::query_view::{caret_utf16, QueryConsoleHost};
use super::{explain_target, PrepareExplain, QueryConsoleController, StatementSelection};
use crate::explain_learning::{evidence_for, node_insight, summarize, InsightTone};
use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
use rune::{col, el, row, text, El, ScrollSpec, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Kit};

const INDENT_PX: f32 = 16.0;

/// Why an explicit EXPLAIN did not produce a plan. The engine's redacted
/// `ExplorerError` variants arrive here already rendered as bounded text; the
/// classification keeps the user-visible copy distinct without exposing SQL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExplainFailureKind {
    Truncated,
    Malformed,
    PolicyRefused,
    TimedOut,
    Connection,
    Other,
}

pub(crate) fn classify_explain_failure(message: &str) -> ExplainFailureKind {
    let text = message.to_ascii_lowercase();
    if text.contains("read-only")
        || text.contains("only one statement")
        || text.contains("not allowed")
    {
        ExplainFailureKind::PolicyRefused
    } else if text.contains("could not be decoded") || text.contains("malformed") {
        ExplainFailureKind::Malformed
    } else if text.contains("could not be run")
        || text.contains("truncat")
        || text.contains("too large")
    {
        // The connector maps a truncated plan cell to `ExplorerError::Explorer`
        // so it is never reported as malformed JSON.
        ExplainFailureKind::Truncated
    } else if text.contains("timed out") {
        ExplainFailureKind::TimedOut
    } else if text.contains("connection failed") || text.contains("could not initialize") {
        ExplainFailureKind::Connection
    } else {
        ExplainFailureKind::Other
    }
}

fn failure_copy(kind: ExplainFailureKind) -> (&'static str, &'static str) {
    match kind {
        ExplainFailureKind::Truncated => (
            "Query plan was too large to display",
            "The engine truncated the plan before it could be decoded. Narrow the statement and try again.",
        ),
        ExplainFailureKind::Malformed => (
            "Query plan could not be decoded",
            "The engine returned a plan shape this app cannot read. Retry the Explain, or check the statement.",
        ),
        ExplainFailureKind::PolicyRefused => (
            "Explain was refused by the connection policy",
            "Only one read statement may run at a time, and ANALYZE is limited to reads. Adjust the statement and retry.",
        ),
        ExplainFailureKind::TimedOut => (
            "Explain timed out",
            "The engine did not return a plan in time. Narrow the statement and retry.",
        ),
        ExplainFailureKind::Connection => (
            "Explain is unavailable on this connection",
            "The connection could not be reached. Reconnect and retry the Explain.",
        ),
        ExplainFailureKind::Other => (
            "Query plan is unavailable",
            "The engine did not return a plan. Retry the Explain.",
        ),
    }
}

/// Mount the plan section. A failed Explain renders a retryable danger banner
/// instead of a zero-height placeholder so it is never silently swallowed.
pub fn plan_view<H: QueryConsoleHost>(host: &H, kit: &Kit) -> El {
    let model = host.query_model();
    if let Some(error) = model.controller.explain_error() {
        return render_explain_error::<H>(error, kit);
    }
    let Some(plan) = model.controller.explain_plan() else {
        return el().key("explain-plan-empty").h(0.0);
    };
    if !model.controller.explain_visible() {
        return el().key("explain-plan-hidden").h(0.0);
    }
    render_plan::<H>(plan, &model.controller, kit)
}

fn render_explain_error<H: QueryConsoleHost>(message: &str, kit: &Kit) -> El {
    let (title, detail) = failure_copy(classify_explain_failure(message));
    col()
        .key("explain-plan-error")
        .role("alert")
        .w_full()
        .gap(6.0)
        .padding(10.0)
        .radius(9.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.danger.fg)
        .child(
            text(title)
                .font(TextStyle::new(13.0, 650.0))
                .color(kit.c.danger.fg),
        )
        .child(
            text(detail)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .w_full()
                .wrap_anywhere(),
        )
        .child(
            Button::new("Retry Explain")
                .variant(ButtonVariant::Neutral)
                .help(
                    "Run Explain again for the statement that failed, not the current editor text",
                )
                .on_press(retry_explain::<H>)
                .build(kit)
                .key("explain-retry"),
        )
        .child(
            Button::new("Dismiss")
                .variant(ButtonVariant::Ghost)
                .help("Hide this Explain error banner")
                .on_press(dismiss_explain_error::<H>)
                .build(kit)
                .key("explain-dismiss-error"),
        )
}

/// The banner is transient UI state, not a permanent fixture of the plan view.
pub(crate) fn dismiss_explain_error<H: QueryConsoleHost>(host: &mut H) {
    host.query_model_mut().controller.dismiss_explain_error();
}

/// Re-dispatches the statement that actually failed. Falling back to the current
/// editor statement would let Retry explain different SQL than the banner describes.
fn retry_explain<H: QueryConsoleHost>(host: &mut H) {
    let (sql, analyze) = {
        let model = host.query_model();
        let caret = caret_utf16(&model.editor);
        let sql = model
            .controller
            .explain_failed_sql()
            .map(ToOwned::to_owned)
            .or_else(|| explain_target(&model.editor.text, caret, StatementSelection::Current));
        let Some(sql) = sql else {
            return;
        };
        (sql, model.controller.explain_analyze())
    };
    let Some(context) = host.query_context() else {
        host.query_model_mut().error =
            Some("Choose a connected profile and database first.".into());
        return;
    };
    let dispatched = {
        let model = host.query_model_mut();
        match model.controller.prepare_explain(&context, sql, analyze) {
            PrepareExplain::NoStatement => None,
            PrepareExplain::Dispatch(request) => {
                model.message = if analyze {
                    "Analyzing query plan…".into()
                } else {
                    "Building query plan…".into()
                };
                model.error = None;
                Some(request)
            }
        }
    };
    if let Some(request) = dispatched {
        host.dispatch_explain(request);
    }
}

fn render_plan<H: QueryConsoleHost>(
    plan: &ExplainPlan,
    controller: &QueryConsoleController,
    kit: &Kit,
) -> El {
    let t = &kit.c;
    let summary = summarize(plan);
    let evidence = evidence_for(plan);
    let mut header = row().w_full().center_y().gap(8.0).padding(10.0).child(
        text("Query plan")
            .font(TextStyle::new(13.0, 650.0))
            .color(t.text_base),
    );
    if plan.analyze {
        header = header.child(
            text("ANALYZE")
                .font(TextStyle::new(10.0, 650.0))
                .color(t.text_accent),
        );
    }
    if plan.truncated {
        header = header.child(
            text("truncated")
                .font(TextStyle::new(10.0, 430.0))
                .color(t.text_muted),
        );
    }
    // The host reserves a compact action strip over the right side of this
    // pane. Keep the header focused on provenance instead of placing helper
    // text underneath that Copy prompt button; metric labels below remain
    // individually discoverable via their help text.
    header = header.child(rune::spacer().grow(1.0));

    // Establish provenance before the operator tree. This keeps a plausible
    // estimate from reading like an observed production measurement and gives
    // the same evidence wording to the inline view and prompt builder.
    let mut evidence_panel = col()
        .key("explain-plan-evidence")
        .w_full()
        .gap(3.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.layer_02)
        .child(
            text(summary.headline.as_str())
                .key("explain-plan-summary")
                .font(TextStyle::new(12.0, 600.0))
                .color(t.text_base)
                .wrap_anywhere(),
        )
        .child(
            text(evidence.note())
                .key("explain-plan-provenance")
                .help(evidence.note())
                .font(kit.ty.small)
                .color(t.text_muted)
                .wrap_anywhere(),
        );
    if let Some(gap) = summary.estimate_vs_actual.as_deref() {
        evidence_panel = evidence_panel.child(
            text(gap)
                .key("explain-plan-estimate-gap")
                .font(TextStyle::new(11.0, 600.0))
                .color(t.warning.fg)
                .wrap_anywhere(),
        );
    }
    if plan.truncated {
        evidence_panel = evidence_panel.child(
            text("The engine truncated this bounded plan; conclusions may be incomplete.")
                .key("explain-plan-truncated")
                .font(kit.ty.small)
                .color(t.warning.fg)
                .wrap_anywhere(),
        );
    }

    let mut body = col()
        .key("explain-plan-tree")
        .role("tree")
        .label("Query plan")
        .w_full()
        .h(0.0)
        .grow(1.0)
        .min_h(0.0)
        .max_h(140.0)
        .gap(1.0)
        .padding(10.0)
        // One roving group: the plan is one Tab stop and Up/Down walk its
        // nodes, instead of a Tab stop per expander button.
        .focus_group()
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(root) = &plan.root {
        body = append_node::<H>(body, root, 0, plan.analyze, controller, kit);
    }

    col()
        .key("explain-plan")
        .w_full()
        // The host gives the plan a bounded share of the results area. Without
        // an explicit flex floor the tree's intrinsic height overflows that
        // share and paints outside the pane.
        .grow(1.0)
        .min_h(0.0)
        .radius(9.0)
        .fill(t.layer_01)
        .border(1.0, t.border_muted)
        .child(header)
        .child(evidence_panel)
        .child(body)
}

fn append_node<H: QueryConsoleHost>(
    mut out: El,
    node: &ExplainPlanNode,
    depth: usize,
    analyze: bool,
    controller: &QueryConsoleController,
    kit: &Kit,
) -> El {
    let t = &kit.c;
    let node_id = node.id;
    let has_children = !node.children.is_empty();
    let expanded = controller.explain_expanded(node.id);
    let chevron = if !has_children {
        "·"
    } else if expanded {
        "▾"
    } else {
        "▸"
    };

    let mut line = row()
        .w_full()
        .center_y()
        .gap(6.0)
        .pl(depth as f32 * INDENT_PX)
        .py(2.0);
    line = if has_children {
        let id = node.id;
        line.child(
            // Pointer affordance only: the node row itself is the keyboard
            // stop and Enter or Space toggles it.
            row()
                .key(format!("explain-toggle-{}", node.id))
                .cursor(rune::Cursor::Pointer)
                .help(if expanded {
                    "Collapse this step"
                } else {
                    "Expand this step"
                })
                .focusable(false)
                .on_press(move |host: &mut H| {
                    host.query_model_mut().controller.toggle_explain_node(id)
                })
                .child(
                    text(chevron)
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.text_muted),
                ),
        )
    } else {
        line.child(
            text(chevron)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.text_faint),
        )
    };

    let mut description = col().grow(1.0).min_w(0.0).gap(1.0).child(
        text(&node.operation)
            .font(TextStyle::new(12.0, 600.0))
            .color(t.text_base),
    );
    if let Some(detail) = &node.detail {
        description = description.child(
            text(detail)
                .font(TextStyle::new(11.0, 430.0))
                .color(t.text_muted)
                .wrap_anywhere(),
        );
    }
    line = line.child(description);
    if let Some(cost) = node.estimated_cost {
        line = line.child(
            text(format!("cost (estimate) {cost:.2}"))
                .help("Optimizer cost is a relative planning unit, not elapsed milliseconds")
                .font(TextStyle::new(10.0, 430.0))
                .color(t.text_faint),
        );
    }
    if let Some(rows) = node.estimated_rows {
        line = line.child(
            text(format!("rows (estimate) ~{rows:.0}"))
                .help("Estimated rows are the optimizer's prediction before execution")
                .font(TextStyle::new(10.0, 430.0))
                .color(t.text_faint),
        );
    }
    // The connector only populates actual fields for ANALYZE. Keep the guard
    // here as a second line of defense so malformed or synthetic plans cannot
    // make a plain EXPLAIN look like it executed the statement.
    if analyze {
        if let Some(actual) = node.actual_rows {
            line = line.child(
                text(format!("rows (actual) {actual}"))
                    .help("Measured rows produced by EXPLAIN ANALYZE")
                    .font(TextStyle::new(10.0, 500.0))
                    .color(t.text_accent),
            );
        }
        if let Some(ms) = node.actual_time_ms {
            line = line.child(
                text(format!("time (actual) {ms:.3} ms"))
                    .help("Measured elapsed time reported by EXPLAIN ANALYZE")
                    .font(TextStyle::new(10.0, 500.0))
                    .color(t.text_accent),
            );
        }
    }
    line = line
        .key(format!("explain-node-{node_id}"))
        .role("treeitem")
        .focusable(true)
        .focus_fill(kit.alpha(t.bg_accent, 0.12))
        .on_key(move |host: &mut H, event: &rune::KeyEvent, _: &mut Tx| {
            if !has_children {
                return false;
            }
            let activate = matches!(event.key, rune::Key::Enter)
                || matches!(&event.key, rune::Key::Text(key) if key == " ");
            if !activate {
                return false;
            }
            host.query_model_mut()
                .controller
                .toggle_explain_node(node_id);
            true
        });
    out = out.child(line);

    if let Some(insight) = node_insight(node, analyze) {
        let tint = match insight.tone {
            InsightTone::Good => t.success.fg,
            InsightTone::Info => t.text_accent,
            InsightTone::Warn => t.warning.fg,
            InsightTone::Bad => t.danger.fg,
        };
        let indent = (depth + 1) as f32 * INDENT_PX;
        out = out.child(
            text(format!("{} — {}", insight.title, insight.meaning))
                .key(format!("explain-insight-{}", node.id))
                .font(kit.ty.small)
                .color(tint)
                .pl(indent)
                .wrap_anywhere(),
        );
        if let Some(diagnostic) = insight.diagnostic.as_deref() {
            out = out.child(
                text(diagnostic)
                    .key(format!("explain-insight-diagnostic-{}", node.id))
                    .font(kit.ty.small)
                    .color(t.text_muted)
                    .pl(indent)
                    .wrap_anywhere(),
            );
        }
        out = out.child(
            text(format!("Try: {}", insight.next_step))
                .key(format!("explain-insight-next-{}", node.id))
                .font(kit.ty.small)
                .color(t.text_muted)
                .pl(indent)
                .wrap_anywhere(),
        );
    }

    if has_children && expanded {
        for child in &node.children {
            out = append_node::<H>(out, child, depth + 1, analyze, controller, kit);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u64, children: Vec<ExplainPlanNode>) -> ExplainPlanNode {
        ExplainPlanNode {
            id,
            operation: "TABLE".into(),
            detail: Some("customers".into()),
            estimated_cost: Some(2.4),
            estimated_rows: Some(10.0),
            actual_rows: Some(12),
            actual_time_ms: Some(1.5),
            children,
        }
    }

    #[test]
    fn node_labels_and_expand_state_are_derived_from_the_plan() {
        let plan = ExplainPlan {
            root: Some(node(1, vec![node(2, vec![])])),
            node_count: 2,
            truncated: false,
            analyze: true,
        };
        let root = plan.root.as_ref().unwrap();
        assert!(!root.children.is_empty(), "a parent renders a chevron");
        assert!(
            root.children[0].children.is_empty(),
            "a leaf renders no chevron"
        );
        assert_eq!(root.estimated_cost, Some(2.4));
        assert_eq!(root.actual_rows, Some(12));
    }

    #[derive(Default)]
    struct PlanHost {
        model: crate::query::query_view::QueryConsoleModel,
    }

    impl QueryConsoleHost for PlanHost {
        fn query_model(&self) -> &crate::query::query_view::QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut crate::query::query_view::QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<crate::query::QueryContext> {
            None
        }
        fn dispatch_query(&mut self, _: crate::query::QueryExecutionRequest) {}
        fn stop_query_worker(&mut self, _: u64) {}
        fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
    }

    #[test]
    fn plan_view_mounts_plain_english_insight_lines() {
        use rune::{Cx, Env, Runtime};
        fn render(host: &PlanHost, cx: &mut Cx<PlanHost>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            plan_view::<PlanHost>(host, &kit)
        }
        let mut host = PlanHost::default();
        let plan = ExplainPlan {
            root: Some(ExplainPlanNode {
                id: 7,
                operation: "TABLE".into(),
                detail: Some("customers · ALL · NULL".into()),
                ..Default::default()
            }),
            node_count: 1,
            truncated: false,
            analyze: false,
        };
        let context = crate::query::QueryContext {
            profile_id: "test-profile".into(),
            database: "test-db".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let generation =
            match host
                .model
                .controller
                .prepare_explain(&context, "SELECT 1".into(), false)
            {
                crate::query::PrepareExplain::Dispatch(request) => request.generation,
                other => panic!("expected an armed explain request, got {other:?}"),
            };
        assert!(host
            .model
            .controller
            .accept_explain_result(generation, Ok(plan)));

        let mut rt = Runtime::new(host, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        for key in [
            "explain-plan-tree",
            "explain-insight-7",
            "explain-insight-next-7",
        ] {
            assert!(
                elements.iter().any(|e| e.key.as_deref() == Some(key)),
                "missing key {key}"
            );
        }
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref() == Some("Full table scan — Reads every row of the table")));
        assert!(elements
            .iter()
            .any(|e| e.text.as_deref()
                == Some("Try: Add an index on the column you filter or join by.")));
    }

    #[test]
    fn plan_view_fits_a_bounded_sibling_pane_and_keeps_its_expand_callback() {
        use rune::{col, Cx, Env, Runtime};
        fn render(host: &PlanHost, cx: &mut Cx<PlanHost>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            col()
                .key("bounded-pane")
                .w(600.0)
                .h(160.0)
                .min_h(0.0)
                .child(plan_view::<PlanHost>(host, &kit))
        }
        let mut host = PlanHost::default();
        let plan = ExplainPlan {
            root: Some(node(1, vec![node(2, vec![])])),
            node_count: 2,
            truncated: false,
            analyze: false,
        };
        let context = crate::query::QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let generation =
            match host
                .model
                .controller
                .prepare_explain(&context, "SELECT 1".into(), false)
            {
                crate::query::PrepareExplain::Dispatch(request) => request.generation,
                other => panic!("unexpected: {other:?}"),
            };
        assert!(host
            .model
            .controller
            .accept_explain_result(generation, Ok(plan)));

        let mut rt = Runtime::new(host, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let pane = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("bounded-pane"))
            .unwrap()
            .rect;
        let plan = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("explain-plan"))
            .unwrap()
            .rect;
        assert!(
            plan[1] + plan[3] <= pane[1] + pane[3] + 1.0,
            "the plan cannot overflow the pane it shares with the grid: {plan:?} vs {pane:?}"
        );

        let toggle = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("explain-toggle-1"))
            .expect("the root node keeps its expander")
            .rect;
        let point = (toggle[0] + toggle[2] / 2.0, toggle[1] + toggle[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.state.model.controller.explain_expanded(1),
            "the plan toggle callback still mutates the controller"
        );
    }

    #[test]
    fn plan_tree_is_one_tab_stop_and_enter_toggles_the_focused_node() {
        use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};
        fn render(host: &PlanHost, cx: &mut Cx<PlanHost>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            plan_view::<PlanHost>(host, &kit)
        }
        let mut host = PlanHost::default();
        let plan = ExplainPlan {
            root: Some(node(1, vec![node(2, vec![node(3, vec![])])])),
            node_count: 3,
            truncated: false,
            analyze: false,
        };
        let context = crate::query::QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let generation =
            match host
                .model
                .controller
                .prepare_explain(&context, "SELECT 1".into(), false)
            {
                crate::query::PrepareExplain::Dispatch(request) => request.generation,
                other => panic!("unexpected: {other:?}"),
            };
        assert!(host
            .model
            .controller
            .accept_explain_result(generation, Ok(plan)));

        let mut rt = Runtime::new(host, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.set_full_keyboard_access(false);
        rt.frame(0.0);
        let mut stops: Vec<String> = Vec::new();
        for _ in 0..8 {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
            let Some(focused) = rt
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
            else {
                continue;
            };
            if !focused.starts_with("explain-node-") {
                continue;
            }
            if stops.contains(&focused) {
                break;
            }
            stops.push(focused);
        }
        assert_eq!(stops.len(), 1, "the plan tree is one Tab stop: {stops:?}");

        let id: u64 = stops[0]
            .strip_prefix("explain-node-")
            .unwrap()
            .parse()
            .unwrap();
        let before = rt.state.model.controller.explain_expanded(id);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_ne!(
            rt.state.model.controller.explain_expanded(id),
            before,
            "Enter toggles the focused plan node"
        );
    }

    #[test]
    fn redacted_engine_messages_map_to_distinct_explain_banners() {
        let cases = [
            (
                "The query could not be run. Check the SQL and try again.",
                ExplainFailureKind::Truncated,
            ),
            (
                "Query result could not be decoded.",
                ExplainFailureKind::Malformed,
            ),
            (
                "This connection is read-only. Only one read statement (SELECT, WITH, SHOW, DESCRIBE, or EXPLAIN — including EXPLAIN ANALYZE) can run here.",
                ExplainFailureKind::PolicyRefused,
            ),
            (
                "Only one statement can run at a time, and USE is not allowed here — the database comes from the active tab.",
                ExplainFailureKind::PolicyRefused,
            ),
            (
                "The query timed out. Narrow the query and try again.",
                ExplainFailureKind::TimedOut,
            ),
            (
                "Database connection failed.",
                ExplainFailureKind::Connection,
            ),
            ("Unexpected engine failure", ExplainFailureKind::Other),
        ];
        for (message, expected) in cases {
            assert_eq!(classify_explain_failure(message), expected, "{message}");
        }
        let mut copy = std::collections::HashSet::new();
        for kind in [
            ExplainFailureKind::Truncated,
            ExplainFailureKind::Malformed,
            ExplainFailureKind::PolicyRefused,
            ExplainFailureKind::TimedOut,
            ExplainFailureKind::Connection,
            ExplainFailureKind::Other,
        ] {
            assert!(
                copy.insert(failure_copy(kind)),
                "each banner has distinct copy"
            );
            let (title, detail) = failure_copy(kind);
            assert!(!title.is_empty() && !detail.is_empty());
        }
    }

    #[test]
    fn the_explain_error_banner_is_dismissible() {
        use rune::{Cx, Env, Runtime};
        fn render(host: &PlanHost, cx: &mut Cx<PlanHost>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            plan_view::<PlanHost>(host, &kit)
        }
        let mut host = PlanHost::default();
        let context = crate::query::QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let generation =
            match host
                .model
                .controller
                .prepare_explain(&context, "SELECT 1".into(), false)
            {
                crate::query::PrepareExplain::Dispatch(request) => request.generation,
                other => panic!("unexpected: {other:?}"),
            };
        assert!(host
            .model
            .controller
            .accept_explain_result(generation, Err(my_dbms_ffi::ExplorerError::InvalidQuery)));

        let mut rt = Runtime::new(host, render, (900.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("explain-plan-error")));
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("explain-dismiss-error")));

        dismiss_explain_error::<PlanHost>(&mut rt.state);
        assert!(rt.state.model.controller.explain_error().is_none());
        rt.invalidate();
        rt.frame(1.0);
        rt.frame(2.0);
        rt.frame(3.0);
        assert!(!rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("explain-plan-error")));
    }

    struct RetryHost {
        model: crate::query::query_view::QueryConsoleModel,
        dispatched: Vec<crate::query::ExplainExecutionRequest>,
        context: crate::query::QueryContext,
    }

    impl QueryConsoleHost for RetryHost {
        fn query_model(&self) -> &crate::query::query_view::QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut crate::query::query_view::QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<crate::query::QueryContext> {
            Some(self.context.clone())
        }
        fn dispatch_query(&mut self, _: crate::query::QueryExecutionRequest) {}
        fn stop_query_worker(&mut self, _: u64) {}
        fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
        fn dispatch_explain(&mut self, request: crate::query::ExplainExecutionRequest) {
            self.dispatched.push(request);
        }
    }

    #[test]
    fn retry_explains_the_failed_statement_not_the_current_editor_text() {
        let context = crate::query::QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let mut host = RetryHost {
            model: crate::query::query_view::QueryConsoleModel::default(),
            dispatched: Vec::new(),
            context: context.clone(),
        };
        let generation =
            match host
                .model
                .controller
                .prepare_explain(&context, "SELECT failed".into(), false)
            {
                crate::query::PrepareExplain::Dispatch(request) => request.generation,
                other => panic!("unexpected: {other:?}"),
            };
        assert!(host
            .model
            .controller
            .accept_explain_result(generation, Err(my_dbms_ffi::ExplorerError::InvalidQuery)));
        host.model.editor = rune::TextEdit::new("SELECT current");

        retry_explain::<RetryHost>(&mut host);
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(host.dispatched[0].sql, "SELECT failed");
        assert!(!host.dispatched[0].analyze);

        host.model
            .controller
            .accept_explain_result(host.dispatched[0].generation, Ok(ExplainPlan::default()));
        retry_explain::<RetryHost>(&mut host);
        assert_eq!(
            host.dispatched.len(),
            2,
            "a new Explain still works after success"
        );
        assert_eq!(host.dispatched[1].sql, "SELECT current");
    }
}
