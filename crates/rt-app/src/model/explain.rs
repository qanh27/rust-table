//! The Explain tab: a plan read from an explain result, and the words and
//! numbers its tree, details and hints show. No GPUI.

use rt_core::{Plan, PlanStep, Value};
use rt_sql::Dialect;
use rt_sql::plan::Hint;

use crate::model::text::thousands;

/// A plan read, with what is drawn from it once.
#[derive(Debug, Clone, PartialEq)]
pub struct Explained {
    pub plan: Plan,
    pub hints: Vec<Hint>,
    /// The steps taking the largest shares, marked in the tree.
    pub costliest: Vec<usize>,
}

/// One line of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow {
    pub depth: usize,
    pub name: String,
    /// "120 rows (est. 121)", "est. 4,821 rows", "1 row × 296".
    pub rows: String,
    /// Its own share of the whole, 0 to 1.
    pub share: Option<f64>,
    pub costly: bool,
    pub hinted: bool,
}

impl Explained {
    /// The plan in an explain result; `None` for a result none of the
    /// readers knows (it is shown as text).
    pub fn read(d: &Dialect, columns: &[String], rows: &[Vec<Value>]) -> Option<Self> {
        let plan = rt_sql::plan::parse(columns, rows)?;
        let hints = rt_sql::plan::hints(d, &plan);
        let costliest = plan.costliest();
        Some(Self {
            plan,
            hints,
            costliest,
        })
    }

    pub fn len(&self) -> usize {
        self.plan.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plan.steps.is_empty()
    }

    pub fn row(&self, i: usize) -> Option<TreeRow> {
        let s = self.plan.steps.get(i)?;
        Some(TreeRow {
            depth: s.depth,
            name: step_name(s),
            rows: rows_text(s, self.plan.analyzed),
            share: self.plan.share(i),
            costly: self.costliest.contains(&i),
            hinted: self.hints.iter().any(|h| h.step == i),
        })
    }

    /// Above the tree: what kind of plan it is and how long it took.
    pub fn summary(&self) -> String {
        let steps = match self.len() {
            1 => "1 step".to_string(),
            n => format!("{} steps", thousands(n as u64)),
        };
        let measure = if self.plan.analyzed {
            "share of time"
        } else {
            "share of estimated cost"
        };
        match (self.plan.analyzed, self.plan.execution_ms) {
            (true, Some(ms)) => format!("Ran in {} · {steps} · bars: {measure}", ms_text(ms)),
            (true, None) => format!("Ran · {steps} · bars: {measure}"),
            (false, _) => format!("Estimated, not run · {steps} · bars: {measure}"),
        }
    }

    /// Step `i`'s numbers and text in labelled lines: its own fields
    /// first, then everything else the server said.
    pub fn details(&self, i: usize) -> Vec<(String, String)> {
        let Some(s) = self.plan.steps.get(i) else {
            return Vec::new();
        };
        let number = |v: f64| {
            if v.fract() == 0.0 || v >= 100.0 {
                thousands(v.max(0.0).round() as u64)
            } else {
                format!("{:.2}", v)
            }
        };
        let mut out: Vec<(String, String)> = Vec::new();
        let mut line = |label: &str, value: Option<String>| {
            if let Some(v) = value {
                out.push((label.to_string(), v));
            }
        };
        line("Operation", Some(s.operation.clone()));
        let table = match (&s.schema, &s.table) {
            (Some(schema), Some(t)) => Some(format!("{schema}.{t}")),
            (None, t) => t.clone(),
            (Some(_), None) => None,
        };
        line("Table", table);
        line(
            "Alias",
            s.alias.clone().filter(|a| Some(a) != s.table.as_ref()),
        );
        line("Index", s.index.clone());
        line("Estimated rows", s.estimated_rows.map(number));
        line("Cost", s.cost.map(number));
        line("Rows", s.actual_rows.map(number));
        line("Loops", s.loops.map(number));
        line("Time", s.time_ms.map(ms_text));
        line("Rows removed by condition", s.rows_removed.map(number));
        line("Condition", s.condition.clone());
        line("Join condition", s.join_condition.clone());
        line(
            "Written to disk",
            s.spilled_kb.map(|kb| format!("{} kB", number(kb))),
        );
        line(
            "Share",
            self.plan
                .share(i)
                .map(|f| format!("{}%", (f * 100.0).round())),
        );
        out.extend(s.details.iter().cloned());
        out
    }

