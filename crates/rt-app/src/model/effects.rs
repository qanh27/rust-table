//! What issuing a revision does beyond its own statements: the table's
//! triggers its inserts, updates and deletes fire, and the rows of other
//! tables its deletes reach through their `ON DELETE` actions. The review
//! sheet shows these as notes; they don't change what is sent.

use rt_core::{ChangeSet, Relations, TableRef, Trigger};
use rt_sql::relations::Link;

/// The most keys followed from one delete: each is a `COUNT(*)` read.
pub const REACH_MAX: usize = 20;

/// How deep deletes are followed through `ON DELETE CASCADE`.
pub const REACH_DEPTH: usize = 3;

/// One line per trigger that `changes` fires: "orders_touch runs before
/// each update".
pub fn fired(triggers: &[Trigger], changes: &ChangeSet) -> Vec<String> {
    let mut doing = Vec::new();
    if !changes.inserts().is_empty() {
        doing.push("INSERT");
    }
    if changes.updates().next().is_some() {
        doing.push("UPDATE");
    }
    if changes.deletes().next().is_some() {
        doing.push("DELETE");
    }
    triggers
        .iter()
        .filter_map(|t| {
            let events: Vec<String> = doing
                .iter()
                .filter(|d| t.events.iter().any(|e| e.to_uppercase().starts_with(*d)))
                .map(|d| d.to_lowercase())
                .collect();
            (!events.is_empty()).then(|| {
                format!(
                    "Trigger {} runs {} each {}.",
                    t.name,
                    t.timing.to_lowercase(),
                    events.join(" and ")
                )
            })
        })
        .collect()
}

/// What a key into the deleted rows does to the rows that refer to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Cascade,
    SetNull,
    SetDefault,
    /// `RESTRICT`, `NO ACTION` or none: the delete fails while rows refer.
    Blocks,
}

impl Action {
    fn of(on_delete: Option<&str>) -> Action {
        match on_delete.map(|a| a.to_uppercase()).as_deref() {
            Some("CASCADE") => Action::Cascade,
            Some("SET NULL") => Action::SetNull,
            Some("SET DEFAULT") => Action::SetDefault,
            _ => Action::Blocks,
        }
    }
}

/// Rows a delete reaches: the keys followed from the deleted table, the
/// last one's child being the rows counted, and what that key does.
#[derive(Debug, Clone)]
pub struct Reach {
    pub links: Vec<Link>,
    pub action: Action,
}

/// The same table, as the catalog and the grid name it: the database
/// part counts only when both give one.
fn same(a: &TableRef, b: &TableRef) -> bool {
    a.name == b.name
        && a.schema == b.schema
        && (a.database.is_none() || b.database.is_none() || a.database == b.database)
}

/// Every declared key into `table`, and through CASCADE ones the keys
/// into those tables, up to `depth` levels and [`REACH_MAX`] keys.
pub fn delete_reach(relations: &Relations, table: &TableRef, depth: usize) -> Vec<Reach> {
    let mut out = Vec::new();
    let mut frontier: Vec<Vec<Link>> = vec![Vec::new()];
    for _ in 0..depth {
        let mut next = Vec::new();
        for path in frontier {
            let at = path.last().map_or(table, |l| &l.child);
            for t in &relations.tables {
                for f in t.foreign_keys.iter().filter(|f| same(&f.references, at)) {
                    if path
                        .iter()
                        .any(|l| same(&l.child, &t.table) && l.columns == f.columns)
                    {
                        continue;
                    }
                    if out.len() == REACH_MAX {
                        return out;
                    }
                    let mut links = path.clone();
                    links.push(Link {
                        child: t.table.clone(),
                        columns: f.columns.clone(),
                        parent: at.clone(),
                        referenced: f.referenced_columns.clone(),
                    });
                    // The same key declared twice reaches the same rows.
                    if out.iter().any(|r: &Reach| r.links == links) {
                        continue;
                    }
                    let action = Action::of(f.on_delete.as_deref());
                    // A table's key into itself cascades no further here.
                    if action == Action::Cascade && !same(&t.table, at) {
                        next.push(links.clone());
                    }
                    out.push(Reach { links, action });
                }
            }
        }
        frontier = next;
    }
    out
}

/// How a reach's count stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Counting,
    Rows(u64),
    /// Not counted within the time limit, or the read failed.
    Unknown,
}

/// Row detail's "Referenced by" line for a key into the row: "order_lines:
/// 4". The key's columns follow the table's name when `named` (the table
/// has more than one key into the row).
pub fn referenced_line(link: &Link, named: bool, count: Count) -> String {
    let table = if named {
        format!("{} ({})", link.child.name, link.columns.join(", "))
    } else {
        link.child.name.clone()
    };
    match count {
        Count::Counting => format!("{table}: counting…"),
        Count::Rows(n) => format!("{table}: {}", crate::model::text::thousands(n)),
        Count::Unknown => format!("{table}: couldn't count"),
    }
}

