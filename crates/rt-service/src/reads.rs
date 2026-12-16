//! What the app reads to browse, said as what is wanted rather than as
//! SQL: the service builds each statement with the connection's dialect
//! (`Read::statement`), so the app holds no engine's query language for
//! browsing. The user's own SQL still goes as typed (`Job::Query`).

use rt_core::{ColumnType, ServerInfo, TableRef, Value};
use rt_sql::browse::SortKey;
use rt_sql::filter::Filters;
use rt_sql::relations::Link;
use rt_sql::write::KeyPart;
use rt_sql::{Dialect, Sql};

/// One key column of one row, with the value the row holds there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    pub column: String,
    /// The column's type as the catalog spells it (the dialect's casts).
    pub ty: ColumnType,
    pub value: Value,
}

/// A table's rows as browsed: those `filters` lets through, ordered by
/// `sort`, then by the row key's columns (`key`) that `sort` doesn't name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows {
    pub table: TableRef,
    pub filters: Filters,
    pub sort: Vec<SortKey>,
    pub key: Vec<String>,
}

/// A read the service builds (`Job::Read`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// `limit` of `rows` after `offset`: one page of the grid.
    Page { rows: Rows, limit: u64, offset: u64 },
    /// How many rows `filters` lets through, exactly.
    Count { table: TableRef, filters: Filters },
    /// One column of the row with `key`, whole (a cut cell's full value).
    Value {
        table: TableRef,
        column: String,
        key: Vec<KeyValue>,
    },
    /// How many rows `links` reach from the rows of the first link's parent
    /// with `keys` (a delete's reach, on the review sheet).
    Reached {
        links: Vec<Link>,
        keys: Vec<Vec<KeyValue>>,
    },
}

impl Read {
    /// The statement this read runs on `server`; `None` for a `Reached`
    /// with no link or no row.
    pub fn statement(&self, server: &ServerInfo) -> Option<Sql> {
        let d = Dialect::for_server(server);
        Some(match self {
            Read::Page {
                rows,
                limit,
                offset,
            } => rt_sql::browse::table_query(
                &d,
                &rows.table,
                &rows.filters,
                &rows.sort,
                &rows.key,
                *limit,
                *offset,
            ),
            Read::Count { table, filters } => rt_sql::browse::count_query(&d, table, filters),
            Read::Value { table, column, key } => {
                rt_sql::write::value_query(&d, table, column, &parts(key))
            }
            Read::Reached { links, keys } => {
                let keys: Vec<Vec<KeyPart>> = keys.iter().map(|k| parts(k)).collect();
                rt_sql::relations::count_reached(&d, links, &keys)?
            }
        })
    }

    /// Whether its values come whole and it stays out of the query log's
    /// own statements: a value or a count asked for the app, not a page the
    /// user is looking at.
    pub(crate) fn internal(&self) -> bool {
        matches!(self, Read::Value { .. } | Read::Reached { .. })
    }
}

impl Rows {
    /// Every one of the rows, unpaged (an export of the table).
    pub fn statement(&self, server: &ServerInfo) -> Sql {
        let d = Dialect::for_server(server);
        rt_sql::browse::table_rows(&d, &self.table, &self.filters, &self.sort, &self.key)
    }
}

fn parts(key: &[KeyValue]) -> Vec<KeyPart<'_>> {
    key.iter()
        .map(|k| KeyPart {
            column: &k.column,
            ty: &k.ty,
            value: &k.value,
        })
        .collect()
}
