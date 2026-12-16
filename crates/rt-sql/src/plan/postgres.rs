//! Postgres's `EXPLAIN (FORMAT JSON)`: `[{"Plan": {…, "Plans": […]}, …}]`.

use rt_core::{JoinMethod, Plan, PlanStep, StepKind};
use serde_json::{Map, Value};

use super::{fill_totals, json_number, json_text};

pub(super) fn parse(text: &str) -> Option<Plan> {
    let root: Value = serde_json::from_str(text).ok()?;
    let top = root.as_array()?.first()?.as_object()?;
    let node = top.get("Plan")?.as_object()?;
    let mut plan = Plan {
        planning_ms: top.get("Planning Time").and_then(json_number),
        execution_ms: top.get("Execution Time").and_then(json_number),
        ..Plan::default()
    };
    walk(node, 0, &mut plan.steps);
    plan.analyzed = plan.execution_ms.is_some() || plan.steps.iter().any(|s| s.time_ms.is_some());
    fill_totals(&mut plan);
    Some(plan)
}

/// Keys read into the step's own fields, not repeated as details.
const READ: &[&str] = &[
    "Node Type",
    "Plans",
    "Relation Name",
    "Schema",
    "Alias",
    "CTE Name",
    "Index Name",
    "Plan Rows",
    "Total Cost",
    "Actual Rows",
    "Actual Loops",
    "Actual Total Time",
    "Rows Removed by Filter",
    "Filter",
    "Hash Cond",
    "Merge Cond",
    "Join Filter",
    "Join Type",
    "Strategy",
    "Parallel Aware",
];

fn walk(node: &Map<String, Value>, depth: usize, out: &mut Vec<PlanStep>) {
    let get = |k: &str| node.get(k);
    let text = |k: &str| get(k).map(json_text);
    let number = |k: &str| get(k).and_then(json_number);
    let node_type = text("Node Type").unwrap_or_default();
    let kind = match node_type.as_str() {
        "Seq Scan" | "Sample Scan" => StepKind::Scan,
        "Index Scan" | "Bitmap Heap Scan" | "Bitmap Index Scan" | "Tid Scan" | "Tid Range Scan" => {
            StepKind::IndexScan
        }
        "Index Only Scan" => StepKind::IndexOnlyScan,
        "Nested Loop" => StepKind::Join(JoinMethod::NestedLoop),
        "Hash Join" => StepKind::Join(JoinMethod::Hash),
        "Merge Join" => StepKind::Join(JoinMethod::Merge),
        "Sort" | "Incremental Sort" => StepKind::Sort,
        "Aggregate" | "Group" => StepKind::Aggregate,
        "Limit" => StepKind::Limit,
        "Subquery Scan" => StepKind::Subquery,
        "CTE Scan" => StepKind::Cte,
        _ => StepKind::Other,
    };
    let join_condition = ["Hash Cond", "Merge Cond", "Join Filter"]
        .into_iter()
        .filter_map(text)
        .collect::<Vec<_>>();
    // A sort that spilled says so; a hashed aggregate gives its disk use.
    let spilled_kb = match text("Sort Space Type").as_deref() {
        Some("Disk") => number("Sort Space Used"),
        _ => number("Disk Usage").filter(|kb| *kb > 0.0),
    };
    let details = node
        .iter()
        .filter(|(k, _)| !READ.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), json_text(v)))
        .collect();
    out.push(PlanStep {
        depth,
        kind: Some(kind),
        operation: operation(node, &node_type),
        table: text("Relation Name").or_else(|| text("CTE Name")),
        schema: text("Schema"),
        alias: text("Alias"),
        index: text("Index Name"),
        estimated_rows: number("Plan Rows"),
        cost: number("Total Cost"),
        actual_rows: number("Actual Rows"),
        loops: number("Actual Loops"),
        time_ms: number("Actual Total Time"),
        rows_removed: number("Rows Removed by Filter"),
        condition: text("Filter"),
        join_condition: (!join_condition.is_empty()).then(|| join_condition.join(" and ")),
        spilled_kb,
        details,
    });
    for child in get("Plans").and_then(Value::as_array).into_iter().flatten() {
        if let Some(child) = child.as_object() {
            walk(child, depth + 1, out);
        }
    }
}

/// The name text EXPLAIN gives it: "Hash Left Join", "HashAggregate",
/// "Parallel Seq Scan".
fn operation(node: &Map<String, Value>, node_type: &str) -> String {
    let text = |k: &str| node.get(k).and_then(Value::as_str);
    let mut name = match (node_type, text("Strategy")) {
        ("Aggregate", Some("Hashed")) => "HashAggregate".to_string(),
        ("Aggregate", Some("Sorted")) => "GroupAggregate".to_string(),
        ("Aggregate", Some("Mixed")) => "MixedAggregate".to_string(),
        _ => node_type.to_string(),
    };
    if let Some(join) = text("Join Type").filter(|j| *j != "Inner") {
        name = match name.strip_suffix(" Join") {
            Some(method) => format!("{method} {join} Join"),
            None => format!("{name} {join} Join"),
        };
    }
    if node.get("Parallel Aware").and_then(Value::as_bool) == Some(true) {
        name = format!("Parallel {name}");
    }
    name
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::super::tests::{fixture, one_value, outline};

    #[test]
    fn saved_plans() {
        for name in [
            "scan_filter",
            "pk_lookup",
            "func_on_index",
            "join_agg",
            "nested",
            "cte_sort",
            "sort_items",
            "update",
        ] {
            for v in ["pg14", "pg17"] {
                let mut files = vec![format!("{v}_{name}.json")];
                if name != "update" {
                    files.push(format!("{v}_{name}_analyze.json"));
                }
                for file in files {
                    let plan = one_value("QUERY PLAN", &fixture(&file));
                    insta::assert_snapshot!(file.replace(".json", ""), outline(&plan));
                }
            }
        }
    }

    /// Every key the server gave is on the step: in its fields or its
    /// details.
    #[test]
    fn nothing_is_dropped() {
        let plan = one_value("QUERY PLAN", &fixture("pg17_join_agg_analyze.json"));
        let sort = &plan.steps[1];
        assert_eq!(sort.operation, "Sort");
        let keys: Vec<&str> = sort.details.iter().map(|(k, _)| k.as_str()).collect();
        for k in ["Sort Key", "Sort Method", "Shared Hit Blocks", "Output"] {
            assert!(keys.contains(&k), "{k} in {keys:?}");
        }
        assert_eq!(plan.steps[2].operation, "HashAggregate");
    }
}
