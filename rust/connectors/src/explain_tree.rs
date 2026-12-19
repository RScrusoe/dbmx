//! Bounded parser for `MySQL` 8 `EXPLAIN ANALYZE` TREE output.
//!
//! `EXPLAIN ANALYZE` always uses TREE format: `MySQL` rejects both
//! `FORMAT=JSON` and `FORMAT=TRADITIONAL` on an analyzed statement. This module
//! projects the indented `->` lines into the same [`ExplainPlan`] model used by
//! the JSON parser, so the typed FFI record shape is unchanged.
//!
//! The input cell is already bounded by the engine's EXPLAIN preview limit.
//! Parsing stays allocation-light and tolerant: malformed lines are skipped,
//! and no line can grow a string past [`MAX_TREE_TEXT_CHARS`].

use crate::{ExplainPlan, ExplainPlanNode, MAX_EXPLAIN_NODES};

/// Per-string ceiling for an operation or detail label. Even a single
/// pathological line cannot grow a node beyond the preview budget.
const MAX_TREE_TEXT_CHARS: usize = 1_024;

const NODE_ARROW: &str = "->";
const COST_MARKER: &str = "(cost=";
const ACTUAL_MARKER: &str = "(actual time=";

/// One parsed line together with its indentation-derived tree depth.
struct FlatNode {
    depth: usize,
    node: ExplainPlanNode,
}

/// Parses an `EXPLAIN ANALYZE` TREE result into a bounded typed plan.
///
/// Each `->` line is one node. The count of leading spaces selects its depth
/// through a stack of ancestor indents; lines that are not node lines are
/// ignored. Valid text with no recognizable node yields an empty plan, matching
/// the JSON parser's treatment of a valid document with an unexpected shape.
#[must_use]
pub fn parse_explain_tree_plan(tree: &str, analyze: bool) -> ExplainPlan {
    let mut flat: Vec<FlatNode> = Vec::new();
    let mut indents: Vec<usize> = Vec::new();
    let mut next_id: u64 = 1;
    let mut truncated = false;

    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix(NODE_ARROW) else {
            continue;
        };
        let body = rest.trim_start();
        if body.is_empty() {
            continue;
        }
        if flat.len() >= MAX_EXPLAIN_NODES {
            truncated = true;
            break;
        }
        let indent = line.len() - trimmed.len();
        while indents.last().is_some_and(|&ancestor| ancestor >= indent) {
            indents.pop();
        }
        let depth = indents.len();
        indents.push(indent);

        flat.push(FlatNode {
            depth,
            node: node_from_line(next_id, body, analyze),
        });
        next_id += 1;
    }

    let mut position = 0;
    let mut root = build_node(&flat, &mut position, 0);
    // TREE output can carry several top-level branches (unions, for example).
    // Keep every parsed node reachable from the single typed root.
    while position < flat.len() {
        let Some(extra) = build_node(&flat, &mut position, 0) else {
            break;
        };
        if let Some(root) = root.as_mut() {
            root.children.push(extra);
        } else {
            root = Some(extra);
        }
    }
    ExplainPlan {
        root,
        node_count: flat.len(),
        truncated,
        analyze,
    }
}

/// Assembles one subtree from the flat, pre-ordered node list. Returns without
/// consuming a position when the next node is not at the requested depth, so
/// a malformed indentation cannot loop forever.
fn build_node(flat: &[FlatNode], position: &mut usize, depth: usize) -> Option<ExplainPlanNode> {
    let current = flat.get(*position)?;
    if current.depth != depth {
        return None;
    }
    let mut node = current.node.clone();
    *position += 1;
    while let Some(next) = flat.get(*position) {
        let child_depth = next.depth;
        if child_depth <= depth {
            break;
        }
        let Some(child) = build_node(flat, position, child_depth) else {
            break;
        };
        node.children.push(child);
    }
    Some(node)
}

