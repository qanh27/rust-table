//! What every engine's catalog shares: the statement type, readers for result
//! rows, and [`queries`] / [`parse`], which reach the engine's own queries and
//! parsers (`engines/<e>/catalog.rs`) through its [`Dialect`].

use rt_core::{
    Access, CatalogData, CatalogRequest, DbError, DbObject, Grants, IdColumn, ObjectRef, Relations,
    ResolvedOrigin, Roles, SchemaModel, TableKeys, TableRef, TableSchema, Value,
};

use crate::dialect::Dialect;

/// Rows of one result.
pub type Rows = [Vec<Value>];

type ParseRelations = fn(&Dialect, &str, &[Vec<Vec<Value>>]) -> Result<Relations, DbError>;
/// A table and its rows, from [`by_table`].
pub(crate) type TableRows = (TableRef, Vec<Vec<Value>>);
type ParseAccess = fn(&Dialect, &TableRef, &[Vec<Vec<Value>>]) -> Result<Access, DbError>;
type ParseRoles = fn(&[Vec<Vec<Value>>]) -> Result<Roles, DbError>;
type ParseGrants = fn(&Dialect, &str, &[Vec<Vec<Value>>]) -> Result<Grants, DbError>;
type ParseSchema =
    fn(&Dialect, &str, Option<&str>, &[Vec<Vec<Value>>]) -> Result<SchemaModel, DbError>;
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
    /// `CatalogRequest::Relations` for a database: its statements, then
    /// their rows read (with the database's name).
    pub relations: fn(&Dialect, &str) -> Vec<Sql>,
    pub parse_relations: ParseRelations,
    /// `CatalogRequest::Definition`: an error for a kind with no text.
    pub definition: fn(&Dialect, &ObjectRef) -> Result<Sql, DbError>,
    pub parse_definition: fn(&ObjectRef, &Rows) -> Result<Option<String>, DbError>,
    pub id_columns: fn(&Dialect, &str) -> Sql,
    pub parse_id_columns: fn(&Rows) -> Result<Vec<IdColumn>, DbError>,
    /// `CatalogRequest::Schema` for a database and schema: its statements,
    /// then their rows read.
    pub schema: fn(&Dialect, &str, Option<&str>) -> Vec<Sql>,
    pub parse_schema: ParseSchema,
    /// Users, roles and grants: only an engine with users has them.
    pub users: Option<&'static Users>,
}

/// `CatalogRequest::{Access, Roles, Grants}`: their statements and parsers.
#[derive(Debug)]
pub(crate) struct Users {
    pub access: fn(&Dialect, &TableRef) -> Vec<Sql>,
    pub parse_access: ParseAccess,
    pub roles: fn() -> Vec<Sql>,
    pub parse_roles: ParseRoles,
    pub grants: fn(&Dialect, &str) -> Vec<Sql>,
    pub parse_grants: ParseGrants,
}

/// A users request on an engine without users.
fn no_users() -> DbError {
    DbError::other("this database has no users: access is its file's own permissions")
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
        CatalogRequest::Relations { database } => (c.relations)(d, database),
        CatalogRequest::Definition(o) => vec![(c.definition)(d, o)?],
        CatalogRequest::IdColumns { database } => vec![(c.id_columns)(d, database)],
        CatalogRequest::Access(table) => (c.users.ok_or_else(no_users)?.access)(d, table),
        CatalogRequest::Roles => (c.users.ok_or_else(no_users)?.roles)(),
        CatalogRequest::Grants { database } => (c.users.ok_or_else(no_users)?.grants)(d, database),
        CatalogRequest::Schema { database, schema } => (c.schema)(d, database, schema.as_deref()),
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
        CatalogRequest::Relations { database } => {
            CatalogData::Relations((c.parse_relations)(d, database, results)?.into())
        }
        CatalogRequest::Definition(o) => CatalogData::Definition((c.parse_definition)(o, only()?)?),
        CatalogRequest::IdColumns { .. } => CatalogData::IdColumns((c.parse_id_columns)(only()?)?),
        CatalogRequest::Access(table) => CatalogData::Access(
            (c.users.ok_or_else(no_users)?.parse_access)(d, table, results)?.into(),
        ),
        CatalogRequest::Roles => {
            CatalogData::Roles((c.users.ok_or_else(no_users)?.parse_roles)(results)?.into())
        }
        CatalogRequest::Grants { database } => CatalogData::Grants(
            (c.users.ok_or_else(no_users)?.parse_grants)(d, database, results)?.into(),
        ),
        CatalogRequest::Schema { database, schema } => {
            let mut model = (c.parse_schema)(d, database, schema.as_deref(), results)?;
            model.version = rt_core::SCHEMA_MODEL_VERSION;
            let s = d.server;
            model.engine = s.product.name().to_string();
            model.server = format!(
                "{} {}.{}.{}",
                s.product.name(),
                s.version.major,
                s.version.minor,
                s.version.patch
            );
            CatalogData::Schema(model.into())
        }
    })
}

