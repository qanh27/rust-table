//! SQLite's `EXPLAIN QUERY PLAN`: rows of `id`, `parent`, `notused`,
//! `detail`, each step under the row whose id is its parent. No numbers.

use std::collections::HashMap;

use rt_core::{Plan, PlanStep, StepKind, Value};

pub(super) fn parse(rows: &[Vec<Value>]) -> Option<Plan> {
    let text = |v: &Value| v.grid_text().map(|t| t.into_owned()).unwrap_or_default();
    let mut depth: HashMap<String, usize> = HashMap::new();
    let mut plan = Plan::default();
    for r in rows {
        let [id, parent, _, detail] = r.as_slice() else {
            return None;
        };
        let d = depth.get(&text(parent)).map_or(0, |d| d + 1);
        depth.insert(text(id), d);
        plan.steps.push(step(&text(detail), d));
    }
    Some(plan)
}

fn step(detail: &str, depth: usize) -> PlanStep {
    let word_after = |marker: &str| {
        let at = detail.find(marker)? + marker.len();
        detail[at..].split(' ').next().map(str::to_string)
    };
    let covering = detail.contains("COVERING INDEX");
    let indexed = if covering {
        StepKind::IndexOnlyScan
    } else {
        StepKind::IndexScan
    };
    let index = word_after("USING COVERING INDEX ")
        .or_else(|| word_after("USING INDEX "))
        .or_else(|| {
            detail
                .contains("USING INTEGER PRIMARY KEY")
                .then(|| "rowid".into())
        });
    let kind = if detail.starts_with("SCAN ") {
        // `SCAN t USING INDEX i` reads all of the index.
        if index.is_some() {
            indexed
        } else {
            StepKind::Scan
        }
    } else if detail.starts_with("SEARCH ") {
        indexed
    } else if detail.contains("FOR ORDER BY") {
        StepKind::Sort
    } else if detail.contains("FOR GROUP BY") {
        StepKind::Aggregate
    } else if detail.starts_with("MATERIALIZE ") {
        StepKind::Cte
    } else if detail.starts_with("CO-ROUTINE ") || detail.contains("SUBQUERY") {
        StepKind::Subquery
    } else {
        StepKind::Other
    };
    let alias = match kind {
        StepKind::Scan | StepKind::IndexScan | StepKind::IndexOnlyScan => {
            detail.split(' ').nth(1).map(str::to_string)
        }
        StepKind::Cte | StepKind::Subquery => detail
            .strip_prefix("MATERIALIZE ")
            .or_else(|| detail.strip_prefix("CO-ROUTINE "))
            .map(str::to_string),
        _ => None,
    };
    PlanStep {
        depth,
        kind: Some(kind),
        operation: detail.to_string(),
        alias,
        index,
        ..PlanStep::default()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use rt_core::Value;

    use super::super::tests::{fixture, outline};

    #[test]
    fn saved_plans() {
        let columns: Vec<String> = ["id", "parent", "notused", "detail"]
            .iter()
            .map(|s| s.to_string())
            .collect();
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
            let rows: Vec<Vec<Value>> = fixture(&format!("sqlite_{name}.tsv"))
                .lines()
                .map(|l| l.split('\t').map(Value::text).collect())
                .collect();
            let plan = super::super::parse(&columns, &rows).unwrap();
            insta::assert_snapshot!(format!("sqlite_{name}"), outline(&plan));
        }
    }
}