fn node_from_line(id: u64, body: &str, analyze: bool) -> ExplainPlanNode {
    let cost_at = body.find(COST_MARKER);
    let actual_at = body.find(ACTUAL_MARKER);
    let operation_end = cost_at.or(actual_at).unwrap_or(body.len());
    let cost_block = cost_at.map(|at| &body[at..]);
    let actual_block = actual_at.map(|at| &body[at..]);

    ExplainPlanNode {
        id,
        operation: bounded(&body[..operation_end]),
        detail: detail_from(body, analyze),
        estimated_cost: cost_block.and_then(|block| number_after(block, COST_MARKER)),
        estimated_rows: cost_block.and_then(|block| number_after(block, "rows=")),
        actual_rows: analyze
            .then(|| actual_block.and_then(|block| integer_after(block, "rows=")))
            .flatten(),
        actual_time_ms: analyze
            .then(|| actual_block.and_then(actual_time_ms))
            .flatten(),
        children: Vec::new(),
    }
}

/// Reads the first numeric value following `marker`, accepting the dotted
/// decimals and signed exponents `MySQL` uses in cost and row estimates.
fn number_after(text: &str, marker: &str) -> Option<f64> {
    let rest = text.split_once(marker)?.1;
    numeric_token(rest).and_then(|token| token.parse::<f64>().ok())
}

fn integer_after(text: &str, marker: &str) -> Option<u64> {
    let rest = text.split_once(marker)?.1;
    let token = numeric_token(rest)?;
    // Actual row counts are non-negative integers in MySQL TREE output. Do not
    // silently accept a fractional or signed count if a malformed line happens
    // to contain one.
    token.strip_prefix('+').unwrap_or(token).parse::<u64>().ok()
}

/// `actual time=A..B` is reported in milliseconds by `MySQL` TREE output. The
/// model stores milliseconds, so use the second endpoint directly; it is the
/// time to produce all rows for the iterator.
fn actual_time_ms(block: &str) -> Option<f64> {
    let rest = block.split_once("actual time=")?.1;
    let (_, measured) = rest.split_once("..")?;
    numeric_token(measured)?.parse::<f64>().ok()
}

/// Returns the leading numeric token from a metric suffix. `MySQL` normally
/// emits decimal values, but accepting signs and exponents keeps this parser
/// tolerant of valid server/version-specific formatting without consuming the
/// following metric label.
fn numeric_token(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let end = text
        .find(|character: char| {
            !(character.is_ascii_digit() || matches!(character, '.' | '-' | '+' | 'e' | 'E'))
        })
        .unwrap_or(text.len());
    let token = text[..end].trim();
    (!token.is_empty()).then_some(token)
}

fn detail_from(body: &str, analyze: bool) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let mut qualifiers: Vec<String> = Vec::new();
    if lower.contains("using filesort") {
        qualifiers.push("Using filesort".to_owned());
    }
    if lower.contains("using temporary") {
        qualifiers.push("Using temporary".to_owned());
    }
    if let Some(at) = lower.find("join buffer") {
        let tail = body[at + "join buffer".len()..].trim_start();
        let buffer = tail
            .strip_prefix('(')
            .and_then(|rest| rest.split_once(')').map(|(inner, _)| inner))
            .unwrap_or("");
        if buffer.is_empty() {
            qualifiers.push("Using join buffer".to_owned());
        } else {
            qualifiers.push(format!("Using join buffer ({buffer})"));
        }
    }
    if analyze {
        if let Some(actual_at) = body.find(ACTUAL_MARKER) {
            let actual_block = &body[actual_at..];
            if let Some(rows) = number_after(actual_block, "rows=") {
                // MySQL reports actual rows as an average per loop. Keep the
                // typed u64 field for exact integer values, but retain a
                // fractional average in detail instead of dropping it.
                if integer_after(actual_block, "rows=").is_none() {
                    qualifiers.push(format!("actual rows/loop: {rows}"));
                }
            }
            if let Some(loops) = number_after(actual_block, "loops=") {
                qualifiers.push(format!("loops: {loops}"));
            }
        }
    }
    (!qualifiers.is_empty()).then(|| bounded(&qualifiers.join(" · ")))
}