/// One statement with its bound parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sql {
    pub text: String,
    pub params: Vec<Value>,
}

impl From<Sql> for rt_core::Statement {
    fn from(s: Sql) -> rt_core::Statement {
        rt_core::Statement::Sql {
            text: s.text,
            params: s.params,
        }
    }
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

/// Rows sorted by table, grouped by it: the table named by the first
/// `width` cells (`named`), and its rows without them.
pub(crate) fn by_table(
    rows: &Rows,
    width: usize,
    named: impl Fn(&[Value]) -> Result<TableRef, DbError>,
) -> Result<Vec<TableRows>, DbError> {
    let lead = |r: &Vec<Value>| r.get(..width).map(<[Value]>::to_vec);
    rows.chunk_by(|a, b| lead(a) == lead(b))
        .map(|group| {
            Ok((
                named(&group[0])?,
                group
                    .iter()
                    .map(|r| r[width.min(r.len())..].to_vec())
                    .collect(),
            ))
        })
        .collect()
}

/// Each query's rows, in order.
pub(crate) type Results = Vec<Vec<Vec<Value>>>;

/// A set-based read of many tables split per table: each of `results` is
/// sorted by table, named by its first `width` cells; the first lists the
/// tables. Each table gets its rows of every result, in order, without
/// those cells (none where a result has none for it).
pub(crate) fn per_table(
    results: &[Vec<Vec<Value>>],
    width: usize,
    named: impl Fn(&[Value]) -> Result<TableRef, DbError>,
) -> Result<Vec<(TableRef, Results)>, DbError> {
    let Some(listed) = results.first() else {
        return Ok(Vec::new());
    };
    let mut tables: std::collections::BTreeMap<TableRef, Vec<Vec<Vec<Value>>>> = listed
        .iter()
        .map(|r| Ok((named(r)?, vec![Vec::new(); results.len()])))
        .collect::<Result<_, DbError>>()?;
    for (i, rows) in results.iter().enumerate() {
        for (table, rows) in by_table(rows, width, &named)? {
            if let Some(t) = tables.get_mut(&table) {
                t[i].extend(rows);
            }
        }
    }
    Ok(tables.into_iter().collect())
}

/// Fills `tables`' `indexed` from index rows sorted by table, index and
/// position: after the table's `width` cells, the index name, its
/// position and the column (NULL for an expression, which ends the
/// prefix). A table not in `tables` yet is added, sorted by name.
pub(crate) fn index_prefixes(
    tables: &mut Vec<TableKeys>,
    rows: &Rows,
    width: usize,
    named: impl Fn(&[Value]) -> Result<TableRef, DbError>,
) -> Result<(), DbError> {
    // The server's collation may sort names otherwise than bytes do.
    tables.sort_by(|a, b| a.table.cmp(&b.table));
    for (table, rows) in by_table(rows, width, named)? {
        let mut prefixes = Vec::new();
        for index in rows.chunk_by(|a, b| a.first() == b.first()) {
            let mut columns = Vec::with_capacity(index.len());
            for r in index {
                match opt_text(r, 2, "index column")? {
                    Some(c) => columns.push(c.to_string()),
                    None => break,
                }
            }
            if !columns.is_empty() && !prefixes.contains(&columns) {
                prefixes.push(columns);
            }
        }
        let at = match tables.binary_search_by(|t| t.table.cmp(&table)) {
            Ok(at) => at,
            Err(at) => {
                tables.insert(at, TableKeys::new(table));
                at
            }
        };
        tables[at].indexed = prefixes;
    }
    Ok(())
}

/// The tables a view's SQL reads: each name after FROM or JOIN, and after
/// a comma in a FROM list, perhaps `db.name`, in `database` when
/// unqualified. Subqueries are walked as part of the text; CTE names come
/// out too (a reader keeps names it knows).
pub fn view_tables(d: &Dialect, sql: &str, database: Option<&str>) -> Vec<TableRef> {
    use crate::tokens::{TokenKind, tokenize};
    let tokens: Vec<_> = tokenize(d, sql)
        .into_iter()
        .filter(|t| !t.is_trivia() && t.kind != TokenKind::Whitespace)
        .collect();
    let word = |i: usize| tokens.get(i).map(|t| t.text(sql));
    let is = |i: usize, w: &str| word(i).is_some_and(|x| x.eq_ignore_ascii_case(w));
    let name = |i: usize| -> Option<String> {
        let t = tokens.get(i)?;
        match t.kind {
            TokenKind::Word => Some(t.text(sql).to_string()),
            TokenKind::QuotedIdent => Some(crate::quote::unquote_ident(t.text(sql))),
            _ => None,
        }
    };
    // Words that end a FROM list's table names.
    const ENDS: [&str; 12] = [
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "UNION",
        "EXCEPT",
        "INTERSECT",
        "WINDOW",
        "ON",
        "USING",
        "JOIN",
    ];
    let mut out: Vec<TableRef> = Vec::new();
    // The depths of the FROM lists open around the walk, innermost last.
    let mut froms: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    let mut expect = false;
    let mut i = 0;
    while i < tokens.len() {
        let w = word(i).unwrap_or_default();
        let in_from = froms.last() == Some(&depth);
        if w == "(" {
            depth += 1;
            // `FROM (a JOIN b …)`: the names are inside.
            if expect {
                froms.push(depth);
            }
        } else if w == ")" {
            depth = depth.saturating_sub(1);
            while froms.last().is_some_and(|&d| d > depth) {
                froms.pop();
            }
            expect = false;
        } else if is(i, "FROM") || is(i, "JOIN") {
            if !in_from {
                froms.push(depth);
            }
            expect = true;
        } else if in_from && w == "," {
            expect = true;
        } else if in_from && ENDS.iter().any(|e| is(i, e)) {
            froms.pop();
        } else if expect {
            expect = false;
            // A subquery's own FROM is found as the walk goes on.
            if is(i, "SELECT") || is(i, "LATERAL") || is(i, "VALUES") {
                i += 1;
                continue;
            }
            if let Some(first) = name(i) {
                let table = if word(i + 1) == Some(".") {
                    match name(i + 2) {
                        Some(second) => {
                            i += 2;
                            TableRef {
                                database: Some(first),
                                schema: None,
                                name: second,
                            }
                        }
                        None => TableRef::new(first),
                    }
                } else {
                    TableRef {
                        database: database.map(str::to_string),
                        schema: None,
                        name: first,
                    }
                };
                if !out.contains(&table) {
                    out.push(table);
                }
            }
        }
        i += 1;
    }
    out.sort();
    out
}

/// A type name as an inferred link compares it: lower case, without a
/// size or modifiers (`INT(11) unsigned` → `int`, `varchar(36)` → `varchar`).
pub(crate) fn base_type(name: &str) -> String {
    let base = name.split(['(', ' ']).next().unwrap_or("");
    base.trim().to_ascii_lowercase()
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
            let d = Dialect::for_server(&ServerInfo { product, version }).unwrap();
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
        })
        .unwrap();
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
    fn view_tables_reads_from_lists() {
        let my = Dialect::for_server(&ServerInfo {
            product: Product::MySql,
            version: Version::new(8, 4, 0),
        })
        .unwrap();
        let names = |sql: &str| -> Vec<String> {
            view_tables(&my, sql, Some("db"))
                .into_iter()
                .map(|t| format!("{}.{}", t.database.unwrap_or_default(), t.name))
                .collect()
        };
        assert_eq!(
            names(
                "select `c`.`id` from (`child` `c` join `parent` `p` on((`p`.`id` = `c`.`pid`)))"
            ),
            ["db.child", "db.parent"]
        );
        assert_eq!(
            names(
                "SELECT * FROM a, other.b AS x LEFT JOIN c USING (id) WHERE a.id IN (SELECT id FROM d)"
            ),
            ["db.a", "db.c", "db.d", "other.b"]
        );
        assert_eq!(
            names("WITH t AS (SELECT 1 FROM e) SELECT * FROM (SELECT * FROM f) q, t"),
            ["db.e", "db.f", "db.t"]
        );
        assert!(names("SELECT 1").is_empty());
    }

    #[test]
    fn base_types() {
        assert_eq!(base_type("INT(11) unsigned"), "int");
        assert_eq!(base_type("varchar(36)"), "varchar");
        assert_eq!(base_type(""), "");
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