    /// The hints about step `i`.
    pub fn hints_for(&self, i: usize) -> impl Iterator<Item = &Hint> {
        self.hints.iter().filter(move |h| h.step == i)
    }
}

/// "Seq Scan on orders o", "Index Scan on customers using customers_pkey":
/// the server's name, with the table and index where it doesn't say them.
pub fn step_name(s: &PlanStep) -> String {
    let mut name = s.operation.clone();
    if let Some(table) = &s.table
        && !name.contains(table.as_str())
    {
        name.push_str(" on ");
        name.push_str(table);
        if let Some(alias) = s.alias.as_ref().filter(|a| *a != table) {
            name.push(' ');
            name.push_str(alias);
        }
    }
    if let Some(index) = &s.index
        && !name.contains(index.as_str())
    {
        name.push_str(" using ");
        name.push_str(index);
    }
    name
}

fn rows_text(s: &PlanStep, analyzed: bool) -> String {
    let n = |v: f64| thousands(v.max(0.0).round() as u64);
    let unit = |v: f64| if v.round() == 1.0 { "row" } else { "rows" };
    let loops = s
        .loops
        .filter(|l| *l > 1.0)
        .map(|l| format!(" × {}", n(l)))
        .unwrap_or_default();
    match (analyzed, s.actual_rows, s.estimated_rows) {
        (true, _, _) if s.loops == Some(0.0) => "never ran".into(),
        (true, Some(a), Some(e)) => format!("{} {} (est. {}){loops}", n(a), unit(a), n(e)),
        (true, Some(a), None) => format!("{} {}{loops}", n(a), unit(a)),
        (_, _, Some(e)) => format!("est. {} {}", n(e), unit(e)),
        _ => String::new(),
    }
}

/// 0.42 → "0.42 ms", 1,234.5 → "1.23 s".
pub fn ms_text(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else if ms >= 10.0 {
        format!("{:.1} ms", ms)
    } else {
        format!("{:.2} ms", ms)
    }
}

