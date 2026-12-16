//! `EXPLAIN FORMAT=JSON` from MySQL and MariaDB, and MariaDB's `ANALYZE
//! FORMAT=JSON`, which adds `r_` numbers: `{"query_block": {…}}`, with
//! `nested_loop` arrays of `table`s and operations (`ordering_operation`,
//! `filesort`, `temporary_table`, …) wrapping them.

use rt_core::{JoinMethod, Plan, PlanStep, StepKind};
use serde_json::{Map, Value};

use super::{fill_totals, json_number, json_text, label};

pub(super) fn parse(text: &str) -> Option<Plan> {
    let root: Value = serde_json::from_str(text).ok()?;
    let root = root.as_object()?;
    let block = root.get("query_block")?.as_object()?;
    let mut plan = Plan::default();
    node("query_block", block, 0, &mut plan.steps);
    plan.analyzed = plan.steps.iter().any(|s| s.time_ms.is_some());
    if plan.analyzed {
        include_children(&mut plan);
        plan.execution_ms = plan.steps.first().and_then(|s| s.time_ms);
        plan.planning_ms = root
            .get("query_optimization")
            .and_then(|o| o.get("r_total_time_ms"))
            .and_then(json_number);
    }
    fill_totals(&mut plan);
    Some(plan)
}

/// MariaDB times each step's own work (a filesort's sort, a table's
/// reads); a `Plan`'s times include the children's. A query block's time is
/// its whole already.
fn include_children(plan: &mut Plan) {
    let total = |s: &PlanStep| s.time_ms.map(|t| t * s.loops.unwrap_or(1.0));
    for i in (0..plan.steps.len()).rev() {
        let children: f64 = plan
            .children(i)
            .iter()
            .filter_map(|&c| total(&plan.steps[c]))
            .sum();
        let step = &mut plan.steps[i];
        let own = total(step).unwrap_or(0.0);
        let whole = if step.kind() == StepKind::Other && step.operation.starts_with("Select") {
            own.max(children)
        } else {
            own + children
        };
        if whole > 0.0 {
            step.time_ms = Some(whole / step.loops.filter(|l| *l > 0.0).unwrap_or(1.0));
        }
    }
}

/// Objects that are numbers about their step, not steps.
const DETAIL_OBJECTS: &[&str] = &["cost_info", "r_engine_stats"];

/// Keys read into the step's own fields, not repeated as details.
const READ: &[&str] = &[
    "select_id",
    "table_name",
    "access_type",
    "key",
    "rows",
    "rows_examined_per_scan",
    "filtered",
    "r_rows",
    "r_loops",
    "r_filtered",
    "r_total_time_ms",
    "r_table_time_ms",
    "r_other_time_ms",
    "attached_condition",
    "cost",
    "using_index",
    "update",
    "delete",
    "insert",
];

/// One step for `key`'s object, then its children.
fn node(key: &str, obj: &Map<String, Value>, depth: usize, out: &mut Vec<PlanStep>) {
    let number = |k: &str| obj.get(k).and_then(json_number);
    let mut step = PlanStep {
        depth,
        loops: number("r_loops"),
        ..PlanStep::default()
    };
    // MariaDB's times are over all loops; a step's is per loop.
    let total_ms = match (number("r_table_time_ms"), number("r_other_time_ms")) {
        (Some(t), o) => Some(t + o.unwrap_or(0.0)),
        _ => number("r_total_time_ms"),
    };
    step.time_ms = total_ms.map(|t| t / step.loops.filter(|l| *l > 0.0).unwrap_or(1.0));
    let cost_info = |k: &str| {
        obj.get("cost_info")
            .and_then(|c| c.get(k))
            .and_then(json_number)
    };
    match key {
        "query_block" => {
            step.kind = Some(StepKind::Other);
            step.operation = match number("select_id") {
                Some(id) => format!("Select #{id}"),
                None => "Select".into(),
            };
            step.cost = number("cost").or_else(|| cost_info("query_cost"));
        }
        "table" => table(obj, &mut step),
        "ordering_operation" | "filesort" => {
            step.kind = Some(StepKind::Sort);
            step.operation = "Sort".into();
            step.cost = cost_info("sort_cost");
        }
        "grouping_operation" => {
            step.kind = Some(StepKind::Aggregate);
            step.operation = "Group".into();
        }
        "block-nl-join" => {
            let hashed = obj
                .get("join_type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.ends_with('H'));
            let method = if hashed {
                JoinMethod::Hash
            } else {
                JoinMethod::NestedLoop
            };
            step.kind = Some(StepKind::Join(method));
            step.operation = "Block nested loop join".into();
        }
        _ => {
            step.kind = Some(StepKind::Other);
            step.operation = label(key);
        }
    }
    let mut children: Vec<(&str, &Value)> = Vec::new();
    for (k, v) in obj {
        match v {
            Value::Object(o) if DETAIL_OBJECTS.contains(&k.as_str()) => {
                for (ik, iv) in o {
                    step.details.push((label(ik), json_text(iv)));
                }
            }
            Value::Object(_) => children.push((k, v)),
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
                children.push((k, v));
            }
            _ if READ.contains(&k.as_str()) => {}
            _ => step.details.push((label(k), json_text(v))),
        }
    }
    out.push(step);
    for (k, v) in children {
        child(k, v, depth + 1, out);
    }
}

