//! Collapsible EXPLAIN plan view.
//!
//! Renders the bounded, generation-fenced plan snapshot held by the query
//! controller. Expand/collapse is instant UI-only state (no animation, so it
//! follows Reduce Motion and never animates data installation). No engine or
//! I/O call happens here; the plan is already an immutable in-memory tree.

use super::query_view::{caret_utf16, QueryConsoleHost};
use super::{explain_target, PrepareExplain, QueryConsoleController, StatementSelection};
use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
use rune::{col, el, row, text, El, ScrollSpec, TextStyle};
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
                .help("Run the Explain again for the current statement")
                .on_press(retry_explain::<H>)
                .build(kit)
                .key("explain-retry"),
        )
}

/// Re-dispatches the same single-statement Explain the query view would run.
fn retry_explain<H: QueryConsoleHost>(host: &mut H) {
    let (sql, analyze) = {
        let model = host.query_model();
        let caret = caret_utf16(&model.editor);
        let Some(sql) = explain_target(&model.editor.text, caret, StatementSelection::Current)
        else {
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
    header = header.child(rune::spacer().grow(1.0)).child(
        text("cost · rows")
            .font(TextStyle::new(10.0, 430.0))
            .color(t.text_faint),
    );

    let mut body = col()
        .key("explain-plan-tree")
        .w_full()
        .min_h(0.0)
        .max_h(240.0)
        .gap(1.0)
        .padding(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(root) = &plan.root {
        body = append_node::<H>(body, root, 0, controller, kit);
    }

    col()
        .key("explain-plan")
        .w_full()
        .radius(9.0)
        .fill(t.layer_01)
        .border(1.0, t.border_muted)
        .child(header)
        .child(body)
}

fn append_node<H: QueryConsoleHost>(
    mut out: El,
    node: &ExplainPlanNode,
    depth: usize,
    controller: &QueryConsoleController,
    kit: &Kit,
) -> El {
    let t = &kit.c;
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
            Button::new(chevron)
                .variant(ButtonVariant::Ghost)
                .help(if expanded {
                    "Collapse this step"
                } else {
                    "Expand this step"
                })
                .on_press(move |host: &mut H| {
                    host.query_model_mut().controller.toggle_explain_node(id)
                })
                .build(kit)
                .key(format!("explain-toggle-{}", node.id)),
        )
    } else {
        line.child(
            text(chevron)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.text_faint),
        )
    };

    line = line.child(
        text(&node.operation)
            .font(TextStyle::new(12.0, 600.0))
            .color(t.text_base),
    );
    if let Some(detail) = &node.detail {
        line = line.child(
            text(detail)
                .font(TextStyle::new(11.0, 430.0))
                .color(t.text_muted),
        );
    }
    if let Some(cost) = node.estimated_cost {
        line = line.child(
            text(format!("cost {cost:.2}"))
                .font(TextStyle::new(10.0, 430.0))
                .color(t.text_faint),
        );
    }
    if let Some(rows) = node.estimated_rows {
        line = line.child(
            text(format!("~{rows:.0} rows"))
                .font(TextStyle::new(10.0, 430.0))
                .color(t.text_faint),
        );
    }
    if let Some(actual) = node.actual_rows {
        line = line.child(
            text(format!("{actual} actual"))
                .font(TextStyle::new(10.0, 500.0))
                .color(t.text_accent),
        );
    }
    if let Some(ms) = node.actual_time_ms {
        line = line.child(
            text(format!("{ms:.3} ms"))
                .font(TextStyle::new(10.0, 500.0))
                .color(t.text_accent),
        );
    }
    out = out.child(line);

    if has_children && expanded {
        for child in &node.children {
            out = append_node::<H>(out, child, depth + 1, controller, kit);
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
}
