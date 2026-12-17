//! Findings over a plan, in plain words. Each names its step and the
//! numbers it rests on, and says no more than the plan shows: a hint that
//! needs real rows appears only on an analysed plan. SQL a hint offers is
//! for the user to copy; it never runs by itself.

use rt_core::{JoinMethod, Plan, PlanStep, StepKind, TableRef, thousands};

use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_table};

#[derive(Debug, Clone, PartialEq)]
pub struct Hint {
    /// The step it is about.
    pub step: usize,
    pub text: String,
    /// SQL that may help.
    pub sql: Option<String>,
}

/// The plan's hints, the step taking the largest share first.
pub fn hints(d: &Dialect, plan: &Plan) -> Vec<Hint> {
    let mut out = Vec::new();
    for i in 0..plan.steps.len() {
        // A scan that drops most rows is often misjudged for its condition,
        // not its statistics: the first hint says what happened.
        match scan_keeps_few(d, plan, i) {
            Some(h) => out.push(h),
            None => out.extend(estimate_off(d, plan, i)),
        }
        out.extend(spilled(d, &plan.steps[i], i));
        out.extend(loop_scans(plan, i));
    }
    let share = |h: &Hint| plan.share(h.step).unwrap_or(0.0);
    out.sort_by(|a, b| share(b).total_cmp(&share(a)));
    out
}

/// Rows below this are read quickly whatever the plan.
const MANY: f64 = 1000.0;

/// A whole table read to keep a tenth of it or less.
fn scan_keeps_few(d: &Dialect, plan: &Plan, i: usize) -> Option<Hint> {
    let s = &plan.steps[i];
    // Postgres and MariaDB count on the scan; MySQL has a Filter over it.
    let scan = match s.kind() {
        StepKind::Scan => s,
        StepKind::Filter => match plan.children(i).as_slice() {
            [c] if plan.steps[*c].kind() == StepKind::Scan => &plan.steps[*c],
            _ => return None,
        },
        _ => return None,
    };
    let kept = s.actual_rows?;
    let removed = s.rows_removed?;
    let read = kept + removed;
    if removed < MANY || kept * 10.0 > read {
        return None;
    }
    let name = name(scan)?;
    let mut text = format!(
        "Reads all {} rows of {name} to keep {}",
        count(read),
        count(kept)
    );
    if let Some(loops) = s.loops.filter(|l| *l > 1.0) {
        text.push_str(&format!(", {} times", count(loops)));
    }
    text.push('.');
    let columns = s.condition.as_deref().and_then(equal_columns);
    let sql = match (&scan.table, columns) {
        (Some(table), Some(columns)) => {
            text.push_str(&format!(
                " An index on {table} ({}) would help.",
                columns.join(", ")
            ));
            let index = format!("{table}_{}_idx", columns.join("_"));
            let columns: Vec<String> = columns.iter().map(|c| quote_ident(d, c)).collect();
            Some(format!(
                "CREATE INDEX {} ON {} ({})",
                quote_ident(d, &index),
                quote_table(d, &table_ref(scan, table)),
                columns.join(", ")
            ))
        }
        _ => None,
    };
    Some(Hint { step: i, text, sql })
}

/// A table read whose rows the planner got wrong tenfold.
fn estimate_off(d: &Dialect, plan: &Plan, i: usize) -> Option<Hint> {
    let s = &plan.steps[i];
    if !matches!(
        s.kind(),
        StepKind::Scan | StepKind::IndexScan | StepKind::IndexOnlyScan
    ) || s.loops == Some(0.0)
    {
        return None;
    }
    let (estimated, got) = (s.estimated_rows?, s.actual_rows?);
    let (more, fewer) = (estimated.max(got), estimated.min(got).max(1.0));
    if more < MANY || more < fewer * 10.0 {
        return None;
    }
    let name = name(s)?;
    let text = format!(
        "Estimated {} rows of {name}, got {}: the planner's statistics don't match the data.",
        count(estimated),
        count(got)
    );
    // Reads them again.
    let sql = s.table.as_ref().map(|table| {
        format!(
            "{} {}",
            d.analyze_table,
            quote_table(d, &table_ref(s, table))
        )
    });
    Some(Hint { step: i, text, sql })
}