/// A child: an object is one step; an array (`nested_loop`, `subqueries`)
/// holds objects that each wrap one (`{"table": {…}}`).
fn child(key: &str, v: &Value, depth: usize, out: &mut Vec<PlanStep>) {
    match v {
        Value::Object(o) => node(key, o, depth, out),
        Value::Array(items) => {
            let joined = key == "nested_loop" && items.len() > 1;
            let depth = if joined {
                out.push(PlanStep {
                    depth,
                    kind: Some(StepKind::Join(JoinMethod::NestedLoop)),
                    operation: "Nested loop".into(),
                    ..PlanStep::default()
                });
                depth + 1
            } else {
                depth
            };
            for item in items.iter().filter_map(Value::as_object) {
                for (k, v) in item {
                    if v.is_object() || v.is_array() {
                        child(k, v, depth, out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// A `table`: how it is read, its index, its rows and its condition.
fn table(obj: &Map<String, Value>, step: &mut PlanStep) {
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
    let number = |k: &str| obj.get(k).and_then(json_number);
    let flag = |k: &str| obj.get(k).and_then(Value::as_bool) == Some(true);
    let covering = flag("using_index");
    let indexed = if covering {
        StepKind::IndexOnlyScan
    } else {
        StepKind::IndexScan
    };
    let access = text("access_type").unwrap_or_default();
    let (kind, name) = match access.as_str() {
        "ALL" => (StepKind::Scan, "Table scan".to_string()),
        "index" => (indexed, "Full index scan".into()),
        "range" => (indexed, "Index range scan".into()),
        "ref" | "ref_or_null" => (indexed, "Index lookup".into()),
        "eq_ref" => (indexed, "Unique index lookup".into()),
        "const" | "system" => (indexed, "Single-row lookup".into()),
        "index_merge" => (StepKind::IndexScan, "Index merge".into()),
        "fulltext" => (StepKind::IndexScan, "Full-text search".into()),
        "" => (StepKind::Other, "Table".into()),
        other => (StepKind::Other, format!("Table ({other})")),
    };
    let write = ["update", "delete", "insert"]
        .into_iter()
        .find(|k| flag(k))
        .map(|k| format!("{}: ", label(k)));
    step.alias = text("table_name");
    step.index = text("key");
    step.operation = format!(
        "{}{name}{}{}",
        write.unwrap_or_default(),
        step.alias
            .as_ref()
            .map(|a| format!(" on {a}"))
            .unwrap_or_default(),
        step.index
            .as_ref()
            .map(|i| format!(" using {i}"))
            .unwrap_or_default(),
    );
    step.kind = Some(kind);
    step.condition = text("attached_condition");
    // Rows given on, after the condition: the server's rows read times its
    // filtered percentage.
    let kept = |rows: Option<f64>, filtered: Option<f64>| {
        rows.map(|r| r * filtered.unwrap_or(100.0) / 100.0)
    };
    let read = number("rows").or_else(|| number("rows_examined_per_scan"));
    step.estimated_rows = kept(read, number("filtered"));
    let actual = number("r_rows");
    step.actual_rows = kept(actual, number("r_filtered"));
    step.rows_removed = match (actual, step.actual_rows) {
        (Some(read), Some(kept)) if step.condition.is_some() => Some(read - kept),
        _ => None,
    };
    let cost_info = |k: &str| {
        obj.get("cost_info")
            .and_then(|c| c.get(k))
            .and_then(json_number)
    };
    step.cost = number("cost").or_else(|| match (cost_info("read_cost"), cost_info("eval_cost")) {
        (None, None) => None,
        (r, e) => Some(r.unwrap_or(0.0) + e.unwrap_or(0.0)),
    });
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
            let mut files = vec![
                format!("my80_{name}.json"),
                format!("my84_{name}.json"),
                format!("maria_{name}.json"),
            ];
            if name != "update" {
                files.push(format!("maria_{name}_analyze.json"));
            }
            for file in files {
                let plan = one_value("EXPLAIN", &fixture(&file));
                insta::assert_snapshot!(file.replace(".json", ""), outline(&plan));
            }
        }
    }

    /// MariaDB's `r_filtered` gives the rows a condition dropped.
    #[test]
    fn rows_a_condition_dropped() {
        let plan = one_value("ANALYZE", &fixture("maria_join_agg_analyze.json"));
        let c = plan
            .steps
            .iter()
            .find(|s| s.alias.as_deref() == Some("c"))
            .unwrap();
        assert_eq!(c.actual_rows, Some(500.0));
        assert_eq!(c.rows_removed, Some(4500.0));
        assert!(plan.analyzed);
    }
}
