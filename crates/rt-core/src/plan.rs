//! A query plan, the same for every engine: a tree of steps, kept flat in
//! pre-order with each step's depth, as the Explain tab draws it.

/// What a step does, as one of a fixed list; the server's own name for it
/// is `PlanStep::operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Reads every row of a table.
    Scan,
    /// Finds rows through an index, then reads them from the table.
    IndexScan,
    /// Answers from the index alone.
    IndexOnlyScan,
    Join(JoinMethod),
    Sort,
    Aggregate,
    Limit,
    /// Keeps the rows that pass a condition (a step of its own on MySQL).
    Filter,
    Subquery,
    Cte,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinMethod {
    NestedLoop,
    Hash,
    Merge,
    Other,
}

/// One step. Numbers are `None` where the server didn't give them; rows,
/// times and loops are per loop, as servers report them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanStep {
    /// 0 for the top step.
    pub depth: usize,
    pub kind: Option<StepKind>,
    /// The server's name for it: "Seq Scan", "Hash Join", "Table scan".
    pub operation: String,
    /// The table (or CTE) it reads, where the plan names it (MySQL's
    /// plans name only the alias).
    pub table: Option<String>,
    pub schema: Option<String>,
    pub alias: Option<String>,
    pub index: Option<String>,
    pub estimated_rows: Option<f64>,
    /// Including its children's, in the server's own units.
    pub cost: Option<f64>,
    pub actual_rows: Option<f64>,
    pub loops: Option<f64>,
    /// Milliseconds to the step's last row, including its children's.
    pub time_ms: Option<f64>,
    /// Rows its condition read and dropped, per loop.
    pub rows_removed: Option<f64>,
    pub condition: Option<String>,
    pub join_condition: Option<String>,
    /// A sort or hash that wrote to disk: the kilobytes it used there.
    pub spilled_kb: Option<f64>,
    /// Everything else the server said, labelled.
    pub details: Vec<(String, String)>,
}

impl PlanStep {
    pub fn kind(&self) -> StepKind {
        self.kind.unwrap_or(StepKind::Other)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
    /// The statement ran (EXPLAIN ANALYZE): actual numbers are there.
    pub analyzed: bool,
    pub planning_ms: Option<f64>,
    pub execution_ms: Option<f64>,
}

impl Plan {
    /// The indexes of step `i`'s direct children.
    pub fn children(&self, i: usize) -> Vec<usize> {
        let Some(parent) = self.steps.get(i) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (j, s) in self.steps.iter().enumerate().skip(i + 1) {
            if s.depth <= parent.depth {
                break;
            }
            if s.depth == parent.depth + 1 {
                out.push(j);
            }
        }
        out
    }

    /// Step `i`'s own share of the whole, from 0 to 1: of the time where
    /// the plan was analysed, else of the cost. Its own is its total less
    /// its children's; `None` where the numbers aren't there.
    pub fn share(&self, i: usize) -> Option<f64> {
        let measure = |s: &PlanStep| {
            if self.analyzed {
                s.time_ms.map(|t| t * s.loops.unwrap_or(1.0))
            } else {
                s.cost
            }
        };
        let total: f64 = self
            .steps
            .iter()
            .filter(|s| s.depth == 0)
            .filter_map(measure)
            .sum();
        if total <= 0.0 {
            return None;
        }
        let own = measure(self.steps.get(i)?)?;
        let children: f64 = self
            .children(i)
            .into_iter()
            .filter_map(|c| measure(&self.steps[c]))
            .sum();
        Some(((own - children).max(0.0) / total).min(1.0))
    }

    /// The steps that take the largest shares: at most three, each at
    /// least a fifth of the whole.
    pub fn costliest(&self) -> Vec<usize> {
        let mut shares: Vec<(usize, f64)> = (0..self.steps.len())
            .filter_map(|i| self.share(i).map(|s| (i, s)))
            .filter(|(_, s)| *s >= 0.2)
            .collect();
        shares.sort_by(|a, b| b.1.total_cmp(&a.1));
        shares.into_iter().take(3).map(|(i, _)| i).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(depth: usize, cost: f64) -> PlanStep {
        PlanStep {
            depth,
            cost: Some(cost),
            ..PlanStep::default()
        }
    }

    #[test]
    fn shares_are_each_steps_own_part() {
        // Hash Join 100 = Seq Scan 60 + Hash 30 (+ its own 10); Hash = Scan 25 + 5.
        let plan = Plan {
            steps: vec![step(0, 100.0), step(1, 60.0), step(1, 30.0), step(2, 25.0)],
            ..Plan::default()
        };
        assert_eq!(plan.children(0), [1, 2]);
        assert_eq!(plan.children(2), [3]);
        assert_eq!(plan.children(3), Vec::<usize>::new());
        let shares: Vec<_> = (0..4).map(|i| plan.share(i).unwrap()).collect();
        assert_eq!(shares, [0.1, 0.6, 0.05, 0.25]);
        assert_eq!(plan.costliest(), [1, 3]);
    }

    #[test]
    fn analysed_shares_count_loops() {
        let mut outer = step(0, 0.0);
        outer.time_ms = Some(10.0);
        let mut inner = step(1, 0.0);
        inner.time_ms = Some(0.02);
        inner.loops = Some(400.0);
        let plan = Plan {
            steps: vec![outer, inner],
            analyzed: true,
            ..Plan::default()
        };
        assert_eq!(plan.share(1), Some(0.8));
        assert!((plan.share(0).unwrap() - 0.2).abs() < 1e-9);
    }

    #[test]
    fn no_numbers_no_share() {
        let plan = Plan {
            steps: vec![PlanStep::default()],
            ..Plan::default()
        };
        assert_eq!(plan.share(0), None);
        assert!(plan.costliest().is_empty());
    }
}
