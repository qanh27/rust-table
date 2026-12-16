//! DuckDB's `EXPLAIN (FORMAT JSON)`: `[{"name", "extra_info", "children"}]`,
//! and `EXPLAIN ANALYZE (FORMAT JSON)`: the same tree with each operator's
//! own `timing` (seconds) and rows, under the query's totals.

use rt_core::{JoinMethod, Plan, PlanStep, StepKind};
use serde_json::{Map, Value};

use super::{json_number, json_text};

pub(super) fn parse(text: &str) -> Option<Plan> {
    let root: Value = serde_json::from_str(text).ok()?;
    let mut plan = Plan::default();
    let tops = match &root {
        Value::Array(nodes) => nodes.clone(),
        Value::Object(o) => {
            plan.analyzed = true;
            plan.execution_ms = o
                .get("query")
                .and_then(|q| q.get("total_time"))
                .or_else(|| o.get("latency"))
                .and_then(json_number)
                .map(|s| s * 1000.0);
            plan.planning_ms = o
                .get("planner")
                .and_then(|p| p.get("total_time"))
                .and_then(json_number)
                .map(|s| s * 1000.0);
            o.get("children")
                .or_else(|| {
                    o.values().find(|v| {
                        v.as_array()
                            .is_some_and(|a| a.iter().any(|n| n.get("children").is_some()))
                    })
                })?
                .as_array()?
                .clone()
        }
        _ => return None,
    };
    for node in &tops {
        if let Some(node) = node.as_object() {
            walk(node, 0, &mut plan.steps);
        }
    }
    Some(plan)
}

/// Operators that only carry the query (the result's collector, the
/// EXPLAIN itself): their child is shown in their place.
const WRAPPERS: &[&str] = &["RESULT_COLLECTOR", "EXECUTE", "EXPLAIN_ANALYZE", "EXPLAIN"];

/// `extra_info` keys read into the step's own fields.
const READ: &[&str] = &["Table", "Estimated Cardinality", "Filters", "Conditions"];

