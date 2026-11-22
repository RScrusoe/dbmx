//! Pure, testable interpretation of the bounded EXPLAIN plan model.
//!
//! `ExplainPlan` and `ExplainPlanNode` are defined in `my-dbms-connectors` and
//! re-exported unchanged by `my-dbms-ffi`, this crate's Rust dependency, so the
//! types accepted here are exactly the connector types.
//!
//! The typed API is consumed by UI modules wired up separately, so it is not
//! referenced from `main` in every build of this crate yet.
#![allow(dead_code)]

use my_dbms_ffi::{ExplainPlan, ExplainPlanNode};
use std::collections::BTreeSet;

const MAX_TEXT: usize = 160;
const MAX_SUMMARY_NODES: usize = 4096;
const MAX_GLOSSARY: usize = 6;

/// Presentation intent of an insight.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsightTone {
    Good,
    Info,
    Warn,
    Bad,
}

/// One beginner-friendly observation about a single plan node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanInsight {
    pub title: String,
    pub meaning: String,
    pub next_step: String,
    pub tone: InsightTone,
}

/// Whole-plan counts plus a short estimate-versus-actual note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSummary {
    pub headline: String,
    pub table_count: usize,
    pub full_scans: usize,
    pub warning_count: usize,
    pub estimate_vs_actual: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Signal {
    FullScan,
    NoKey,
    HashJoin,
    Temporary,
    Filesort,
    LowFiltered,
    EstimateGap,
    IndexScan,
    GoodLookup,
}

fn clamp(text: String) -> String {
    let mut count = 0usize;
    let mut cut = text.len();
    for (idx, _) in text.char_indices() {
        if count == MAX_TEXT {
            cut = idx;
            break;
        }
        count += 1;
    }
    if count <= MAX_TEXT {
        text
    } else {
        text[..cut].to_owned()
    }
}

fn node_text(node: &ExplainPlanNode) -> String {
    let mut text = node.operation.clone();
    text.push(' ');
    if let Some(detail) = &node.detail {
        text.push_str(detail);
    }
    text.to_ascii_lowercase()
}

fn has_token(text: &str, token: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|part| part == token)
}

fn full_scan(text: &str) -> bool {
    text.contains("table scan") || text.contains("full scan") || has_token(text, "all")
}

fn no_key(text: &str) -> bool {
    text.contains("key: none")
        || text.contains("key=none")
        || text.contains("key: null")
        || text.contains("key=null")
        || text.contains("no index")
        || text.contains("no keys")
        || text.contains("no key")
        || text.contains("possible keys: none")
        || text.contains("possible keys=none")
        || text.contains("without index")
        || text.contains("· null")
}

fn index_scan(text: &str) -> bool {
    text.contains("index scan") || has_token(text, "index")
}

fn good_lookup(text: &str) -> bool {
    ["range", "ref", "eq_ref", "const", "system", "primary"]
        .iter()
        .any(|token| has_token(text, token))
        || text.contains("index range scan")
        || text.contains("point lookup")
}

fn hash_join(text: &str) -> bool {
    text.contains("hash join") || text.contains("join buffer")
}

fn temporary(text: &str) -> bool {
    text.contains("temporary")
}

fn filesort(text: &str) -> bool {
    text.contains("filesort")
}

fn filtered_value(text: &str) -> Option<f64> {
    for (idx, _) in text.match_indices("filtered") {
        if idx > 0 && text.as_bytes()[idx - 1].is_ascii_alphanumeric() {
            continue;
        }
        let rest = &text[idx + "filtered".len()..];
        let mut number = String::new();
        for ch in rest.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                number.push(ch);
            } else if !number.is_empty() {
                break;
            }
        }
        if let Ok(value) = number.parse::<f64>() {
            return Some(value);
        }
    }
    None
}

fn format_ratio(value: f64) -> String {
    if value >= 10.0 {
        format!("{}×", value.round() as u64)
    } else {
        format!("{:.1}×", (value * 10.0).round() / 10.0)
    }
}

