//! Plans as the Explain tab draws them: the server's explain output read
//! into one [`Plan`] whatever the engine, and hints over it.
//!
//! The reader is chosen by the output's shape, not the engine, so an
//! EXPLAIN the user typed in a form these read is drawn too. Output none of
//! them reads (MySQL's traditional table, Postgres's text) stays raw text.
//! A key or operation a reader doesn't know is kept, never dropped: an
//! unknown step is `StepKind::Other` with the server's name, an unknown key
//! a labelled detail.

mod duckdb;
mod hints;
mod mysql_json;
mod mysql_tree;
mod postgres;
mod sqlite;

pub use hints::{Hint, hints};

use rt_core::{Plan, Value};

/// The plan in an explain result, if its shape is one of the five.
pub fn parse(columns: &[String], rows: &[Vec<Value>]) -> Option<Plan> {
    if columns == ["id", "parent", "notused", "detail"] {
        return sqlite::parse(rows);
    }
    // DuckDB: a row of (kind, JSON).
    if columns == ["explain_key", "explain_value"] {
        let text = rows.first()?.get(1)?.grid_text()?;
        return duckdb::parse(&text).filter(|p| !p.steps.is_empty());
    }
    // Otherwise one text column: one value (JSON, MySQL's tree), or one
    // row per line.
    if columns.len() != 1 {
        return None;
    }
    let text = rows
        .iter()
        .filter_map(|r| r.first().and_then(Value::grid_text))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim_start();
    let plan = if text.starts_with('[') {
        postgres::parse(text)
    } else if text.starts_with('{') {
        mysql_json::parse(text)
    } else if text.starts_with("->") {
        mysql_tree::parse(text)
    } else {
        None
    }?;
    (!plan.steps.is_empty()).then_some(plan)
}

/// Gives a step with children and no cost (or time) of its own the sum of
/// its children's, so shares add up where a server gives numbers only at
/// the leaves (MariaDB's `nested_loop`, MySQL's JSON).
fn fill_totals(plan: &mut Plan) {
    for i in (0..plan.steps.len()).rev() {
        let children = plan.children(i);
        if children.is_empty() {
            continue;
        }
        let sum = |get: &dyn Fn(&rt_core::PlanStep) -> Option<f64>| -> Option<f64> {
            let values: Vec<f64> = children
                .iter()
                .filter_map(|&c| get(&plan.steps[c]))
                .collect();
            (!values.is_empty()).then(|| values.iter().sum())
        };
        let cost = sum(&|s| s.cost);
        let time = sum(&|s| s.time_ms.map(|t| t * s.loops.unwrap_or(1.0)));
        let analyzed = plan.analyzed;
        let step = &mut plan.steps[i];
        if step.cost.is_none() {
            step.cost = cost;
        }
        if analyzed && step.time_ms.is_none() {
            step.time_ms = time.map(|t| t / step.loops.filter(|l| *l > 0.0).unwrap_or(1.0));
        }
    }
}

/// `rows_examined_per_scan` → "Rows examined per scan"; Postgres's keys
/// ("Shared Hit Blocks") are words already and stay as they are.
fn label(key: &str) -> String {
    let words = key.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

/// A JSON value as one line of text: arrays joined with `, `.
fn json_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => {
            items.iter().map(json_text).collect::<Vec<_>>().join(", ")
        }
        serde_json::Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// A number, or a number in a string (MySQL's JSON writes `"100.00"`).
fn json_number(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use std::fmt::Write as _;

    use rt_core::{Plan, Value};

    /// A fixture under `tests/fixtures/plans/`.
    pub(crate) fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/plans/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// The plan in one text value, as a driver gives it.
    pub(crate) fn one_value(column: &str, text: &str) -> Plan {
        super::parse(&[column.to_string()], &[vec![Value::text(text.trim_end())]])
            .unwrap_or_else(|| panic!("no plan in:\n{text}"))
    }

    /// The plan drawn as the tree reads, numbers rounded: what the
    /// snapshots hold.
    pub(crate) fn outline(plan: &Plan) -> String {
        let mut out = String::new();
        let n =
            |v: Option<f64>| v.map_or("-".into(), |v| format!("{}", (v * 100.0).round() / 100.0));
        if plan.analyzed {
            let _ = writeln!(
                out,
                "analysed; planning {} ms, execution {} ms",
                n(plan.planning_ms),
                n(plan.execution_ms)
            );
        }
        for (i, s) in plan.steps.iter().enumerate() {
            let _ = write!(
                out,
                "{}{:?} {:?} [table {} alias {} index {}] est {} cost {}",
                "  ".repeat(s.depth),
                s.kind(),
                s.operation,
                s.table.as_deref().unwrap_or("-"),
                s.alias.as_deref().unwrap_or("-"),
                s.index.as_deref().unwrap_or("-"),
                n(s.estimated_rows),
                n(s.cost),
            );
            if plan.analyzed {
                let _ = write!(
                    out,
                    " | rows {} loops {} ms {} removed {}",
                    n(s.actual_rows),
                    n(s.loops),
                    n(s.time_ms),
                    n(s.rows_removed)
                );
            }
            if let Some(share) = plan.share(i) {
                let _ = write!(out, " share {}%", (share * 100.0).round());
            }
            for (label, text) in [("filter", &s.condition), ("join", &s.join_condition)] {
                if let Some(t) = text {
                    let _ = write!(out, " {label}: {t}");
                }
            }
            if let Some(kb) = s.spilled_kb {
                let _ = write!(out, " spilled {kb} kB");
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn other_shapes_are_not_plans() {
        let col = |c: &str| vec![c.to_string()];
        let text = |t: &str| vec![vec![Value::text(t)]];
        assert!(
            super::parse(
                &col("QUERY PLAN"),
                &text("Seq Scan on t  (cost=0.00..1.01 rows=1 width=4)")
            )
            .is_none()
        );
        assert!(super::parse(&col("EXPLAIN"), &text("{\"not\": \"a plan\"}")).is_none());
        assert!(super::parse(&col("x"), &text("[1, 2]")).is_none());
        assert!(super::parse(&[], &[]).is_none());
    }

    #[test]
    fn labels() {
        assert_eq!(
            super::label("rows_examined_per_scan"),
            "Rows examined per scan"
        );
        assert_eq!(super::label("Shared Hit Blocks"), "Shared Hit Blocks");
    }
}