fn bounded(value: &str) -> String {
    value.trim().chars().take(MAX_TREE_TEXT_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_NODE_PLAN: &str = "\
-> Filter: (t3.i > 8)  (cost=1.75 rows=5) (actual time=0.019..0.021 rows=6 loops=1)\
    \n    -> Table scan on t3  (cost=1.75 rows=15) (actual time=0.017..0.019 rows=15 loops=1)";

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("numeric field present");
        assert!(
            (actual - expected).abs() < 0.000_001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn parses_realistic_two_node_tree_plan() {
        let plan = parse_explain_tree_plan(TWO_NODE_PLAN, true);
        assert_eq!(plan.node_count, 2);
        assert!(!plan.truncated);
        assert!(plan.analyze);
        let root = plan.root.expect("root node");
        assert_eq!(root.id, 1);
        assert_eq!(root.operation, "Filter: (t3.i > 8)");
        assert_close(root.estimated_cost, 1.75);
        assert_close(root.estimated_rows, 5.0);
        assert_eq!(root.actual_rows, Some(6));
        assert_close(root.actual_time_ms, 0.021);

        assert_eq!(root.children.len(), 1);
        let child = &root.children[0];
        assert_eq!(child.id, 2);
        assert_eq!(child.operation, "Table scan on t3");
        assert_close(child.estimated_cost, 1.75);
        assert_close(child.estimated_rows, 15.0);
        assert_eq!(child.actual_rows, Some(15));
        assert_close(child.actual_time_ms, 0.019);
        assert!(child.children.is_empty());
    }

    #[test]
    fn indentation_builds_deep_and_sibling_structure() {
        let tree = "\
-> Sort  (cost=2.00 rows=10) (actual time=0.100..0.110 rows=10 loops=1)\
    \n    -> Nested loop inner join  (cost=1.50 rows=10) (actual time=0.010..0.080 rows=10 loops=1)\
    \n        -> Table scan on a  (cost=0.50 rows=5) (actual time=0.002..0.004 rows=5 loops=1)\
    \n        -> Index lookup on b using idx (a.id)  (cost=0.20 rows=2) (actual time=0.001..0.002 rows=2 loops=5)\
    \n    -> Filter: (x > 0)  (cost=0.10 rows=1) (actual time=0.001..0.001 rows=0 loops=1)";
        let plan = parse_explain_tree_plan(tree, true);
        assert_eq!(plan.node_count, 5);
        let root = plan.root.expect("root");
        assert_eq!(root.operation, "Sort");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].operation, "Nested loop inner join");
        assert_eq!(root.children[0].children.len(), 2);
        assert_eq!(root.children[0].children[0].operation, "Table scan on a");
        assert_eq!(
            root.children[0].children[1].operation,
            "Index lookup on b using idx (a.id)"
        );
        assert_eq!(root.children[0].children[1].id, 4);
        assert_eq!(root.children[1].operation, "Filter: (x > 0)");
    }

    #[test]
    fn detail_carries_filesort_temporary_and_join_buffer() {
        let tree = "\
-> Table scan on t  (cost=1.00 rows=3) (actual time=0.001..0.002 rows=3 loops=1) (Using filesort; Using temporary; Using join buffer (hash join))";
        let plan = parse_explain_tree_plan(tree, true);
        let detail = plan.root.expect("root").detail.expect("detail");
        for token in [
            "Using filesort",
            "Using temporary",
            "Using join buffer (hash join)",
        ] {
            assert!(detail.contains(token), "missing {token} in {detail}");
        }
    }

    #[test]
    fn fractional_rows_and_loops_stay_in_analyze_detail() {
        let tree = "-> Index lookup on t using idx (id=1)  (cost=1.00 rows=2) (actual time=0.010..0.020 rows=1.5 loops=3)";
        let analyzed = parse_explain_tree_plan(tree, true);
        let root = analyzed.root.expect("root");
        assert_eq!(root.actual_rows, None);
        let detail = root.detail.expect("analyze detail");
        assert!(detail.contains("actual rows/loop: 1.5"), "detail: {detail}");
        assert!(detail.contains("loops: 3"), "detail: {detail}");

        let planned = parse_explain_tree_plan(tree, false);
        assert!(planned.root.expect("root").detail.is_none());
    }

    #[test]
    fn malformed_and_partial_lines_are_skipped_without_panicking() {
        let tree = "\
garbage without arrow\
    \n->   \
    \n-> Only operation text\
    \n-> Broken cost  (cost=abc rows=xyz) (actual time=A..B rows=Q loops=1)\
    \n-> Missing actual  (cost=1.00 rows=2)\
    \n   -> Indented differently  (cost=2.00 rows=3) (actual time=0.001..0.002 rows=3 loops=1)\
    \n-> (actual time=0.002..0.004 rows=7 loops=1)";
        let plan = parse_explain_tree_plan(tree, true);
        assert_eq!(plan.node_count, 5);
        let root = plan.root.expect("root");
        assert_eq!(root.operation, "Only operation text");
        assert_eq!(root.estimated_cost, None);
        assert_eq!(root.actual_rows, None);
        let broken = &root.children[0];
        assert_eq!(broken.operation, "Broken cost");
        assert_eq!(broken.estimated_cost, None);
        assert_eq!(broken.actual_rows, None);
        assert_eq!(broken.actual_time_ms, None);
        let missing = &root.children[1];
        assert_eq!(missing.operation, "Missing actual");
        assert_eq!(missing.estimated_rows, Some(2.0));
        assert_eq!(missing.actual_rows, None);
        let no_cost = &root.children[2];
        assert_eq!(no_cost.operation, "");
        assert_eq!(no_cost.actual_rows, Some(7));
        assert_close(no_cost.actual_time_ms, 0.004);
    }

    #[test]
    fn empty_and_arrowless_text_yield_empty_plan() {
        for text in ["", "one-time plan\n", "not a plan at all"] {
            let plan = parse_explain_tree_plan(text, true);
            assert!(plan.root.is_none());
            assert_eq!(plan.node_count, 0);
            assert!(!plan.truncated);
        }
    }

    #[test]
    fn planned_tree_omits_analyze_only_metrics() {
        let plan = parse_explain_tree_plan(TWO_NODE_PLAN, false);
        let root = plan.root.expect("root");
        assert_eq!(root.estimated_cost, Some(1.75));
        assert_eq!(root.estimated_rows, Some(5.0));
        assert_eq!(root.actual_rows, None);
        assert_eq!(root.actual_time_ms, None);
        assert_eq!(root.children[0].actual_rows, None);
        assert_eq!(root.children[0].actual_time_ms, None);
    }

    #[test]
    fn actual_time_is_already_milliseconds_and_accepts_exponents() {
        let tree =
            "-> Table scan on t  (cost=1e+1 rows=2e2) (actual time=3.2e-2..4.5e-2 rows=2 loops=1)";
        let root = parse_explain_tree_plan(tree, true).root.expect("root");
        assert_eq!(root.estimated_cost, Some(10.0));
        assert_eq!(root.estimated_rows, Some(200.0));
        assert_eq!(root.actual_rows, Some(2));
        assert_eq!(root.actual_time_ms, Some(0.045));
    }

    #[test]
    fn caps_pathological_node_counts() {
        let mut tree = String::new();
        for _ in 0..(MAX_EXPLAIN_NODES + 20) {
            tree.push_str("-> Node  (cost=1.00 rows=2)\n");
        }
        let plan = parse_explain_tree_plan(&tree, true);
        assert!(plan.truncated);
        assert_eq!(plan.node_count, MAX_EXPLAIN_NODES);
        let mut count = 0;
        let mut stack = vec![plan.root.expect("root")];
        while let Some(node) = stack.pop() {
            count += 1;
            for child in node.children {
                stack.push(child);
            }
        }
        assert_eq!(count, MAX_EXPLAIN_NODES);
    }

    #[test]
    fn bounds_a_pathological_line_without_panicking() {
        let mut tree = String::from("-> ");
        tree.push_str(&"x".repeat(MAX_TREE_TEXT_CHARS + 500));
        tree.push_str("  (cost=1.00 rows=2) (actual time=0.001..0.002 rows=3 loops=1)");
        let plan = parse_explain_tree_plan(&tree, true);
        let root = plan.root.expect("root");
        assert_eq!(root.operation.chars().count(), MAX_TREE_TEXT_CHARS);
        assert_eq!(root.actual_rows, Some(3));
    }
}