/// The Analyze statement for a plan ⌘⌥E showed: its statement, a read,
/// behind the dialect's EXPLAIN ANALYZE. `None` where it can't be: a write,
/// an EXPLAIN typed by hand, an engine without one, a plan already timed.
pub fn analyze_of(d: &Dialect, explained_sql: &str, plan: Option<&Explained>) -> Option<String> {
    if plan.is_some_and(|p| p.plan.analyzed) {
        return None;
    }
    let statement = rt_sql::classify::explained_statement(d, explained_sql)?;
    rt_sql::classify::analyze_statement(d, statement)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use rt_core::{Product, ServerInfo, Version};

    use super::*;

    fn pg() -> Dialect {
        Dialect::for_server(&ServerInfo {
            product: Product::Postgres,
            version: Version::new(17, 0, 0),
        })
        .unwrap()
    }

    fn fixture(name: &str) -> Explained {
        let path = format!(
            "{}/../rt-sql/tests/fixtures/plans/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        Explained::read(
            &pg(),
            &["QUERY PLAN".to_string()],
            &[vec![Value::text(text.trim_end())]],
        )
        .unwrap()
    }

    #[test]
    fn tree_rows_and_summary() {
        let e = fixture("pg17_join_agg_analyze.json");
        assert_eq!(
            e.summary(),
            "Ran in 10.0 ms · 7 steps · bars: share of time"
        );
        let rows: Vec<TreeRow> = (0..e.len()).map(|i| e.row(i).unwrap()).collect();
        assert_eq!(rows[0].name, "Limit");
        assert_eq!(rows[0].rows, "10 rows (est. 10)");
        assert_eq!(rows[4].name, "Seq Scan on orders o");
        assert_eq!(rows[4].depth, 4);
        assert!(rows[3].costly, "the hash join takes the most time");
        assert!(rows[6].hinted, "customers: most rows dropped");
        let plain = fixture("pg17_join_agg.json");
        assert!(plain.summary().starts_with("Estimated, not run · 7 steps"));
        assert_eq!(plain.row(4).unwrap().rows, "est. 48,210 rows");
    }

    #[test]
    fn details_label_every_number() {
        let e = fixture("pg17_join_agg_analyze.json");
        let d = e.details(6);
        let get = |label: &str| {
            d.iter()
                .find(|(l, _)| l == label)
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("{label} in {d:?}"))
        };
        assert_eq!(get("Table"), "public.customers");
        assert_eq!(get("Alias"), "c");
        assert_eq!(get("Rows removed by condition"), "4,500");
        assert_eq!(get("Condition"), "(c.country = 'NZ'::text)");
        assert_eq!(get("Loops"), "1");
        assert!(
            d.iter().any(|(l, _)| l == "Shared Hit Blocks"),
            "the server's own"
        );
    }

    #[test]
    fn analyze_only_for_a_read_explain_showed() {
        let d = pg();
        let explained = rt_sql::classify::explain_statement(&d, "SELECT 1");
        assert_eq!(
            analyze_of(&d, &explained, None).as_deref(),
            Some("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, VERBOSE) SELECT 1")
        );
        let write = rt_sql::classify::explain_statement(&d, "DELETE FROM t");
        assert_eq!(analyze_of(&d, &write, None), None);
        assert_eq!(analyze_of(&d, "EXPLAIN SELECT 1", None), None, "typed");
        let timed = fixture("pg17_join_agg_analyze.json");
        assert_eq!(analyze_of(&d, &explained, Some(&timed)), None);
    }

    #[test]
    fn times() {
        assert_eq!(ms_text(0.418), "0.42 ms");
        assert_eq!(ms_text(67.15), "67.2 ms");
        assert_eq!(ms_text(1234.5), "1.23 s");
    }

    /// A plan of a thousand steps (a big partitioned table) is read, and
    /// its hints found, well inside a frame.
    #[test]
    fn a_thousand_steps_read_quickly() {
        let scans: Vec<String> = (0..1000)
            .map(|i| {
                format!(
                    r#"{{"Node Type": "Seq Scan", "Relation Name": "part_{i}", "Schema": "public", "Alias": "p{i}", "Total Cost": 10.0, "Plan Rows": 100, "Actual Rows": 1, "Actual Loops": 1, "Actual Total Time": 0.01, "Rows Removed by Filter": 2000, "Filter": "(v = 1)"}}"#
                )
            })
            .collect();
        let json = format!(
            r#"[{{"Plan": {{"Node Type": "Append", "Total Cost": 10000.0, "Plan Rows": 1000, "Actual Rows": 1000, "Actual Loops": 1, "Actual Total Time": 12.0, "Plans": [{}]}}, "Execution Time": 12.5}}]"#,
            scans.join(",")
        );
        let started = std::time::Instant::now();
        let e = Explained::read(
            &pg(),
            &["QUERY PLAN".to_string()],
            &[vec![Value::text(&json)]],
        )
        .unwrap();
        let rows: Vec<_> = (0..e.len()).filter_map(|i| e.row(i)).collect();
        let took = started.elapsed();
        assert_eq!(rows.len(), 1001);
        assert_eq!(e.hints.len(), 1000);
        assert!(took.as_millis() < 250, "{took:?} in a debug build");
    }
}
