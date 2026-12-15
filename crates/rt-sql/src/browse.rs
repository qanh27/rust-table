//! Browsing a table a page at a time (M1-21): the page query and the exact
//! count. `SELECT *` always carries the row key; ordering by it keeps pages
//! from overlapping or skipping rows between requests. A sort the user
//! chose (M1-22) goes first; the key breaks its ties.

use rt_core::TableRef;

use crate::filter::{Filters, condition};
use crate::{Dialect, Sql, quote_ident, quote_table};

/// Rows per page.
pub const PAGE_SIZE: u64 = 300;

/// One key of a sort the user chose: a column, ascending or descending.
/// NULLs go where the server puts them (`DESIGN.md`, Grid → Sort).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub column: String,
    pub descending: bool,
}

/// One page of the rows `filters` lets through: `limit` rows after
/// `offset`, ordered by `sort`, then by the row key's columns (`key`,
/// ascending) that `sort` doesn't name. Unordered when both are empty. The
/// filters' values are bound; the numbers are the app's own, written as
/// numerals.
///
/// A sort on a column outside the key, with a key, sorts and skips only the
/// key's columns, then reads the page's rows by key: the server's sorter
/// otherwise carries every column of every row it skips, and a far page
/// of a big table with wide rows took seconds (5.2 s → 0.1 s on SQLite,
/// 200,000 rows, page 500 by an unindexed column; 2026-12-08). The key's
/// columns are never NULL (`RowKey::for_table`), so the join loses no row.
pub fn table_query(
    d: &Dialect,
    table: &TableRef,
    filters: &Filters,
    sort: &[SortKey],
    key: &[String],
    limit: u64,
    offset: u64,
) -> Sql {
    let off_key = sort.iter().any(|k| !key.contains(&k.column));
    if key.is_empty() || !off_key {
        let mut sql = table_rows(d, table, filters, sort, key);
        sql.text
            .push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
        return sql;
    }
    let (row, page) = (quote_ident(d, "r"), quote_ident(d, "p"));
    let keys: Vec<String> = key.iter().map(|c| quote_ident(d, c)).collect();
    let mut params = Vec::new();
    let mut inner = format!("SELECT {} FROM {}", keys.join(", "), quote_table(d, table));
    where_clause(d, filters, &mut inner, &mut params);
    inner.push_str(&order_by(d, sort, key, None));
    let on: Vec<String> = keys
        .iter()
        .map(|c| format!("{row}.{c} = {page}.{c}"))
        .collect();
    let text = format!(
        "SELECT {row}.* FROM {} AS {row} JOIN ({inner} LIMIT {limit} OFFSET {offset}) AS {page} ON {}{}",
        quote_table(d, table),
        on.join(" AND "),
        order_by(d, sort, key, Some(&row)),
    );
    Sql::new(text, params)
}

/// Every row `filters` lets through, in [`table_query`]'s order: an
/// export of a (filtered) table (M4-04).
pub fn table_rows(
    d: &Dialect,
    table: &TableRef,
    filters: &Filters,
    sort: &[SortKey],
    key: &[String],
) -> Sql {
    let mut params = Vec::new();
    let mut text = format!("SELECT * FROM {}", quote_table(d, table));
    where_clause(d, filters, &mut text, &mut params);
    text.push_str(&order_by(d, sort, key, None));
    Sql::new(text, params)
}

fn where_clause(
    d: &Dialect,
    filters: &Filters,
    text: &mut String,
    params: &mut Vec<rt_core::Value>,
) {
    if let Some(c) = condition(d, filters, params) {
        text.push_str(" WHERE ");
        text.push_str(&c);
    }
}

/// " ORDER BY" `sort`, then the key's columns it doesn't name, each
/// after `qualifier.` when given; empty when there are none.
fn order_by(d: &Dialect, sort: &[SortKey], key: &[String], qualifier: Option<&str>) -> String {
    let name = |c: &str| match qualifier {
        Some(q) => format!("{q}.{}", quote_ident(d, c)),
        None => quote_ident(d, c),
    };
    let cols: Vec<String> = sort
        .iter()
        .map(|k| {
            let c = name(&k.column);
            if k.descending { format!("{c} DESC") } else { c }
        })
        .chain(
            key.iter()
                .filter(|c| !sort.iter().any(|k| &k.column == *c))
                .map(|c| name(c)),
        )
        .collect();
    if cols.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", cols.join(", "))
    }
}

