//! What every engine's catalog shares: the statement type, readers for result
//! rows, and [`queries`] / [`parse`], which reach the engine's own queries and
//! parsers (`engines/<e>/catalog.rs`) through its [`Dialect`].

use rt_core::{
    CatalogData, CatalogRequest, DbError, DbObject, ResolvedOrigin, TableRef, TableSchema, Value,
};

use crate::dialect::Dialect;

/// Rows of one result.
pub type Rows = [Vec<Value>];

type ParseTable = fn(&Dialect, &TableRef, &[Vec<Vec<Value>>]) -> Result<TableSchema, DbError>;

/// One engine's catalog queries and parsers; `Dialect::catalog` points at it.
#[derive(Debug)]
pub(crate) struct Catalog {
    pub databases: fn() -> Sql,
    pub objects: fn(&Dialect, &str) -> Sql,
    pub parse_objects: fn(&Rows) -> Result<Vec<DbObject>, DbError>,
    pub table_schema: fn(&Dialect, &TableRef) -> Vec<Sql>,
    pub parse_table_schema: ParseTable,
    /// The statement whose first row's first value is the `CREATE` text
    /// (`CatalogRequest::Ddl`); its rows go to `parse_ddl`.
    pub ddl: fn(&Dialect, &TableRef) -> Sql,
    pub parse_ddl: fn(&Rows) -> Result<Option<String>, DbError>,
    /// Resolves `ColumnOrigin::PgAttribute`s (`CatalogRequest::Origins`):
    /// only an engine whose driver reports origins by number has it.
    pub origins: Option<Origins>,
}

/// The origins query for the given table OIDs, and its parser.
#[derive(Debug)]
pub(crate) struct Origins {
    pub query: fn(&[u32]) -> Sql,
    pub parse: fn(&Rows) -> Result<Vec<ResolvedOrigin>, DbError>,
}

/// An `Origins` request where the driver already names origins.
fn no_origins() -> DbError {
    DbError::other("this engine names result origins itself")
}

/// The statements that answer `request`, to run in order on one session.
pub fn queries(d: &Dialect, request: &CatalogRequest) -> Result<Vec<Sql>, DbError> {
    let c = d.catalog;
    Ok(match request {
        CatalogRequest::Databases => vec![(c.databases)()],
        CatalogRequest::Objects { database } => vec![(c.objects)(d, database)],
        CatalogRequest::Table(table) => (c.table_schema)(d, table),
        CatalogRequest::Ddl(table) => vec![(c.ddl)(d, table)],
        CatalogRequest::Origins(oids) => {
            vec![(c.origins.as_ref().ok_or_else(no_origins)?.query)(oids)]
        }
    })
}

/// Reads `results` (the rows of each of [`queries`]'s statements, in order).
pub fn parse(
    d: &Dialect,
    request: &CatalogRequest,
    results: &[Vec<Vec<Value>>],
) -> Result<CatalogData, DbError> {
    let c = d.catalog;
    let only = || match results {
        [rows] => Ok(rows.as_slice()),
        _ => Err(unexpected("result count")),
    };
    Ok(match request {
        CatalogRequest::Databases => CatalogData::Databases(parse_databases(only()?)?),
        CatalogRequest::Objects { .. } => CatalogData::Objects((c.parse_objects)(only()?)?),
        CatalogRequest::Table(table) => {
            CatalogData::Table((c.parse_table_schema)(d, table, results)?.into())
        }
        CatalogRequest::Ddl(_) => CatalogData::Ddl((c.parse_ddl)(only()?)?),
        CatalogRequest::Origins(_) => {
            CatalogData::Origins((c.origins.as_ref().ok_or_else(no_origins)?.parse)(only()?)?)
        }
    })
}

/// One statement with its bound parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sql {
    pub text: String,
    pub params: Vec<Value>,
}

impl Sql {
    pub fn new(text: impl Into<String>, params: Vec<Value>) -> Sql {
        Sql {
            text: text.into(),
            params,
        }
    }
}

/// The databases query's rows (every engine lists one name a row).
pub fn parse_databases(rows: &Rows) -> Result<Vec<String>, DbError> {
    rows.iter()
        .map(|r| text(r, 0, "database name").map(str::to_string))
        .collect()
}

/// A table's keys, read from constraint rows grouped by constraint: 0 name,
/// 1 type, 3 column; for a foreign key 4–5 the referenced table, 6 the
/// referenced column, 7–8 the update and delete actions. Postgres and MySQL
/// list them alike and differ only in the type codes (`codes`: primary,
/// unique, foreign), how a referenced table is named, and the actions.
pub(crate) struct Keys {
    pub primary_key: Option<Vec<String>>,
    pub primary_key_name: Option<String>,
    pub unique_keys: Vec<rt_core::UniqueKey>,
    pub foreign_keys: Vec<rt_core::ForeignKey>,
}