fn estimate_gap(node: &ExplainPlanNode, analyze: bool) -> Option<String> {
    if !analyze {
        return None;
    }
    let (estimated, actual) = match (node.estimated_rows, node.actual_rows) {
        (Some(estimated), Some(actual)) if estimated > 0.0 && actual > 0 => {
            (estimated, actual as f64)
        }
        _ => return None,
    };
    let ratio = actual / estimated;
    if ratio >= 5.0 || ratio <= 0.2 {
        let off_by = if ratio >= 5.0 { ratio } else { 1.0 / ratio };
        Some(format_ratio(off_by))
    } else {
        None
    }
}

fn zero_actual_note(node: &ExplainPlanNode, analyze: bool) -> Option<String> {
    if !analyze {
        return None;
    }
    match (node.estimated_rows, node.actual_rows) {
        (Some(estimated), Some(0)) if estimated >= 100.0 => Some(clamp(format!(
            "estimate {} vs actual 0",
            compact_number(estimated)
        ))),
        _ => None,
    }
}

fn classify(node: &ExplainPlanNode, analyze: bool) -> Option<(Signal, Option<String>)> {
    let text = node_text(node);
    if full_scan(&text) {
        return Some((Signal::FullScan, None));
    }
    if no_key(&text) {
        return Some((Signal::NoKey, None));
    }
    if hash_join(&text) {
        return Some((Signal::HashJoin, None));
    }
    if temporary(&text) {
        return Some((Signal::Temporary, None));
    }
    if filesort(&text) {
        return Some((Signal::Filesort, None));
    }
    if let Some(value) = filtered_value(&text) {
        if value < 50.0 {
            return Some((Signal::LowFiltered, Some(compact_number(value))));
        }
    }
    if let Some(gap) = estimate_gap(node, analyze) {
        return Some((Signal::EstimateGap, Some(gap)));
    }
    if index_scan(&text) {
        return Some((Signal::IndexScan, None));
    }
    if good_lookup(&text) {
        return Some((Signal::GoodLookup, None));
    }
    None
}

fn tone_of(signal: Signal) -> InsightTone {
    match signal {
        Signal::FullScan | Signal::NoKey => InsightTone::Bad,
        Signal::HashJoin
        | Signal::Temporary
        | Signal::Filesort
        | Signal::EstimateGap
        | Signal::IndexScan => InsightTone::Warn,
        Signal::LowFiltered => InsightTone::Info,
        Signal::GoodLookup => InsightTone::Good,
    }
}

fn insight_for(signal: Signal, gap: Option<&str>) -> PlanInsight {
    let (title, meaning, next_step, tone) = match signal {
        Signal::FullScan => (
            "Full table scan",
            "Reads every row of the table".to_owned(),
            "Add an index on the column you filter or join by.".to_owned(),
            InsightTone::Bad,
        ),
        Signal::NoKey => (
            "No index chosen",
            "No index was used, so rows are checked one by one".to_owned(),
            "Index the filtered column; run ANALYZE TABLE if stats are stale.".to_owned(),
            InsightTone::Bad,
        ),
        Signal::HashJoin => (
            "Hash join / join buffer",
            "The join runs without a usable index on the join key".to_owned(),
            "Index the inner join key.".to_owned(),
            InsightTone::Warn,
        ),
        Signal::Temporary => (
            "Temporary table",
            "A temporary result set is built for GROUP BY, ORDER BY or DISTINCT".to_owned(),
            "Add a composite index matching the grouping and ordering columns.".to_owned(),
            InsightTone::Warn,
        ),
        Signal::Filesort => (
            "Filesort",
            "An extra sort pass is needed after the rows are read".to_owned(),
            "Align ORDER BY with an index, or add a composite index.".to_owned(),
            InsightTone::Warn,
        ),
        Signal::LowFiltered => (
            "Selective filter",
            gap.map_or(
                "A selective condition is expected to pass few scanned rows".to_owned(),
                |value| {
                    format!("About {value}% of scanned rows are expected to pass this condition")
                },
            ),
            "If this table is also fully scanned, index the filtered column; otherwise no action."
                .to_owned(),
            InsightTone::Info,
        ),
        Signal::EstimateGap => (
            "Estimate gap",
            gap.map_or(
                "MySQL's estimate differs sharply from the measured rows".to_owned(),
                |off| format!("MySQL's estimate was {} off", off),
            ),
            "ANALYZE TABLE / check skew.".to_owned(),
            InsightTone::Warn,
        ),
        Signal::IndexScan => (
            "Full index scan",
            "The whole index is scanned instead of only the matching rows".to_owned(),
            "Narrow the range with a more selective index or condition.".to_owned(),
            InsightTone::Warn,
        ),
        Signal::GoodLookup => (
            "Index lookup",
            "An index jumps straight to the matching rows".to_owned(),
            "No action needed; this is an efficient access path.".to_owned(),
            InsightTone::Good,
        ),
    };
    PlanInsight {
        title: clamp(title.to_owned()),
        meaning: clamp(meaning),
        next_step: clamp(next_step),
        tone,
    }
}