/// The exact count of the rows `filters` lets through, asked for by a click
/// (it can be slow).
pub fn count_query(d: &Dialect, table: &TableRef, filters: &Filters) -> Sql {
    let mut params = Vec::new();
    let mut text = format!("SELECT COUNT(*) FROM {}", quote_table(d, table));
    where_clause(d, filters, &mut text, &mut params);
    Sql::new(text, params)
}

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::*;
    use crate::filter::{Filter, Op};

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(8, 0, 0),
        })
    }

    #[test]
    fn page_and_count_per_dialect() {
        let none = Filters::default();
        let pg = dialect(Product::Postgres);
        let my = dialect(Product::MySql);
        let lite = dialect(Product::Sqlite);
        let t = TableRef::in_schema("sales", "order \"items\"");
        let key = ["region".to_string(), "id".to_string()];
        assert_eq!(
            table_query(&pg, &t, &none, &[], &key, 300, 600).text,
            r#"SELECT * FROM "sales"."order ""items""" ORDER BY "region", "id" LIMIT 300 OFFSET 600"#
        );
        let m = TableRef {
            database: Some("fleet`s".into()),
            schema: None,
            name: "orders".into(),
        };
        assert_eq!(
            table_query(&my, &m, &none, &[], &key[1..], 300, 0).text,
            "SELECT * FROM `fleet``s`.`orders` ORDER BY `id` LIMIT 300 OFFSET 0"
        );
        let s = TableRef::new("no key");
        assert_eq!(
            table_query(&lite, &s, &none, &[], &[], 300, 300).text,
            r#"SELECT * FROM "no key" LIMIT 300 OFFSET 300"#
        );
        assert!(
            table_query(&lite, &s, &none, &[], &[], 1, 0)
                .params
                .is_empty()
        );
        // An export's: every row, in the page's order (M4-04).
        assert_eq!(
            table_rows(&pg, &t, &none, &[], &key).text,
            r#"SELECT * FROM "sales"."order ""items""" ORDER BY "region", "id""#
        );
        assert_eq!(
            table_rows(&lite, &s, &none, &[], &[]).text,
            r#"SELECT * FROM "no key""#
        );
        assert_eq!(
            count_query(&pg, &t, &none).text,
            r#"SELECT COUNT(*) FROM "sales"."order ""items""""#
        );
        assert_eq!(
            count_query(&my, &m, &none).text,
            "SELECT COUNT(*) FROM `fleet``s`.`orders`"
        );
    }

    #[test]
    fn filters_go_in_the_where_of_page_and_count() {
        let pg = dialect(Product::Postgres);
        let filters = Filters {
            raw: None,
            any: false,
            items: vec![Filter {
                column: "total".into(),
                ty: rt_core::ColumnType {
                    engine_name: "numeric(12,2)".into(),
                    category: rt_core::TypeCategory::Numeric,
                },
                op: Op::Gt,
                values: vec!["100".into()],
            }],
        };
        let t = TableRef::new("orders");
        let page = table_query(&pg, &t, &filters, &[], &["id".into()], 300, 0);
        assert_eq!(
            page.text,
            r#"SELECT * FROM "orders" WHERE "total" > $1::text::numeric(12,2) ORDER BY "id" LIMIT 300 OFFSET 0"#
        );
        assert_eq!(page.params, [rt_core::Value::text("100")]);
        let count = count_query(&pg, &t, &filters);
        assert_eq!(
            count.text,
            r#"SELECT COUNT(*) FROM "orders" WHERE "total" > $1::text::numeric(12,2)"#
        );
        assert_eq!(count.params.len(), 1);
    }

    #[test]
    fn a_sort_goes_before_the_key_that_breaks_its_ties() {
        let none = Filters::default();
        let by = |column: &str, descending| SortKey {
            column: column.into(),
            descending,
        };
        let key = ["region".to_string(), "id".to_string()];
        let t = TableRef::new("orders");
        // The key column the sort already names isn't repeated.
        let sort = [by("total", true), by("region", false)];
        assert_eq!(
            table_query(&dialect(Product::Postgres), &t, &none, &sort, &key, 300, 0).text,
            concat!(
                r#"SELECT "r".* FROM "orders" AS "r" JOIN (SELECT "region", "id" FROM "orders""#,
                r#" ORDER BY "total" DESC, "region", "id" LIMIT 300 OFFSET 0) AS "p""#,
                r#" ON "r"."region" = "p"."region" AND "r"."id" = "p"."id""#,
                r#" ORDER BY "r"."total" DESC, "r"."region", "r"."id""#
            )
        );
        // Filtered: the filter (and its value) in the key's query.
        let filters = Filters {
            raw: None,
            any: false,
            items: vec![Filter {
                column: "region".into(),
                ty: rt_core::ColumnType {
                    engine_name: "text".into(),
                    category: rt_core::TypeCategory::Text,
                },
                op: Op::Eq,
                values: vec!["north".into()],
            }],
        };
        let page = table_query(
            &dialect(Product::MySql),
            &t,
            &filters,
            &[by("total", false)],
            &key[1..],
            300,
            600,
        );
        assert_eq!(
            page.text,
            concat!(
                "SELECT `r`.* FROM `orders` AS `r` JOIN (SELECT `id` FROM `orders` WHERE `region` = ?",
                " ORDER BY `total`, `id` LIMIT 300 OFFSET 600) AS `p` ON `r`.`id` = `p`.`id`",
                " ORDER BY `r`.`total`, `r`.`id`"
            )
        );
        assert_eq!(page.params, [rt_core::Value::text("north")]);
        assert_eq!(
            table_query(
                &dialect(Product::MySql),
                &t,
                &none,
                &[by("we`ird", false)],
                &[],
                300,
                0
            )
            .text,
            "SELECT * FROM `orders` ORDER BY `we``ird` LIMIT 300 OFFSET 0"
        );
        assert_eq!(
            table_query(
                &dialect(Product::Sqlite),
                &t,
                &none,
                &[by("id", true)],
                &key,
                300,
                0
            )
            .text,
            r#"SELECT * FROM "orders" ORDER BY "id" DESC, "region" LIMIT 300 OFFSET 0"#
        );
    }
}