pub(crate) fn parse_keys(
    rows: &Rows,
    codes: [&str; 3],
    references: impl Fn(&[Value]) -> Result<TableRef, DbError>,
    action: impl Fn(&str) -> Result<Option<String>, DbError>,
) -> Result<Keys, DbError> {
    let [primary, unique, foreign] = codes;
    let mut keys = Keys {
        primary_key: None,
        primary_key_name: None,
        unique_keys: Vec::new(),
        foreign_keys: Vec::new(),
    };
    for group in rows.chunk_by(|a, b| a.first() == b.first() && a.get(1) == b.get(1)) {
        let first = &group[0];
        let name = text(first, 0, "constraint name")?.to_string();
        let column_at = |i: usize, what: &str| -> Result<Vec<String>, DbError> {
            group
                .iter()
                .map(|r| text(r, i, what).map(str::to_string))
                .collect()
        };
        let columns = column_at(3, "constraint column")?;
        match text(first, 1, "constraint type")? {
            t if t == primary => {
                keys.primary_key = Some(columns);
                keys.primary_key_name = Some(name);
            }
            t if t == unique => keys.unique_keys.push(rt_core::UniqueKey {
                name: Some(name),
                columns,
            }),
            t if t == foreign => keys.foreign_keys.push(rt_core::ForeignKey {
                name: Some(name),
                columns,
                references: references(first)?,
                referenced_columns: column_at(6, "referenced column")?,
                on_update: action(text(first, 7, "on update")?)?,
                on_delete: action(text(first, 8, "on delete")?)?,
            }),
            _ => return Err(unexpected("constraint type")),
        }
    }
    Ok(keys)
}

/// The table-schema queries found no table or view named so.
pub(crate) fn no_such_table(table: &TableRef) -> DbError {
    DbError::other(format!("no table or view named {}", table.name))
}

/// A catalog row that doesn't have the shape the query asks for: the server
/// answered something we didn't expect, which is a bug to report, not to guess around.
pub(crate) fn unexpected(what: &str) -> DbError {
    DbError::other(format!("unexpected catalog row: {what}"))
}

/// Cell `i` as text, `None` for NULL.
pub(crate) fn opt_text<'a>(
    row: &'a [Value],
    i: usize,
    what: &str,
) -> Result<Option<&'a str>, DbError> {
    match row.get(i) {
        Some(Value::Null) => Ok(None),
        Some(Value::Text(t)) => Ok(Some(t)),
        _ => Err(unexpected(what)),
    }
}

/// Cell `i` as text that must not be NULL.
pub(crate) fn text<'a>(row: &'a [Value], i: usize, what: &str) -> Result<&'a str, DbError> {
    opt_text(row, i, what)?.ok_or_else(|| unexpected(what))
}

/// Cell `i` as an integer that must not be NULL.
pub(crate) fn int(row: &[Value], i: usize, what: &str) -> Result<i64, DbError> {
    text(row, i, what)?
        .trim()
        .parse()
        .map_err(|_| unexpected(what))
}

#[cfg(test)]
pub(crate) fn row(cells: &[Option<&str>]) -> Vec<Value> {
    cells
        .iter()
        .map(|c| c.map_or(Value::Null, Value::text))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::{Product, ServerInfo, Version};

    #[test]
    fn every_engine_has_a_catalog() {
        for (product, version) in [
            (Product::Postgres, Version::new(17, 0, 0)),
            (Product::MySql, Version::new(8, 4, 0)),
            (Product::MariaDb, Version::new(11, 4, 0)),
            (Product::Sqlite, Version::new(3, 54, 1)),
        ] {
            let d = Dialect::for_server(&ServerInfo { product, version });
            assert_eq!(
                queries(&d, &CatalogRequest::Databases)
                    .map(|q| q.len())
                    .ok(),
                Some(1)
            );
        }
        let lite = Dialect::for_server(&ServerInfo {
            product: Product::Sqlite,
            version: Version::new(3, 54, 1),
        });
        let table = CatalogRequest::Table(TableRef::new("t"));
        assert_eq!(queries(&lite, &table).map(|q| q.len()).ok(), Some(5));
        assert!(parse(&lite, &CatalogRequest::Databases, &[]).is_err());
        assert_eq!(
            parse(
                &lite,
                &CatalogRequest::Databases,
                &[vec![row(&[Some("main")])]]
            )
            .ok(),
            Some(CatalogData::Databases(vec!["main".into()]))
        );
    }

    #[test]
    fn readers() {
        let r = row(&[Some("12"), None, Some("x")]);
        assert_eq!(int(&r, 0, "n").ok(), Some(12));
        assert_eq!(opt_text(&r, 1, "n").ok(), Some(None));
        assert_eq!(text(&r, 2, "s").ok(), Some("x"));
        assert!(text(&r, 1, "null").is_err());
        assert!(int(&r, 2, "not a number").is_err());
        assert!(text(&r, 9, "missing").is_err());
        assert!(opt_text(&[Value::Bytes(vec![1].into())], 0, "bytes").is_err());
    }
}
