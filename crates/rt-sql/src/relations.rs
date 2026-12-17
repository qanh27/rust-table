//! Statements that follow foreign keys: the JOIN text for a chain of keys
//! (the overview's join paths), and counts of the rows a chain of keys
//! reaches from rows picked by their key (what a delete cascades to, and a
//! row's "Referenced by" counts).

use rt_core::{TableRef, Value};

use crate::write::{KeyPart, key_predicate};
use crate::{Dialect, Sql, quote_ident, quote_table};

/// One foreign key followed: from `columns` of `child` to `referenced` of
/// `parent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub child: TableRef,
    pub columns: Vec<String>,
    pub parent: TableRef,
    pub referenced: Vec<String>,
}

/// `SELECT * FROM a JOIN b ON … JOIN c ON …`: `start`, then each link's
/// other end, joined on the link's columns. Each table is aliased by its
/// name (`_2` and so on when one comes twice).
pub fn join(d: &Dialect, start: &TableRef, links: &[Link]) -> String {
    let mut aliases: Vec<(TableRef, String)> = Vec::new();
    let alias = |t: &TableRef, aliases: &mut Vec<(TableRef, String)>| -> String {
        let n = aliases.iter().filter(|(x, _)| x.name == t.name).count();
        let a = if n == 0 {
            t.name.clone()
        } else {
            format!("{}_{}", t.name, n + 1)
        };
        aliases.push((t.clone(), a.clone()));
        a
    };
    let first = alias(start, &mut aliases);
    let mut out = format!(
        "SELECT *\nFROM {} AS {}",
        quote_table(d, start),
        quote_ident(d, &first)
    );
    let mut at = (start.clone(), first);
    for l in links {
        // Whichever end of the link the chain is at, the other is joined.
        let (next, here_cols, next_cols) = if l.child == at.0 {
            (&l.parent, &l.columns, &l.referenced)
        } else {
            (&l.child, &l.referenced, &l.columns)
        };
        let a = alias(next, &mut aliases);
        let on = here_cols
            .iter()
            .zip(next_cols)
            .map(|(h, n)| {
                format!(
                    "{}.{} = {}.{}",
                    quote_ident(d, &a),
                    quote_ident(d, n),
                    quote_ident(d, &at.1),
                    quote_ident(d, h)
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        out += &format!(
            "\nJOIN {} AS {} ON {on}",
            quote_table(d, next),
            quote_ident(d, &a)
        );
        at = (next.clone(), a);
    }
    out
}

/// `(a, b)`, or `a` for one column.
fn columns(d: &Dialect, cols: &[String]) -> String {
    let quoted: Vec<String> = cols.iter().map(|c| quote_ident(d, c)).collect();
    match quoted.as_slice() {
        [one] => one.clone(),
        many => format!("({})", many.join(", ")),
    }
}

/// `SELECT COUNT(*)` of the rows reached from the rows of `links[0].parent`
/// picked by `rows` (each a key), following `links` in order, each from
/// its parent down to its child: the last link's child rows are counted.
/// Built as nested `IN` subqueries, so only the count comes back.
pub fn count_reached(d: &Dialect, links: &[Link], rows: &[Vec<KeyPart>]) -> Option<Sql> {
    let first = links.first()?;
    if rows.is_empty() {
        return None;
    }
    let mut params: Vec<Value> = Vec::new();
    let picked = rows
        .iter()
        .map(|k| format!("({})", key_predicate(d, k, &mut params)))
        .collect::<Vec<_>>()
        .join(" OR ");
    // Innermost: the picked rows' referenced columns.
    let mut inner = format!(
        "SELECT {} FROM {} WHERE {picked}",
        first
            .referenced
            .iter()
            .map(|c| quote_ident(d, c))
            .collect::<Vec<_>>()
            .join(", "),
        quote_table(d, &first.parent)
    );
    for (i, l) in links.iter().enumerate() {
        let filter = format!("{} IN ({inner})", columns(d, &l.columns));
        match links.get(i + 1) {
            Some(next) => {
                inner = format!(
                    "SELECT {} FROM {} WHERE {filter}",
                    next.referenced
                        .iter()
                        .map(|c| quote_ident(d, c))
                        .collect::<Vec<_>>()
                        .join(", "),
                    quote_table(d, &l.child)
                );
            }
            None => {
                return Some(Sql::new(
                    format!(
                        "SELECT COUNT(*) FROM {} WHERE {filter}",
                        quote_table(d, &l.child)
                    ),
                    params,
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::{ColumnType, Product, ServerInfo, TypeCategory, Version};

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
        .unwrap()
    }

    fn link(child: &str, col: &str, parent: &str) -> Link {
        Link {
            child: TableRef::new(child),
            columns: vec![col.into()],
            parent: TableRef::new(parent),
            referenced: vec!["id".into()],
        }
    }

    #[test]
    fn join_text() {
        let d = dialect(Product::Postgres);
        let sql = join(
            &d,
            &TableRef::new("customers"),
            &[
                link("orders", "customer_id", "customers"),
                link("order_lines", "order_id", "orders"),
                link("order_lines", "product_id", "products"),
            ],
        );
        assert_eq!(
            sql,
            "SELECT *\nFROM \"customers\" AS \"customers\"\n\
             JOIN \"orders\" AS \"orders\" ON \"orders\".\"customer_id\" = \"customers\".\"id\"\n\
             JOIN \"order_lines\" AS \"order_lines\" ON \"order_lines\".\"order_id\" = \"orders\".\"id\"\n\
             JOIN \"products\" AS \"products\" ON \"products\".\"id\" = \"order_lines\".\"product_id\""
        );
        // A table twice (a key to its own table) gets a second alias.
        let d = dialect(Product::MySql);
        let sql = join(
            &d,
            &TableRef::new("staff"),
            &[link("staff", "manager_id", "staff")],
        );
        assert!(
            sql.ends_with("JOIN `staff` AS `staff_2` ON `staff_2`.`id` = `staff`.`manager_id`"),
            "{sql}"
        );
    }

    #[test]
    fn counts_follow_the_chain() {
        let d = dialect(Product::Postgres);
        let ty = ColumnType {
            engine_name: "int4".into(),
            category: TypeCategory::Numeric,
        };
        let one = Value::Text("7".into());
        let key = vec![KeyPart {
            column: "id",
            ty: &ty,
            value: &one,
        }];
        let sql = count_reached(
            &d,
            &[
                link("orders", "customer_id", "customers"),
                link("order_lines", "order_id", "orders"),
            ],
            &[key],
        )
        .unwrap();
        assert_eq!(
            sql.text,
            "SELECT COUNT(*) FROM \"order_lines\" WHERE \"order_id\" IN \
             (SELECT \"id\" FROM \"orders\" WHERE \"customer_id\" IN \
             (SELECT \"id\" FROM \"customers\" WHERE (\"id\" = $1::text::int4)))"
        );
        assert_eq!(sql.params, vec![one.clone()]);
        assert!(count_reached(&d, &[], &[]).is_none());
    }
}