/// Returns the single highest-priority insight for one node, or `None` when
/// nothing is recognized. ANALYZE-only fields are used only when `analyze`.
pub fn node_insight(node: &ExplainPlanNode, analyze: bool) -> Option<PlanInsight> {
    classify(node, analyze).map(|(signal, gap)| insight_for(signal, gap.as_deref()))
}

fn for_each_node<F: FnMut(&ExplainPlanNode)>(plan: &ExplainPlan, mut visit: F) {
    let mut stack: Vec<&ExplainPlanNode> = Vec::new();
    if let Some(root) = &plan.root {
        stack.push(root);
    }
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        if visited >= MAX_SUMMARY_NODES {
            break;
        }
        visited += 1;
        visit(node);
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
}

fn is_table_name(value: &str) -> bool {
    let value = value.trim().trim_matches('`');
    if value.len() < 2 {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    const NOT_TABLES: [&str; 20] = [
        "all", "index", "null", "none", "range", "ref", "eq_ref", "const", "system", "primary",
        "using", "where", "table", "query", "rows", "cost", "join", "hash", "buffer", "key",
    ];
    if NOT_TABLES.contains(&lower.as_str()) {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '`'))
}

fn collect_tables(node: &ExplainPlanNode, tables: &mut BTreeSet<String>) {
    if let Some(detail) = &node.detail {
        if let Some(first) = detail.split('·').next() {
            if let Some(name) =
                is_table_name(first).then(|| first.trim().trim_matches('`').to_owned())
            {
                tables.insert(name.to_ascii_lowercase());
            }
        }
    }
    let text = node_text(node);
    for part in text.split(" on ").skip(1) {
        let word: String = part
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '`'))
            .collect();
        if let Some(name) = is_table_name(&word).then(|| word.trim_matches('`').to_owned()) {
            tables.insert(name.to_ascii_lowercase());
        }
    }
}

fn compact_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as u64)
    } else {
        format!("{:.1}", value)
    }
}

fn estimate_summary(node: &ExplainPlanNode, gap: &str) -> String {
    let estimated = node
        .estimated_rows
        .map(compact_number)
        .unwrap_or_else(|| "?".to_owned());
    let actual = node
        .actual_rows
        .map(|rows| rows.to_string())
        .unwrap_or_else(|| "?".to_owned());
    clamp(format!(
        "estimate {} vs actual {} ({} off)",
        estimated, actual, gap
    ))
}

/// Whole-plan summary. Uses an explicit stack so very deep trees cannot
/// overflow the call stack, and caps the number of visited nodes.
pub fn summarize(plan: &ExplainPlan) -> PlanSummary {
    let mut tables: BTreeSet<String> = BTreeSet::new();
    let mut full_scans = 0usize;
    let mut warnings = 0usize;
    let mut estimate: Option<String> = None;

    for_each_node(plan, |node| {
        collect_tables(node, &mut tables);
        if estimate.is_none() {
            if let Some(gap) = estimate_gap(node, plan.analyze) {
                estimate = Some(estimate_summary(node, gap.as_str()));
            } else if let Some(note) = zero_actual_note(node, plan.analyze) {
                estimate = Some(note);
            }
        }
        if let Some((signal, _gap)) = classify(node, plan.analyze) {
            if signal == Signal::FullScan {
                full_scans += 1;
            } else if matches!(tone_of(signal), InsightTone::Warn | InsightTone::Bad) {
                warnings += 1;
            }
        }
    });

    let table_count = tables.len();
    let headline = format!(
        "{} table{} · {} full scan{} · {} warning{}",
        table_count,
        if table_count == 1 { "" } else { "s" },
        full_scans,
        if full_scans == 1 { "" } else { "s" },
        warnings,
        if warnings == 1 { "" } else { "s" },
    );

    PlanSummary {
        headline: clamp(headline),
        table_count,
        full_scans,
        warning_count: warnings,
        estimate_vs_actual: estimate,
    }
}