/// Adds the step and its children; its time including theirs, where timed.
fn walk(node: &Map<String, Value>, depth: usize, out: &mut Vec<PlanStep>) -> Option<f64> {
    let name = node
        .get("name")
        .or_else(|| node.get("operator_name"))
        .map(json_text)
        .unwrap_or_default();
    let children: Vec<&Map<String, Value>> = node
        .get("children")
        .and_then(Value::as_array)
        .map(|c| c.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let name = name.trim().to_string();
    if WRAPPERS.contains(&name.as_str()) && children.len() == 1 {
        return walk(children[0], depth, out);
    }
    let empty = Map::new();
    let extra = node
        .get("extra_info")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let info = |k: &str| extra.get(k).map(json_text);
    let scan_type = info("Type").unwrap_or_default();
    let kind = match name.as_str() {
        "SEQ_SCAN" | "TABLE_SCAN" | "READ_CSV" | "READ_PARQUET" | "READ_JSON"
            if scan_type.contains("Index") =>
        {
            StepKind::IndexScan
        }
        "SEQ_SCAN" | "TABLE_SCAN" | "READ_CSV" | "READ_PARQUET" | "READ_JSON" => StepKind::Scan,
        "INDEX_SCAN" => StepKind::IndexScan,
        "HASH_JOIN" | "IE_JOIN" => StepKind::Join(JoinMethod::Hash),
        "NESTED_LOOP_JOIN" | "BLOCKWISE_NL_JOIN" | "CROSS_PRODUCT" => {
            StepKind::Join(JoinMethod::NestedLoop)
        }
        "PIECEWISE_MERGE_JOIN" | "MERGE_JOIN" => StepKind::Join(JoinMethod::Merge),
        "DELIM_JOIN" | "LEFT_DELIM_JOIN" | "RIGHT_DELIM_JOIN" | "POSITIONAL_JOIN" | "ASOF_JOIN" => {
            StepKind::Join(JoinMethod::Other)
        }
        "ORDER_BY" | "TOP_N" => StepKind::Sort,
        "HASH_GROUP_BY"
        | "PERFECT_HASH_GROUP_BY"
        | "UNGROUPED_AGGREGATE"
        | "STREAMING_WINDOW"
        | "WINDOW" => StepKind::Aggregate,
        "LIMIT" | "STREAMING_LIMIT" | "LIMIT_PERCENT" => StepKind::Limit,
        "FILTER" => StepKind::Filter,
        "CTE" | "CTE_SCAN" | "MATERIALIZED_CTE" => StepKind::Cte,
        _ => StepKind::Other,
    };
    // `database.schema.table`.
    let (schema, table) = match info("Table") {
        Some(t) => {
            let mut parts: Vec<&str> = t.rsplitn(3, '.').collect();
            parts.reverse();
            match parts.as_slice() {
                [.., s, n] => (Some(s.to_string()), Some(n.to_string())),
                [n] => (None, Some(n.to_string())),
                [] => (None, None),
            }
        }
        None => (None, None),
    };
    let at = out.len();
    out.push(PlanStep {
        depth,
        kind: Some(kind),
        operation: name.replace('_', " "),
        table,
        schema,
        estimated_rows: extra.get("Estimated Cardinality").and_then(json_number),
        actual_rows: node
            .get("operator_cardinality")
            .or_else(|| node.get("intermediate_rows"))
            .and_then(json_number),
        condition: info("Filters"),
        join_condition: info("Conditions"),
        details: extra
            .iter()
            .filter(|(k, _)| !READ.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), json_text(v)))
            .collect(),
        ..PlanStep::default()
    });
    let own = node
        .get("operator_timing")
        .or_else(|| node.get("timing"))
        .and_then(json_number)
        .map(|s| s * 1000.0);
    let mut total = own;
    for child in children {
        if let Some(t) = walk(child, depth + 1, out) {
            total = Some(total.unwrap_or(0.0) + t);
        }
    }
    out[at].time_ms = total;
    total
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_plan_reads_as_a_tree() {
        let text = r#"[{"name": "TOP_N", "extra_info": {"Top": "3", "Estimated Cardinality": "3"},
          "children": [{"name": "HASH_JOIN", "extra_info": {"Join Type": "INNER",
            "Conditions": "k = k", "Estimated Cardinality": "18181"},
            "children": [
              {"name": "SEQ_SCAN ", "extra_info": {"Table": "memory.main.big",
                "Type": "Sequential Scan", "Filters": "(id > 5)", "Estimated Cardinality": "20000"},
                "children": []},
              {"name": "SEQ_SCAN ", "extra_info": {"Table": "memory.main.small",
                "Estimated Cardinality": "10"}, "children": []}]}]}]"#;
        let plan = parse(text).unwrap();
        assert!(!plan.analyzed);
        let kinds: Vec<_> = plan.steps.iter().map(|s| (s.depth, s.kind())).collect();
        assert_eq!(
            kinds,
            [
                (0, StepKind::Sort),
                (1, StepKind::Join(JoinMethod::Hash)),
                (2, StepKind::Scan),
                (2, StepKind::Scan)
            ]
        );
        let scan = &plan.steps[2];
        assert_eq!(scan.table.as_deref(), Some("big"));
        assert_eq!(scan.schema.as_deref(), Some("main"));
        assert_eq!(scan.condition.as_deref(), Some("(id > 5)"));
        assert_eq!(scan.estimated_rows, Some(20000.0));
        assert_eq!(plan.steps[1].join_condition.as_deref(), Some("k = k"));
    }

    #[test]
    fn analyzed_times_add_up() {
        let text = r#"{"query": {"total_time": 0.004}, "children": [
          {"name": "EXPLAIN_ANALYZE", "timing": 0.0, "children": [
            {"name": "UNGROUPED_AGGREGATE", "timing": 0.001, "operator_cardinality": 1,
             "extra_info": {"Aggregates": "count_star()"}, "children": [
              {"name": "TABLE_SCAN", "timing": 0.002, "operator_cardinality": 5,
               "extra_info": {"Table": "t"}, "children": []}]}]}]}"#;
        let plan = parse(text).unwrap();
        assert!(plan.analyzed);
        assert_eq!(plan.execution_ms, Some(4.0));
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].time_ms, Some(3.0));
        assert_eq!(plan.steps[1].time_ms, Some(2.0));
        assert_eq!(plan.steps[1].actual_rows, Some(5.0));
        assert_eq!(plan.steps[1].table.as_deref(), Some("t"));
    }
}
