//! MySQL's `EXPLAIN FORMAT=TREE` and `EXPLAIN ANALYZE`: one line a step,
//! indented four spaces a level,
//! `-> Table scan on c  (cost=504 rows=5000) (actual time=0.39..1.4 rows=500 loops=1)`.

use rt_core::{JoinMethod, Plan, PlanStep, StepKind};

use super::fill_totals;

pub(super) fn parse(text: &str) -> Option<Plan> {
    let mut plan = Plan::default();
    for line in text.lines() {
        let body = line.trim_start();
        let Some(step) = body.strip_prefix("-> ") else {
            // A condition long enough to wrap goes on its step's name.
            if let Some(last) = plan.steps.last_mut()
                && !body.is_empty()
            {
                last.operation.push(' ');
                last.operation.push_str(body);
            }
            continue;
        };
        let depth = (line.len() - body.len()) / 4;
        plan.steps.push(read_step(step, depth));
    }
    plan.analyzed = plan.steps.iter().any(|s| s.time_ms.is_some());
    removed_by_filters(&mut plan);
    fill_totals(&mut plan);
    Some(plan)
}

fn read_step(line: &str, depth: usize) -> PlanStep {
    // The name, then `(cost=…)`, `(actual …)` or `(never executed)`.
    let name_end = ["  (cost=", "  (actual ", "  (never executed)", "  (rows="]
        .iter()
        .filter_map(|m| line.find(m))
        .min()
        .unwrap_or(line.len());
    let (name, numbers) = line.split_at(name_end);
    let group = |start: &str| {
        let at = numbers.find(start)? + start.len();
        let end = numbers[at..].find(')')?;
        Some(&numbers[at..at + end])
    };
    // `cost=10230..10232 rows=10`: the second of a range is the total.
    let field = |g: Option<&str>, key: &str| -> Option<f64> {
        let v = g?.split(' ').find_map(|kv| kv.strip_prefix(key))?;
        v.rsplit("..").next()?.parse().ok()
    };
    let planned = group("(cost=").map(|g| format!("cost={g}"));
    let planned = planned.as_deref().or_else(|| group("(rows="));
    let actual = group("(actual ");
    let never = numbers.contains("(never executed)");
    let mut step = PlanStep {
        depth,
        operation: name.to_string(),
        estimated_rows: field(planned, "rows="),
        cost: field(planned, "cost="),
        actual_rows: field(actual, "rows=").or(never.then_some(0.0)),
        loops: field(actual, "loops=").or(never.then_some(0.0)),
        time_ms: field(actual, "time=").or(never.then_some(0.0)),
        ..PlanStep::default()
    };
    classify(&mut step);
    step
}

/// The kind, the table's alias and the index, from the step's name.
fn classify(step: &mut PlanStep) {
    let name = step.operation.clone();
    let lower = name.to_ascii_lowercase();
    let word_after = |marker: &str| {
        let at = name.find(marker)? + marker.len();
        name[at..].split(' ').next().map(str::to_string)
    };
    let kind = if let Some(cond) = name.strip_prefix("Filter: ") {
        step.condition = Some(cond.to_string());
        StepKind::Filter
    } else if lower.starts_with("table scan on ") {
        StepKind::Scan
    } else if lower.starts_with("nested loop") {
        StepKind::Join(JoinMethod::NestedLoop)
    } else if lower.contains("hash join") {
        // `Inner hash join (o.customer_id = c.id)`.
        step.join_condition = name.find(" (").map(|at| name[at + 1..].to_string());
        StepKind::Join(JoinMethod::Hash)
    } else if lower.contains("index") && lower.contains(" on ") {
        step.index = word_after(" using ");
        if lower.contains("covering") {
            StepKind::IndexOnlyScan
        } else {
            StepKind::IndexScan
        }
    } else if lower.starts_with("sort") {
        StepKind::Sort
    } else if lower.starts_with("limit") {
        StepKind::Limit
    } else if lower.contains("aggregate") {
        StepKind::Aggregate
    } else if let Some(cte) = name.strip_prefix("Materialize CTE ") {
        step.alias = cte.split(' ').next().map(str::to_string);
        StepKind::Cte
    } else if lower.starts_with("select #") {
        StepKind::Subquery
    } else {
        StepKind::Other
    };
    if matches!(
        kind,
        StepKind::Scan | StepKind::IndexScan | StepKind::IndexOnlyScan
    ) {
        step.alias = word_after(" on ");
    }
    step.kind = Some(kind);
}

/// MySQL counts no rows removed; a filter over one step dropped the rows
/// that step gave it and it didn't pass on.
fn removed_by_filters(plan: &mut Plan) {
    if !plan.analyzed {
        return;
    }
    for i in 0..plan.steps.len() {
        let children = plan.children(i);
        let (StepKind::Filter, [child]) = (plan.steps[i].kind(), children.as_slice()) else {
            continue;
        };
        let total = |s: &PlanStep| Some(s.actual_rows? * s.loops?);
        let (Some(given), Some(kept), Some(loops)) = (
            total(&plan.steps[*child]),
            total(&plan.steps[i]),
            plan.steps[i].loops.filter(|l| *l > 0.0),
        ) else {
            continue;
        };
        plan.steps[i].rows_removed = Some(((given - kept) / loops).max(0.0));
    }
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
        ] {
            for v in ["my80", "my84"] {
                for file in [
                    format!("{v}_{name}.tree"),
                    format!("{v}_{name}_analyze.tree"),
                ] {
                    let plan = one_value("EXPLAIN", &fixture(&file));
                    insta::assert_snapshot!(file.replace(".tree", ""), outline(&plan));
                }
            }
        }
    }

    #[test]
    fn numbers_in_every_form() {
        let plan = one_value(
            "EXPLAIN",
            "-> Nested loop inner join  (cost=2.59e+6 rows=25.7e+6) (actual time=0.0599..30.1 rows=296 loops=1)\n    \
             -> Single-row index lookup on o using PRIMARY (id=i.order_id)  (cost=0.25 rows=1) (actual time=505e-6..521e-6 rows=1 loops=296)\n    \
             -> Table scan on t  (never executed)",
        );
        let [join, lookup, never] = plan.steps.as_slice() else {
            panic!("{plan:?}")
        };
        assert_eq!(
            (join.cost, join.estimated_rows),
            (Some(2.59e6), Some(25.7e6))
        );
        assert_eq!(lookup.time_ms, Some(521e-6));
        assert_eq!(lookup.loops, Some(296.0));
        assert_eq!(lookup.alias.as_deref(), Some("o"));
        assert_eq!(lookup.index.as_deref(), Some("PRIMARY"));
        assert_eq!((never.loops, never.actual_rows), (Some(0.0), Some(0.0)));
    }
}