/// A sort or hash that ran out of memory and wrote to disk.
fn spilled(d: &Dialect, s: &PlanStep, i: usize) -> Option<Hint> {
    let kb = s.spilled_kb?;
    let size = if kb >= 1024.0 {
        format!("{:.1} MB", kb / 1024.0)
    } else {
        format!("{} kB", count(kb))
    };
    let verb = match s.kind() {
        StepKind::Sort => "sort",
        StepKind::Aggregate => "group",
        _ => "read",
    };
    let raise = match d.sort_memory {
        Some(setting) => format!("Raise {setting}"),
        None => "Give it more memory".into(),
    };
    Some(Hint {
        step: i,
        text: format!(
            "{} wrote {size} to disk. {raise}, or {verb} fewer rows.",
            s.operation
        ),
        sql: None,
    })
}

/// A nested loop whose inner side reads a whole table once per outer row.
fn loop_scans(plan: &Plan, i: usize) -> Option<Hint> {
    if plan.steps[i].kind() != StepKind::Join(JoinMethod::NestedLoop) {
        return None;
    }
    let children = plan.children(i);
    let (outer, inner) = children.split_first()?;
    inner.iter().find_map(|&j| {
        let s = &plan.steps[j];
        let scan = match (s.kind(), plan.children(j).as_slice()) {
            (StepKind::Scan, _) => s,
            (StepKind::Filter, [c]) if plan.steps[*c].kind() == StepKind::Scan => {
                &plan.steps[*c]
            }
            _ => return None,
        };
        let (times, about) = match s.loops {
            Some(loops) => (loops, ""),
            None => (plan.steps[*outer].estimated_rows?, "about "),
        };
        (times >= 100.0).then(|| Hint {
            step: j,
            text: format!(
                "A nested loop reads all of {} once for each row of its other side: {about}{} times.",
                name(scan).unwrap_or("a table"),
                count(times)
            ),
            sql: None,
        })
    })
}

/// The table's name, or the alias the plan calls it by.
fn name(s: &PlanStep) -> Option<&str> {
    s.table.as_deref().or(s.alias.as_deref())
}

fn table_ref(s: &PlanStep, table: &str) -> TableRef {
    match &s.schema {
        Some(schema) => TableRef::in_schema(schema.clone(), table),
        None => TableRef::new(table),
    }
}

fn count(n: f64) -> String {
    thousands(n.max(0.0).round() as u64)
}

/// The columns a condition compares with a constant, when that is all it
/// does: `(o.status = 'open'::text)`, `((a = 1) AND (b = $1))`. Anything
/// else (a function, a range, an OR) gives `None`: an index on the bare
/// columns might not help it.
fn equal_columns(condition: &str) -> Option<Vec<String>> {
    let mut columns: Vec<String> = Vec::new();
    for part in strip_parens(condition).split(" AND ") {
        let (left, right) = strip_parens(part).split_once(" = ")?;
        let column = left.rsplit('.').next()?;
        let plain = !column.is_empty()
            && column
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !column.starts_with(|c: char| c.is_ascii_digit());
        let constant =
            right.starts_with(['\'', '$', '-']) || right.starts_with(|c: char| c.is_ascii_digit());
        if !plain || !constant {
            return None;
        }
        if !columns.iter().any(|c| c == column) {
            columns.push(column.to_string());
        }
    }
    Some(columns)
}