fn glossary_entry(signal: Signal) -> (String, String) {
    let entry = match signal {
        Signal::FullScan => (
            "Full scan",
            "MySQL reads every row of the table because no usable index was chosen.",
        ),
        Signal::NoKey => (
            "No key",
            "No index was selected for this table, so the rows are inspected one by one.",
        ),
        Signal::HashJoin => (
            "Hash join / join buffer",
            "Rows are joined in memory because the join key has no usable index.",
        ),
        Signal::Temporary => (
            "Temporary table",
            "MySQL builds a temporary result set for GROUP BY, DISTINCT, or ORDER BY.",
        ),
        Signal::Filesort => (
            "Filesort",
            "An extra pass sorts the rows because they do not arrive in index order.",
        ),
        Signal::LowFiltered => (
            "Filtered",
            "The estimated share of scanned rows that survive the WHERE conditions.",
        ),
        Signal::EstimateGap => (
            "Estimate gap",
            "The optimizer's row estimate differs sharply from EXPLAIN ANALYZE's measurement.",
        ),
        Signal::IndexScan => (
            "Index scan",
            "MySQL walks the whole index instead of only the matching range.",
        ),
        Signal::GoodLookup => (
            "Range / ref lookup",
            "MySQL uses an index to jump directly to the matching rows.",
        ),
    };
    (entry.0.to_owned(), entry.1.to_owned())
}