/// The sheet's line for `r`, or none when no rows are reached.
pub fn reach_note(r: &Reach, count: Count) -> Option<String> {
    let last = r.links.last()?;
    let rows = match count {
        Count::Rows(0) => return None,
        Count::Rows(n) => crate::model::text::plural(n, "row"),
        Count::Counting => "counting… rows".into(),
        Count::Unknown => "rows (couldn't count in time)".into(),
    };
    let child = &last.child.name;
    let through = match r.links.len() {
        1 => String::new(),
        _ => format!(
            ", through {}",
            r.links[..r.links.len() - 1]
                .iter()
                .map(|l| l.child.name.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        ),
    };
    let columns = last.columns.join(", ");
    Some(match r.action {
        Action::Cascade => format!("Also deletes {rows} of {child} (on delete cascade{through})."),
        Action::SetNull => format!("Sets {child}.{columns} to NULL in {rows}{through}."),
        Action::SetDefault => format!("Sets {child}.{columns} to its default in {rows}{through}."),
        Action::Blocks => {
            format!("Blocked while {rows} of {child} refer to these{through}: the delete fails.")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::overview::graph::tests::keys;
    use rt_core::{Value, ViewSource};

    #[test]
    fn referenced_lines_name_the_table_and_count() {
        let link = Link {
            child: TableRef::new("orders"),
            columns: vec!["billing_id".into()],
            parent: TableRef::new("customers"),
            referenced: vec!["id".into()],
        };
        assert_eq!(
            referenced_line(&link, false, Count::Rows(1200)),
            "orders: 1,200"
        );
        assert_eq!(
            referenced_line(&link, true, Count::Counting),
            "orders (billing_id): counting…"
        );
        assert_eq!(
            referenced_line(&link, false, Count::Unknown),
            "orders: couldn't count"
        );
    }

    fn shop() -> Relations {
        Relations {
            tables: vec![
                keys("customers", &["id"], &[]),
                keys(
                    "order_lines",
                    &["id"],
                    &[
                        ("order_id", "orders", "CASCADE"),
                        ("product_id", "products", ""),
                    ],
                ),
                keys(
                    "orders",
                    &["id"],
                    &[("customer_id", "customers", "CASCADE")],
                ),
                keys("payments", &["id"], &[("order_id", "orders", "SET NULL")]),
                keys("staff", &["id"], &[("boss_id", "staff", "CASCADE")]),
                // Declared twice (MariaDB keeps an inline REFERENCES too).
                keys(
                    "refunds",
                    &["id"],
                    &[
                        ("order_id", "orders", "CASCADE"),
                        ("order_id", "orders", "CASCADE"),
                    ],
                ),
                keys("products", &["id"], &[]),
            ],
            views: Vec::<ViewSource>::new(),
        }
    }

    fn ends(r: &[Reach]) -> Vec<(String, Action)> {
        r.iter()
            .map(|r| (r.links.last().unwrap().child.name.clone(), r.action))
            .collect()
    }

    #[test]
    fn deletes_reach_through_cascades_only() {
        let r = delete_reach(&shop(), &TableRef::new("customers"), REACH_DEPTH);
        assert_eq!(
            ends(&r),
            [
                ("orders".to_string(), Action::Cascade),
                ("order_lines".to_string(), Action::Cascade),
                ("payments".to_string(), Action::SetNull),
                ("refunds".to_string(), Action::Cascade),
            ]
        );
        assert_eq!(r[1].links.len(), 2);
        assert_eq!(
            ends(&delete_reach(&shop(), &TableRef::new("products"), 3)),
            [("order_lines".to_string(), Action::Blocks)]
        );
        assert!(delete_reach(&shop(), &TableRef::new("order_lines"), 3).is_empty());
        // A self-reference is followed once.
        assert_eq!(delete_reach(&shop(), &TableRef::new("staff"), 3).len(), 1);
    }

    #[test]
    fn notes_say_what_happens() {
        let r = delete_reach(&shop(), &TableRef::new("customers"), REACH_DEPTH);
        assert_eq!(
            reach_note(&r[1], Count::Rows(4)).unwrap(),
            "Also deletes 4 rows of order_lines (on delete cascade, through orders)."
        );
        assert_eq!(
            reach_note(&r[2], Count::Unknown).unwrap(),
            "Sets payments.order_id to NULL in rows (couldn't count in time), through orders."
        );
        assert!(reach_note(&r[0], Count::Rows(0)).is_none());
    }

    #[test]
    fn triggers_fire_on_their_events() {
        let t = |name: &str, events: &[&str]| Trigger {
            name: name.into(),
            timing: "BEFORE".into(),
            events: events.iter().map(|e| e.to_string()).collect(),
        };
        let triggers = [t("touch", &["UPDATE"]), t("audit", &["INSERT", "DELETE"])];
        let mut changes = ChangeSet::new(vec![0]);
        let row = [Value::text("1"), Value::text("a")];
        changes.edit(&row, 1, Value::text("b")).unwrap();
        assert_eq!(
            fired(&triggers, &changes),
            ["Trigger touch runs before each update."]
        );
        changes.delete(&row).unwrap();
        assert_eq!(
            fired(&triggers, &changes),
            ["Trigger audit runs before each delete."]
        );
    }
}
