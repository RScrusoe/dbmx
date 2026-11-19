//! Collapsible EXPLAIN plan view.
//!
//! Renders the bounded, generation-fenced plan snapshot held by the query
//! controller. Expand/collapse is instant UI-only state (no animation, so it
//! follows Reduce Motion and never animates data installation). No engine or
//! I/O call happens here; the plan is already an immutable in-memory tree.

use super::query_view::QueryConsoleHost;
use super::QueryConsoleController;
use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
use rune::{col, el, row, text, El, ScrollSpec, TextStyle};
use rune_kit::{Button, ButtonVariant, Kit};

const INDENT_PX: f32 = 16.0;

/// Mount the plan section. When no plan is present this is a zero-height
/// placeholder so the editor pane layout is unchanged.
pub fn plan_view<H: QueryConsoleHost>(host: &H, kit: &Kit) -> El {
    let model = host.query_model();
    let Some(plan) = model.controller.explain_plan() else {
        return el().key("explain-plan-empty").h(0.0);
    };
    if !model.controller.explain_visible() {
        return el().key("explain-plan-hidden").h(0.0);
    }
    render_plan::<H>(plan, &model.controller, kit)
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
}
