//! A pending revision's numbered lines: each changed cell of a saved row,
//! each row to delete, each new row, numbered in the order the revision
//! runs them (deletes, updates, inserts). Pure: the grid draws their
//! deltas and clouds, the revision table lists them.

use rt_core::{ChangeSet, Value};

use crate::model::text::short;

/// What a line changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Column `column` of the saved row loaded as `row`.
    Cell { row: Vec<Value>, column: usize },
    /// The saved row loaded as `row`.
    Delete { row: Vec<Value> },
    /// The new row `id`.
    Insert { id: u64 },
}

/// One numbered line. Its number is its place in [`lines`], from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub target: Target,
    /// "orders 10480 · customer", "Delete orders 10490", "Insert into orders".
    pub title: String,
    /// "Kea Couriers → Harbour Freight", "the whole row", "customer = z · 7 DEFAULT".
    pub detail: String,
}

/// A value as a line shows it: NULL as the word, a document's absent
/// field as "missing", text cut to 30 characters.
fn shown(v: &Value) -> String {
    if *v == Value::Missing {
        return crate::model::grid::MISSING.into();
    }
    // Only the start: lines are made every frame the revision shows.
    match v.grid_prefix(crate::model::text::SHOWN) {
        None => "NULL".into(),
        Some(t) => short(&t.replace('\n', "↵")),
    }
}

/// `changes`' lines, for `table` whose columns are `names` (the change
/// set's column order).
pub fn lines(changes: &ChangeSet, names: &[String], table: &str) -> Vec<Line> {
    let name = |i: usize| names.get(i).map_or("?", String::as_str);
    let key = |row: &[Value]| {
        let parts: Vec<String> = changes
            .key()
            .iter()
            .map(|&i| row.get(i).map_or_else(|| "?".into(), shown))
            .collect();
        format!("{table} {}", parts.join(", "))
    };
    let mut out = Vec::new();
    for row in changes.deletes() {
        out.push(Line {
            target: Target::Delete { row: row.to_vec() },
            title: format!("Delete {}", key(row)),
            detail: "the whole row".into(),
        });
    }
    for edit in changes.updates() {
        let mut columns: Vec<usize> = edit.cells.keys().chain(&edit.defaults).copied().collect();
        columns.sort_unstable();
        for column in columns {
            let from = edit.loaded.get(column).map_or_else(|| "?".into(), shown);
            let to = edit
                .cells
                .get(&column)
                .map_or_else(|| "DEFAULT".into(), shown);
            out.push(Line {
                target: Target::Cell {
                    row: edit.loaded.clone(),
                    column,
                },
                title: format!("{} · {}", key(&edit.loaded), name(column)),
                detail: format!("{from} → {to}"),
            });
        }
    }
    for row in changes.inserts() {
        let set: Vec<String> = row
            .cells
            .iter()
            .map(|(&i, v)| format!("{} = {}", name(i), shown(v)))
            .collect();
        let defaults = names.len().saturating_sub(row.cells.len());
        let detail = match (set.is_empty(), defaults) {
            (true, _) => "all DEFAULT".to_string(),
            (false, 0) => set.join(" · "),
            (false, n) => format!("{} · {n} DEFAULT", set.join(" · ")),
        };
        out.push(Line {
            target: Target::Insert { id: row.id },
            title: format!("Insert into {table}"),
            detail,
        });
    }
    out
}

/// The lines each statement of the revision makes, as indexes into
/// `lines`, in run order: a row's cell lines share its one UPDATE; a
/// delete or an insert is a statement of its own.
pub fn statements(lines: &[Line]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut row_of_last: Option<&[Value]> = None;
    for (n, l) in lines.iter().enumerate() {
        match &l.target {
            Target::Cell { row, .. } if row_of_last == Some(row.as_slice()) => {
                if let Some(g) = out.last_mut() {
                    g.push(n);
                }
            }
            Target::Cell { row, .. } => {
                row_of_last = Some(row);
                out.push(vec![n]);
            }
            _ => {
                row_of_last = None;
                out.push(vec![n]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use super::*;

    fn t(s: &str) -> Value {
        Value::text(s)
    }

    /// Deletes, then each changed cell row by row (a DEFAULT among them,
    /// in column order), then inserts; edits of a deleted row are no line.
    #[test]
    fn a_removed_field_is_missing() {
        assert_eq!(shown(&Value::Missing), "missing");
        assert_eq!(shown(&Value::Null), "NULL");
    }

    #[test]
    fn numbered_in_run_order() {
        let names: Vec<String> = ["id", "customer", "notes"].map(String::from).to_vec();
        let a = vec![t("1"), t("Kea"), Value::Null];
        let b = vec![t("2"), t("Ngata"), t("x")];
        let gone = vec![t("3"), t("Cy"), Value::Null];
        let mut c = ChangeSet::new(vec![0]);
        c.edit(&b, 2, Value::Null).unwrap();
        c.set_default(&b, 1).unwrap();
        c.set_default(&a, 2).unwrap();
        c.edit(&a, 1, t(&"long ".repeat(10))).unwrap();
        c.edit(&gone, 1, t("unused")).unwrap();
        c.delete(&gone).unwrap();
        c.insert_with(BTreeMap::from([(1, t("z"))]));
        c.insert();
        let got: Vec<(String, String)> = lines(&c, &names, "orders")
            .into_iter()
            .map(|l| (l.title, l.detail))
            .collect();
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            got,
            vec![
                s("Delete orders 3", "the whole row"),
                s("orders 2 · customer", "Ngata → DEFAULT"),
                s("orders 2 · notes", "x → NULL"),
                s(
                    "orders 1 · customer",
                    "Kea → long long long long long long …"
                ),
                s("orders 1 · notes", "NULL → DEFAULT"),
                s("Insert into orders", "customer = z · 2 DEFAULT"),
                s("Insert into orders", "all DEFAULT"),
            ]
        );
        // One statement per row: the delete, each edited row's UPDATE,
        // each insert.
        assert_eq!(
            statements(&lines(&c, &names, "orders")),
            vec![vec![0], vec![1, 2], vec![3, 4], vec![5], vec![6]]
        );
    }
}