/// Up to six plain-English glossary entries, only for signals present in the
/// plan, emitted in a stable priority order.
pub fn glossary(plan: &ExplainPlan) -> Vec<(String, String)> {
    let mut present: BTreeSet<Signal> = BTreeSet::new();
    for_each_node(plan, |node| {
        if let Some((signal, _)) = classify(node, plan.analyze) {
            present.insert(signal);
        }
    });

    let order = [
        Signal::FullScan,
        Signal::NoKey,
        Signal::HashJoin,
        Signal::Temporary,
        Signal::Filesort,
        Signal::LowFiltered,
        Signal::EstimateGap,
        Signal::IndexScan,
        Signal::GoodLookup,
    ];
    let mut out = Vec::new();
    for signal in order {
        if out.len() >= MAX_GLOSSARY {
            break;
        }
        if present.contains(&signal) {
            out.push(glossary_entry(signal));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(operation: &str, detail: Option<&str>) -> ExplainPlanNode {
        ExplainPlanNode {
            id: 1,
            operation: operation.to_owned(),
            detail: detail.map(str::to_owned),
            ..Default::default()
        }
    }

    fn with_rows(
        mut n: ExplainPlanNode,
        estimated: Option<f64>,
        actual: Option<u64>,
    ) -> ExplainPlanNode {
        n.estimated_rows = estimated;
        n.actual_rows = actual;
        n
    }

    #[test]
    fn full_scan_signal() {
        let insight =
            node_insight(&node("TABLE", Some("customers · ALL · NULL · 1")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Bad);
        assert!(insight.title.to_ascii_lowercase().contains("full"));
        assert!(insight.meaning.contains("every row"));
        assert!(insight.next_step.contains("index"));
    }

    #[test]
    fn full_scan_phrase_signal() {
        let insight = node_insight(&node("TABLE SCAN", Some("orders")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Bad);
    }

    #[test]
    fn index_scan_signal() {
        let insight =
            node_insight(&node("TABLE", Some("orders · index · idx_orders")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Warn);
        assert!(insight.title.to_ascii_lowercase().contains("index"));
        assert!(insight.meaning.contains("whole index") || insight.meaning.contains("index"));
    }

    #[test]
    fn range_ref_lookup_signal() {
        for detail in [
            "orders · ref · idx_orders",
            "orders · range · idx_date",
            "orders · const · PRIMARY",
        ] {
            let insight = node_insight(&node("TABLE", Some(detail)), false).unwrap();
            assert_eq!(insight.tone, InsightTone::Good, "detail: {detail}");
        }
    }

    #[test]
    fn no_key_signal() {
        for detail in [
            "orders · key: none",
            "orders · key=NULL",
            "orders · no index was used",
        ] {
            let insight = node_insight(&node("TABLE", Some(detail)), false).unwrap();
            assert_eq!(insight.tone, InsightTone::Bad, "detail: {detail}");
            assert!(insight.next_step.contains("ANALYZE TABLE"));
        }
    }

    #[test]
    fn connector_key_none_detail_yields_no_index_insight() {
        // Detail exactly as produced by the connector's `describe_explain_node`
        // for a JSON node whose `key` is null while `access_type` is present.
        let insight =
            node_insight(&node("TABLE", Some("orders · ref · key: none")), false).unwrap();
        assert_eq!(insight.title, "No index chosen");
        assert_eq!(insight.tone, InsightTone::Bad);
    }

    #[test]
    fn low_filtered_signal() {
        let insight = node_insight(&node("TABLE", Some("orders · filtered: 8.5%")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Info);
        assert_eq!(insight.title, "Selective filter");
        assert!(insight
            .meaning
            .contains("About 8.5% of scanned rows are expected to pass this condition"));
        assert!(insight.next_step.contains("otherwise no action"));

        let high = node_insight(
            &node("TABLE", Some("orders · ref · idx_orders · filtered: 85%")),
            false,
        )
        .unwrap();
        assert_eq!(high.tone, InsightTone::Good);
    }

    #[test]
    fn filesort_signal() {
        let insight =
            node_insight(&node("ORDERING OPERATION", Some("Using filesort")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Warn);
        assert!(insight.next_step.contains("ORDER BY"));
    }

    #[test]
    fn temporary_signal() {
        let insight =
            node_insight(&node("GROUPING OPERATION", Some("Using temporary")), false).unwrap();
        assert_eq!(insight.tone, InsightTone::Warn);
        assert!(insight.next_step.contains("composite index"));
    }

    #[test]
    fn hash_join_signal() {
        for detail in ["Using hash join", "Using join buffer (hash join)"] {
            let insight = node_insight(&node("NESTED LOOP", Some(detail)), false).unwrap();
            assert_eq!(insight.tone, InsightTone::Warn, "detail: {detail}");
            assert!(insight.next_step.contains("join key"));
        }
    }

    #[test]
    fn connector_explain_details_drive_the_four_quality_insights() {
        // Details exactly as produced by the connector's `describe_explain_node`
        // for MySQL 8's `using_filesort`, `using_temporary_table`,
        // `using_join_buffer` and `filtered` JSON properties.
        let cases = [
            (
                "ORDERING OPERATION",
                "orders · ref · idx_orders · Using filesort",
                "Filesort",
                InsightTone::Warn,
            ),
            (
                "GROUPING OPERATION",
                "orders · ref · idx_orders · Using temporary",
                "Temporary table",
                InsightTone::Warn,
            ),
            (
                "NESTED LOOP",
                "orders · eq_ref · PRIMARY · Using join buffer (hash join)",
                "Hash join / join buffer",
                InsightTone::Warn,
            ),
            (
                "TABLE",
                "orders · ref · idx_orders · filtered: 12%",
                "Selective filter",
                InsightTone::Info,
            ),
        ];
        for (operation, detail, expected_title, expected_tone) in cases {
            let insight = node_insight(&node(operation, Some(detail)), false)
                .unwrap_or_else(|| panic!("no insight for {detail}"));
            assert_eq!(insight.title, expected_title, "detail: {detail}");
            assert_eq!(insight.tone, expected_tone, "detail: {detail}");
        }
        let selective = node_insight(
            &node("TABLE", Some("orders · ref · idx_orders · filtered: 12%")),
            false,
        )
        .unwrap();
        assert!(selective.meaning.contains("About 12% of scanned rows"));
        assert!(selective.next_step.contains("fully scanned"));
    }

    #[test]
    fn estimate_gap_signal_only_with_analyze() {
        let n = with_rows(
            node("TABLE", Some("orders · ref · idx_orders")),
            Some(10.0),
            Some(200),
        );
        let insight = node_insight(&n, true).unwrap();
        assert_eq!(insight.tone, InsightTone::Warn);
        assert!(insight.meaning.contains("estimate"));
        assert!(insight.next_step.contains("ANALYZE TABLE"));

        let plain = node_insight(&n, false).unwrap();
        assert_eq!(plain.tone, InsightTone::Good);
    }

    #[test]
    fn estimate_gap_also_detects_overestimate() {
        let n = with_rows(
            node("TABLE", Some("orders · ref · idx_orders")),
            Some(1000.0),
            Some(10),
        );
        let insight = node_insight(&n, true).unwrap();
        assert_eq!(insight.tone, InsightTone::Warn);
        assert!(insight.meaning.contains("100×"));
    }

    #[test]
    fn no_gap_for_close_estimates_or_zero_rows() {
        let close = with_rows(
            node("TABLE", Some("orders · ref · idx")),
            Some(100.0),
            Some(120),
        );
        assert_eq!(node_insight(&close, true).unwrap().tone, InsightTone::Good);
        let zero = with_rows(
            node("TABLE", Some("orders · ref · idx")),
            Some(0.0),
            Some(120),
        );
        assert_eq!(node_insight(&zero, true).unwrap().tone, InsightTone::Good);

        // A zero actual cannot produce a ratio, but a large estimate still
        // deserves a plain note in the whole-plan summary.
        let zero_actual = with_rows(
            node("TABLE", Some("orders · ref · idx")),
            Some(1000.0),
            Some(0),
        );
        assert_eq!(
            node_insight(&zero_actual, true).unwrap().tone,
            InsightTone::Good
        );
        let plan = ExplainPlan {
            root: Some(zero_actual),
            node_count: 1,
            truncated: false,
            analyze: true,
        };
        let note = summarize(&plan)
            .estimate_vs_actual
            .expect("zero-actual estimate note");
        assert!(note.contains("estimate 1000 vs actual 0"), "{note}");
        assert!(!note.contains("off"), "no ratio should be reported: {note}");
    }

    #[test]
    fn combined_signals_prefer_full_scan() {
        let n = node(
            "TABLE",
            Some("customers · ALL · NULL · Using filesort · filtered: 3%"),
        );
        let insight = node_insight(&n, true).unwrap();
        assert_eq!(insight.tone, InsightTone::Bad);
        assert!(insight.title.contains("Full"));
    }

    #[test]
    fn unrecognized_node_returns_none() {
        assert!(node_insight(&node("PLAN", Some("query_block")), false).is_none());
    }

    #[test]
    fn empty_plan_is_safe() {
        let plan = ExplainPlan::default();
        let summary = summarize(&plan);
        assert_eq!(summary.table_count, 0);
        assert_eq!(summary.full_scans, 0);
        assert_eq!(summary.warning_count, 0);
        assert!(summary.estimate_vs_actual.is_none());
        assert!(summary.headline.contains("0 tables"));
        assert!(glossary(&plan).is_empty());
        assert!(plan.root.is_none());
    }

    #[test]
    fn summarize_counts_tables_scans_and_warnings() {
        let mut a = node("TABLE", Some("customers · ALL · NULL"));
        a.id = 1;
        let mut b = node("TABLE", Some("orders · ref · idx_orders · Using filesort"));
        b.id = 2;
        let mut c = node("TABLE", Some("customers · range · idx_customer"));
        c.id = 3;
        a.children = vec![b, c];
        let plan = ExplainPlan {
            root: Some(a),
            node_count: 3,
            truncated: false,
            analyze: false,
        };

        let summary = summarize(&plan);
        assert_eq!(summary.table_count, 2);
        assert_eq!(summary.full_scans, 1);
        assert_eq!(summary.warning_count, 1);
        assert!(summary
            .headline
            .contains("2 tables · 1 full scan · 1 warning"));
    }

    #[test]
    fn summarize_reports_estimate_gap_when_analyze() {
        let mut root = with_rows(
            node("TABLE", Some("orders · ref · idx")),
            Some(10.0),
            Some(200),
        );
        root.children = vec![node("TABLE", Some("customers · ref · idx"))];
        let plan = ExplainPlan {
            root: Some(root),
            node_count: 2,
            truncated: false,
            analyze: true,
        };
        let summary = summarize(&plan);
        let note = summary.estimate_vs_actual.unwrap();
        assert!(note.contains("estimate 10 vs actual 200"));
    }

    #[test]
    fn glossary_is_bounded_unique_and_stable() {
        let mut root = node(
            "TABLE",
            Some("orders · ALL · NULL · Using filesort · Using temporary"),
        );
        root.children = vec![
            node("TABLE", Some("customers · Using hash join")),
            node("TABLE", Some("invoices · Using filesort")),
            node("TABLE", Some("sessions · Using temporary")),
            node("TABLE", Some("events · filtered: 2%")),
            node("TABLE", Some("items · index · idx_items")),
            node("TABLE", Some("logs · ref · idx_logs")),
        ];
        let plan = ExplainPlan {
            root: Some(root),
            node_count: 7,
            truncated: false,
            analyze: false,
        };

        let first = glossary(&plan);
        assert_eq!(first.len(), 6);
        assert!(first[0].0.contains("Full scan"));
        assert_eq!(first, glossary(&plan));
        let terms: BTreeSet<&str> = first.iter().map(|(term, _)| term.as_str()).collect();
        assert_eq!(terms.len(), first.len());
        for (_, definition) in &first {
            assert!(definition.len() <= MAX_TEXT);
        }
    }

    #[test]
    fn deep_and_truncated_tree_does_not_panic() {
        let mut root = node("TABLE", Some("deep · ALL"));
        let mut cursor = &mut root;
        for _ in 0..2000 {
            let child = node("TABLE", Some("deep · ref · idx"));
            cursor.children.push(child);
            cursor = cursor.children.last_mut().unwrap();
        }
        let plan = ExplainPlan {
            root: Some(root),
            node_count: 2001,
            truncated: true,
            analyze: false,
        };
        let summary = summarize(&plan);
        assert_eq!(summary.full_scans, 1);
        assert_eq!(summary.table_count, 1);
        assert!(!glossary(&plan).is_empty());
    }

    #[test]
    fn all_generated_strings_are_bounded() {
        let long = format!(
            "{} · ALL · NULL · Using filesort · {}",
            "t".repeat(200),
            "x".repeat(200)
        );
        let n = node("TABLE", Some(&long));
        let insight = node_insight(&n, false).unwrap();
        assert!(insight.title.len() <= MAX_TEXT);
        assert!(insight.meaning.len() <= MAX_TEXT);
        assert!(insight.next_step.len() <= MAX_TEXT);

        let plan = ExplainPlan {
            root: Some(n),
            node_count: 1,
            truncated: false,
            analyze: false,
        };
        let summary = summarize(&plan);
        assert!(summary.headline.len() <= MAX_TEXT);
    }
    #[test]
    fn estimate_gap_is_reported_even_when_a_stronger_signal_dominates() {
        let plan = ExplainPlan {
            root: Some(ExplainPlanNode {
                id: 1,
                operation: "Table scan on events".into(),
                detail: Some("access_type: ALL".into()),
                estimated_rows: Some(12_000.0),
                actual_rows: Some(480_112),
                ..Default::default()
            }),
            node_count: 1,
            truncated: false,
            analyze: true,
        };
        let summary = summarize(&plan);
        assert_eq!(summary.full_scans, 1);
        let gap = summary.estimate_vs_actual.expect("estimate gap surfaced");
        assert!(gap.contains("12,000") || gap.contains("12000"), "{gap}");
        assert!(gap.contains("480"), "{gap}");
    }
}