/// `((a))` → `a`, when the outer parentheses wrap all of it.
fn strip_parens(s: &str) -> &str {
    let mut s = s.trim();
    while let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        // `(a) AND (b)`: the first `(` closes before the end.
        let mut depth = 0;
        let wraps = inner.chars().all(|c| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            depth >= 0
        });
        if !wraps {
            break;
        }
        s = inner.trim();
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::fmt::Write as _;

    use rt_core::{Product, ServerInfo, Version};

    use super::super::tests::{fixture, one_value};
    use super::*;

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(17, 0, 0),
        })
        .unwrap()
    }

    fn listed(d: &Dialect, plan: &Plan) -> String {
        let mut out = String::new();
        for h in hints(d, plan) {
            let _ = writeln!(
                out,
                "step {} ({}): {}",
                h.step, plan.steps[h.step].operation, h.text
            );
            if let Some(sql) = h.sql {
                let _ = writeln!(out, "    {sql}");
            }
        }
        out
    }

    /// Every saved plan's hints, one snapshot an engine.
    #[test]
    fn saved_plans() {
        let names = [
            "scan_filter",
            "pk_lookup",
            "func_on_index",
            "join_agg",
            "nested",
            "cte_sort",
            "sort_items",
        ];
        for (prefix, column, ext, product) in [
            ("pg17", "QUERY PLAN", "json", Product::Postgres),
            ("my84", "EXPLAIN", "tree", Product::MySql),
            ("maria", "ANALYZE", "json", Product::MariaDb),
        ] {
            let d = dialect(product);
            let mut all = String::new();
            for name in names {
                for file in [
                    format!("{prefix}_{name}.{ext}"),
                    format!("{prefix}_{name}_analyze.{ext}"),
                ] {
                    let plan = one_value(column, &fixture(&file));
                    let _ = writeln!(all, "== {file}\n{}", listed(&d, &plan));
                }
            }
            insta::assert_snapshot!(format!("hints_{prefix}"), all);
        }
    }

    /// Statistics read before most rows went in; a nested loop with nothing
    /// to remember its inner side by (Postgres told not to hash, merge or
    /// materialise).
    #[test]
    fn stale_statistics_and_loops() {
        let d = dialect(Product::Postgres);
        let mut all = String::new();
        for file in [
            "pg17_stale_analyze.json",
            "pg17_loop_scan.json",
            "pg17_loop_scan_analyze.json",
        ] {
            let plan = one_value("QUERY PLAN", &fixture(file));
            let _ = writeln!(all, "== {file}\n{}", listed(&d, &plan));
        }
        insta::assert_snapshot!(all);
    }

    #[test]
    fn equal_columns_only_for_plain_equalities() {
        let cols = |c: &str| equal_columns(c);
        assert_eq!(cols("(orders.status = 'open'::text)").unwrap(), ["status"]);
        assert_eq!(cols("((a = 1) AND (o.b = $1))").unwrap(), ["a", "b"]);
        assert_eq!(cols("(lower(email) = 'x'::text)"), None);
        assert_eq!(cols("(id < 100)"), None);
        assert_eq!(cols("((a = 1) OR (b = 2))"), None);
        assert_eq!(cols("(a = b.c)"), None, "a join, not a constant");
        assert_eq!(strip_parens("(a) AND (b)"), "(a) AND (b)");
    }

    /// A hint's SQL is quoted for its engine.
    #[test]
    fn sql_is_quoted() {
        let mut scan = PlanStep {
            kind: Some(StepKind::Scan),
            operation: "Seq Scan".into(),
            table: Some("order lines".into()),
            schema: Some("shop".into()),
            actual_rows: Some(10.0),
            rows_removed: Some(5000.0),
            estimated_rows: Some(10.0),
            loops: Some(1.0),
            condition: Some("(state = 'x')".into()),
            ..PlanStep::default()
        };
        let plan = Plan {
            steps: vec![scan.clone()],
            analyzed: true,
            ..Plan::default()
        };
        let h = &hints(&dialect(Product::Postgres), &plan)[0];
        assert_eq!(
            h.sql.as_deref(),
            Some(r#"CREATE INDEX "order lines_state_idx" ON "shop"."order lines" ("state")"#)
        );
        scan.estimated_rows = Some(1.0);
        scan.actual_rows = Some(5000.0);
        scan.rows_removed = None;
        let plan = Plan {
            steps: vec![scan],
            analyzed: true,
            ..Plan::default()
        };
        let h = &hints(&dialect(Product::MySql), &plan)[0];
        assert_eq!(h.sql.as_deref(), Some("ANALYZE TABLE `shop`.`order lines`"));
    }
}
