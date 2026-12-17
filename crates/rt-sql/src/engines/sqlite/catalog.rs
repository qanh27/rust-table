//! SQLite catalog: `pragma_*` table-valued functions and `sqlite_master`.
//! Names are bound as parameters; only the attached database's name in
//! `"db".sqlite_master` is an identifier, quoted by `quote_ident`.
//!
//! Not from the catalog: CHECK constraints (SQLite has no pragma for them; the
//! DDL view shows `sqlite_master.sql`) and comments (SQLite has none).

use rt_core::{
    ColumnType, DbError, DbObject, Definition, ForeignKey, IdColumn, Index, ObjectKind, ObjectRef,
    Relations, SchemaModel, TableKeys, TableKind, TableRef, TableSchema, Trigger, UniqueKey, Value,
    ViewSource,
};

use super::type_category;
use crate::catalog::{
    Catalog, Sql, by_table, int, no_such_table, opt_text, per_table, text, unexpected, view_tables,
};
use crate::dialect::Dialect;
use crate::quote::quote_ident;
use crate::tokens::{TokenKind, tokenize};

pub(crate) static CATALOG: Catalog = Catalog {
    databases,
    objects,
    parse_objects,
    table_schema,
    parse_table_schema,
    ddl,
    parse_ddl,
    // SQLite's driver names origins itself.
    origins: None,
    relations,
    parse_relations,
    definition,
    parse_definition,
    id_columns,
    parse_id_columns,
    schema,
    parse_schema,
    users: None,
};

/// Attached databases, `main` first.
pub fn databases() -> Sql {
    Sql::new("SELECT name FROM pragma_database_list ORDER BY seq", vec![])
}

/// Tables, views and triggers of one attached database, without SQLite's own
/// `sqlite_*` tables.
pub fn objects(d: &Dialect, database: &str) -> Sql {
    Sql::new(
        format!(
            "SELECT type, name, tbl_name FROM {}.sqlite_master \
             WHERE type IN ('table', 'view', 'trigger') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             ORDER BY name",
            quote_ident(d, database)
        ),
        vec![],
    )
}

pub fn parse_objects(rows: &[Vec<Value>]) -> Result<Vec<DbObject>, DbError> {
    rows.iter()
        .map(|r| {
            let kind = match text(r, 0, "object type")? {
                "table" => ObjectKind::Table,
                "view" => ObjectKind::View,
                "trigger" => ObjectKind::Trigger,
                _ => return Err(unexpected("object type")),
            };
            Ok(DbObject {
                schema: None,
                name: text(r, 1, "object name")?.to_string(),
                kind,
                table: match kind {
                    ObjectKind::Trigger => Some(text(r, 2, "trigger table")?.to_string()),
                    _ => None,
                },
                estimated_rows: None,
            })
        })
        .collect()
}

/// The queries for one table's structure, in the order [`parse_table_schema`]
/// takes their rows: kind, columns, indexes, foreign keys.
pub fn table_schema(d: &Dialect, table: &TableRef) -> Vec<Sql> {
    let db = database_of(table);
    let params = vec![Value::text(db), Value::text(&table.name)];
    vec![
        Sql::new(
            "SELECT type, wr FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
            params.clone(),
        ),
        // hidden: 0 plain, 1 hidden column of a virtual table, 2 and 3 generated.
        Sql::new(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
             FROM pragma_table_xinfo(?2, ?1) WHERE hidden IN (0, 2, 3) ORDER BY cid",
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT il.name, il.\"unique\", il.origin, il.partial, ii.seqno, ii.name, m.sql \
                 FROM pragma_index_list(?2, ?1) il \
                 JOIN pragma_index_info(il.name, ?1) ii \
                 LEFT JOIN {}.sqlite_master m ON m.type = 'index' AND m.name = il.name \
                 ORDER BY il.name, ii.seqno",
                quote_ident(d, db)
            ),
            params.clone(),
        ),
        // A foreign key that names no parent columns references the parent's primary key.
        Sql::new(
            "SELECT fk.id, fk.seq, fk.\"table\", fk.\"from\", \
             COALESCE(fk.\"to\", (SELECT p.name FROM pragma_table_info(fk.\"table\", ?1) p WHERE p.pk = fk.seq + 1)), \
             fk.on_update, fk.on_delete \
             FROM pragma_foreign_key_list(?2, ?1) fk ORDER BY fk.id, fk.seq",
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT name, sql FROM {}.sqlite_master \
                 WHERE type = 'trigger' AND tbl_name = ?2 ORDER BY name",
                quote_ident(d, db)
            ),
            params,
        ),
    ]
}

/// The table's or view's `CREATE` as stored, then its indexes' and
/// triggers', each with a `;`, a blank line between.
pub fn ddl(d: &Dialect, table: &TableRef) -> Sql {
    let db = database_of(table);
    Sql::new(
        format!(
            "SELECT group_concat(sql || ';', char(10) || char(10) \
               ORDER BY type NOT IN ('table', 'view'), type, name) \
             FROM {}.sqlite_master WHERE tbl_name = ?2 AND sql IS NOT NULL",
            quote_ident(d, db)
        ),
        vec![Value::text(db), Value::text(&table.name)],
    )
}

pub fn parse_ddl(rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    match rows.first().map(|r| opt_text(r, 0, "create statement")) {
        Some(Ok(Some(sql))) => Ok(Some(sql.to_string())),
        Some(Err(e)) => Err(e),
        _ => Err(unexpected("no such table")),
    }
}

/// A trigger's timing and event from its `CREATE TRIGGER` text: SQLite's
/// catalog keeps nothing else. No timing word means BEFORE.
fn trigger(d: &Dialect, name: &str, sql: &str) -> Result<Trigger, DbError> {
    let words: Vec<&str> = tokenize(d, sql)
        .iter()
        .filter(|t| !t.is_trivia() && t.kind != TokenKind::Whitespace)
        .map(|t| t.text(sql))
        .collect();
    let is = |i: usize, w: &str| words.get(i).is_some_and(|x| x.eq_ignore_ascii_case(w));
    let mut i = (0..words.len())
        .find(|&i| is(i, "TRIGGER"))
        .ok_or_else(|| unexpected("trigger text"))?
        + 1;
    if is(i, "IF") {
        i += 3;
    }
    // The name, perhaps `schema.name`.
    i += if is(i + 1, ".") { 3 } else { 1 };
    let timing = if is(i, "INSTEAD") {
        i += 2;
        "INSTEAD OF"
    } else if is(i, "BEFORE") || is(i, "AFTER") {
        i += 1;
        words[i - 1]
    } else {
        "BEFORE"
    };
    let event = words.get(i).ok_or_else(|| unexpected("trigger event"))?;
    Ok(Trigger {
        name: name.to_string(),
        timing: timing.to_ascii_uppercase(),
        events: vec![event.to_ascii_uppercase()],
    })
}

/// `results` holds the rows of each [`table_schema`] query, in order.
pub fn parse_table_schema(
    d: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    let [kind_rows, column_rows, index_rows, fk_rows, trigger_rows] = results else {
        return Err(unexpected("table schema result count"));
    };
    let Some(kind_row) = kind_rows.first() else {
        return Err(no_such_table(table));
    };
    let kind = match text(kind_row, 0, "table type")? {
        "table" | "virtual" => TableKind::Table,
        "view" => TableKind::View,
        _ => return Err(unexpected("table type")),
    };
    let without_rowid = int(kind_row, 1, "without rowid")? != 0;

    let mut primary_key: Vec<(i64, String)> = Vec::new();
    let mut columns = Vec::new();
    for r in column_rows {
        let name = text(r, 0, "column name")?.to_string();
        let declared = opt_text(r, 1, "column type")?.unwrap_or("");
        let pk = int(r, 4, "column pk")?;
        if pk > 0 {
            primary_key.push((pk, name.clone()));
        }
        columns.push(rt_core::Column {
            name,
            ty: ColumnType {
                engine_name: declared.to_string(),
                category: type_category(declared),
            },
            nullable: int(r, 2, "column notnull")? == 0,
            default: opt_text(r, 3, "column default")?.map(str::to_string),
            identity: None,
            generated: matches!(int(r, 5, "column hidden")?, 2 | 3),
            comment: None,
            enum_labels: Vec::new(),
        });
    }
    primary_key.sort();
    let primary_key: Vec<String> = primary_key.into_iter().map(|(_, n)| n).collect();

    // SQLite never stores NULL in a WITHOUT ROWID key or in INTEGER PRIMARY KEY
    // (the rowid alias, which it also fills in), but `notnull` still says 0. Any
    // other key column of a rowid table *can* hold NULL, so it stays nullable.
    let rowid_alias = kind == TableKind::Table
        && !without_rowid
        && primary_key.len() == 1
        && columns.iter().any(|c| {
            c.name == primary_key[0] && c.ty.engine_name.trim().eq_ignore_ascii_case("INTEGER")
        });
    for c in &mut columns {
        if primary_key.contains(&c.name) && (without_rowid || rowid_alias) {
            c.nullable = false;
            c.identity = rowid_alias.then_some(rt_core::Identity::ByDefault);
        }
    }

    let (unique_keys, indexes) = parse_indexes(index_rows)?;
    Ok(TableSchema {
        table: table.clone(),
        kind,
        columns,
        primary_key: (!primary_key.is_empty()).then_some(primary_key),
        primary_key_name: None,
        unique_keys,
        indexes,
        foreign_keys: parse_foreign_keys(table, fk_rows)?,
        checks: vec![],
        exclusions: vec![],
        comment: None,
        triggers: trigger_rows
            .iter()
            .map(|r| trigger(d, text(r, 0, "trigger name")?, text(r, 1, "trigger sql")?))
            .collect::<Result<_, DbError>>()?,
    })
}

/// `CatalogRequest::Schema`: [`table_schema`]'s statements for every
/// table at once (each row led by its table's name), then each table's,
/// view's and trigger's stored `CREATE`.
pub fn schema(d: &Dialect, database: &str, _: Option<&str>) -> Vec<Sql> {
    let db = quote_ident(d, database);
    let params = || vec![Value::text(database)];
    vec![
        Sql::new(
            format!(
                "SELECT m.name, l.type, l.wr FROM {db}.sqlite_master m \
                 JOIN pragma_table_list l ON l.schema = ?1 AND l.name = m.name \
                 WHERE {TABLES} ORDER BY m.name"
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT m.name, x.name, x.type, x.\"notnull\", x.dflt_value, x.pk, x.hidden \
                 FROM {db}.sqlite_master m JOIN pragma_table_xinfo(m.name, ?1) x \
                 WHERE {TABLES} AND x.hidden IN (0, 2, 3) ORDER BY m.name, x.cid"
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT m.name, il.name, il.\"unique\", il.origin, il.partial, ii.seqno, ii.name, s.sql \
                 FROM {db}.sqlite_master m JOIN pragma_index_list(m.name, ?1) il \
                 JOIN pragma_index_info(il.name, ?1) ii \
                 LEFT JOIN {db}.sqlite_master s ON s.type = 'index' AND s.name = il.name \
                 WHERE {TABLES} ORDER BY m.name, il.name, ii.seqno"
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT m.name, fk.id, fk.seq, fk.\"table\", fk.\"from\", \
                 COALESCE(fk.\"to\", (SELECT p.name FROM pragma_table_info(fk.\"table\", ?1) p \
                   WHERE p.pk = fk.seq + 1)), \
                 fk.on_update, fk.on_delete \
                 FROM {db}.sqlite_master m JOIN pragma_foreign_key_list(m.name, ?1) fk \
                 WHERE {TABLES} ORDER BY m.name, fk.id, fk.seq"
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT m.tbl_name, m.name, m.sql FROM {db}.sqlite_master m \
                 WHERE m.type = 'trigger' AND ?1 = ?1 ORDER BY m.tbl_name, m.name"
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT m.type, m.name, m.tbl_name, m.sql FROM {db}.sqlite_master m \
                 WHERE m.type IN ('table', 'view', 'trigger') AND m.sql IS NOT NULL \
                 AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND ?1 = ?1 \
                 ORDER BY m.type, m.name"
            ),
            params(),
        ),
    ]
}

/// [`schema`]'s rows read.
pub fn parse_schema(
    d: &Dialect,
    database: &str,
    _: Option<&str>,
    results: &[Vec<Vec<Value>>],
) -> Result<SchemaModel, DbError> {
    let (tables, rest) = results.split_at(results.len().min(5));
    let [stored] = rest else {
        return Err(unexpected("schema result count"));
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef {
            database: Some(database.to_string()),
            schema: None,
            name: text(r, 0, "table")?.to_string(),
        })
    };
    let mut model = SchemaModel {
        database: database.to_string(),
        ..SchemaModel::default()
    };
    for (table, results) in per_table(tables, 1, named)? {
        let mut t = parse_table_schema(d, &table, &results)?;
        t.table.database = None;
        for fk in &mut t.foreign_keys {
            if fk.references.database.as_deref() == Some(database) {
                fk.references.database = None;
            }
        }
        model.tables.push(t);
    }
    for r in stored {
        let name = text(r, 1, "name")?.to_string();
        let sql = text(r, 3, "sql")?
            .trim_end()
            .trim_end_matches(';')
            .to_string();
        let kind = match text(r, 0, "type")? {
            "table" => {
                model.table_sql.insert(name, sql);
                continue;
            }
            "view" => ObjectKind::View,
            _ => ObjectKind::Trigger,
        };
        model.definitions.push(Definition {
            kind,
            table: (kind == ObjectKind::Trigger)
                .then(|| text(r, 2, "table").map(str::to_string))
                .transpose()?,
            name,
            sql: Some(sql),
        });
    }
    Ok(model)
}

/// User tables of the attached database `?1`, as `m` (for the pragmas).
const TABLES: &str = "m.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'";

/// How the database's tables connect, in the order [`parse_relations`]
/// takes their rows, each led by the table's name: foreign keys (as
/// [`table_schema`] reads them), the columns that are in a key, indexes
/// (likewise), and the views' SQL, which is read for the tables they name.
pub fn relations(d: &Dialect, database: &str) -> Vec<Sql> {
    let db = quote_ident(d, database);
    let params = vec![Value::text(database)];
    vec![
        Sql::new(
            format!(
                "SELECT m.name, fk.id, fk.seq, fk.\"table\", fk.\"from\", \
                 COALESCE(fk.\"to\", (SELECT p.name FROM pragma_table_info(fk.\"table\", ?1) p \
                   WHERE p.pk = fk.seq + 1)), fk.on_update, fk.on_delete \
                 FROM {db}.sqlite_master m JOIN pragma_foreign_key_list(m.name, ?1) fk \
                 WHERE {TABLES} ORDER BY m.name, fk.id, fk.seq"
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT m.name, p.name, p.pk, p.\"notnull\" \
                 FROM {db}.sqlite_master m JOIN pragma_table_info(m.name, ?1) p \
                 WHERE {TABLES} AND (p.pk > 0 \
                   OR EXISTS (SELECT 1 FROM pragma_foreign_key_list(m.name, ?1) f \
                     WHERE f.\"from\" = p.name) \
                   OR EXISTS (SELECT 1 FROM pragma_index_list(m.name, ?1) il \
                     JOIN pragma_index_info(il.name, ?1) ii WHERE il.\"unique\" AND ii.name = p.name)) \
                 ORDER BY m.name, p.cid"
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT m.name, il.name, il.\"unique\", il.origin, il.partial, ii.seqno, ii.name, x.sql \
                 FROM {db}.sqlite_master m JOIN pragma_index_list(m.name, ?1) il \
                 JOIN pragma_index_info(il.name, ?1) ii \
                 LEFT JOIN {db}.sqlite_master x ON x.type = 'index' AND x.name = il.name \
                 WHERE {TABLES} ORDER BY m.name, il.name, ii.seqno"
            ),
            params.clone(),
        ),
        Sql::new(
            format!("SELECT name, sql FROM {db}.sqlite_master WHERE type = 'view' ORDER BY name"),
            vec![],
        ),
    ]
}

pub fn parse_relations(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
) -> Result<Relations, DbError> {
    let [fk_rows, key_rows, index_rows, view_rows] = results else {
        return Err(unexpected("relations result count"));
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef {
            database: Some(database.to_string()),
            schema: None,
            name: text(r, 0, "table")?.to_string(),
        })
    };
    let mut tables: std::collections::BTreeMap<TableRef, TableKeys> = Default::default();
    fn entry(
        tables: &mut std::collections::BTreeMap<TableRef, TableKeys>,
        t: TableRef,
    ) -> &mut TableKeys {
        tables.entry(t.clone()).or_insert_with(|| TableKeys::new(t))
    }
    for (table, rows) in by_table(fk_rows, 1, named)? {
        entry(&mut tables, table.clone()).foreign_keys = parse_foreign_keys(&table, &rows)?;
    }
    for (table, rows) in by_table(key_rows, 1, named)? {
        let keys = entry(&mut tables, table);
        let mut primary: Vec<(i64, String)> = Vec::new();
        for r in &rows {
            let column = text(r, 0, "key column")?.to_string();
            match int(r, 1, "column pk")? {
                0 if int(r, 2, "column notnull")? == 0 => keys.nullable.push(column),
                0 => {}
                pk => primary.push((pk, column)),
            }
        }
        primary.sort();
        keys.primary_key =
            (!primary.is_empty()).then(|| primary.into_iter().map(|(_, c)| c).collect());
    }
    for (table, rows) in by_table(index_rows, 1, named)? {
        let (unique_keys, indexes) = parse_indexes(&rows)?;
        let keys = entry(&mut tables, table);
        keys.unique_keys = unique_keys;
        keys.indexed = indexes.into_iter().filter_map(|i| i.key).collect();
    }
    // A nullable column is listed only where it is in some key.
    for keys in tables.values_mut() {
        let in_key = |c: &String| {
            keys.foreign_keys.iter().any(|f| f.columns.contains(c))
                || keys.unique_keys.iter().any(|u| u.columns.contains(c))
        };
        let nullable = std::mem::take(&mut keys.nullable);
        keys.nullable = nullable.into_iter().filter(|c| in_key(c)).collect();
    }
    let views = view_rows
        .iter()
        .map(|r| {
            Ok(ViewSource {
                view: named(r)?,
                tables: view_tables(d, opt_text(r, 1, "view sql")?.unwrap_or(""), Some(database)),
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Relations {
        tables: tables.into_values().collect(),
        views,
    })
}

/// A view's or trigger's `CREATE` as stored.
pub fn definition(d: &Dialect, o: &ObjectRef) -> Result<Sql, DbError> {
    let kind = match o.kind {
        ObjectKind::View => "view",
        ObjectKind::Trigger => "trigger",
        _ => return Err(DbError::other("SQLite has no text for this object")),
    };
    Ok(Sql::new(
        format!(
            "SELECT sql || ';' FROM {}.sqlite_master WHERE type = ?1 AND name = ?2",
            quote_ident(d, &o.database)
        ),
        vec![Value::text(kind), Value::text(&o.name)],
    ))
}

pub fn parse_definition(_: &ObjectRef, rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    match rows.first() {
        Some(r) => Ok(opt_text(r, 0, "definition")?.map(str::to_string)),
        None => Err(unexpected("no such object")),
    }
}

/// Columns whose names end in `id`, with their declared type.
pub fn id_columns(d: &Dialect, database: &str) -> Sql {
    Sql::new(
        format!(
            "SELECT ?1, m.name, p.name, p.type FROM {}.sqlite_master m \
             JOIN pragma_table_info(m.name, ?1) p \
             WHERE {TABLES} AND lower(p.name) LIKE '%id' ORDER BY m.name, p.cid",
            quote_ident(d, database)
        ),
        vec![Value::text(database)],
    )
}

pub fn parse_id_columns(rows: &[Vec<Value>]) -> Result<Vec<IdColumn>, DbError> {
    rows.iter()
        .map(|r| {
            let declared = opt_text(r, 3, "column type")?.unwrap_or("");
            Ok(IdColumn {
                table: TableRef {
                    database: Some(text(r, 0, "database")?.to_string()),
                    schema: None,
                    name: text(r, 1, "table")?.to_string(),
                },
                column: text(r, 2, "column")?.to_string(),
                ty: crate::catalog::base_type(declared),
            })
        })
        .collect()
}

fn database_of(table: &TableRef) -> &str {
    table.database.as_deref().unwrap_or("main")
}

/// Rows of the index query: one per key column, grouped by index name.
fn parse_indexes(rows: &[Vec<Value>]) -> Result<(Vec<UniqueKey>, Vec<Index>), DbError> {
    let mut unique_keys = Vec::new();
    let mut indexes = Vec::new();
    for group in rows.chunk_by(|a, b| a.first() == b.first()) {
        let first = &group[0];
        let name = text(first, 0, "index name")?;
        let sql = opt_text(first, 6, "index sql")?.unwrap_or("");
        let (expressions, predicate) = index_parts(sql);
        let mut columns = Vec::with_capacity(group.len());
        let mut key = Some(Vec::with_capacity(group.len()));
        for r in group {
            let column = match opt_text(r, 5, "index column")? {
                Some(c) => {
                    if let Some(k) = key.as_mut() {
                        k.push(c.to_string());
                    }
                    c.to_string()
                }
                // An expression: its text from the CREATE INDEX statement.
                None => {
                    key = None;
                    let seqno = usize::try_from(int(r, 4, "index seqno")?)
                        .map_err(|_| unexpected("index seqno"))?;
                    expressions
                        .get(seqno)
                        .cloned()
                        .ok_or_else(|| unexpected("index expression"))?
                }
            };
            columns.push(column);
        }
        match text(first, 2, "index origin")? {
            // The primary key comes from the columns' pk positions.
            "pk" => {}
            // Unique constraints get internal `sqlite_autoindex_*` names, even when named.
            "u" => unique_keys.push(UniqueKey {
                name: None,
                columns,
            }),
            _ => indexes.push(Index {
                name: name.to_string(),
                columns,
                key,
                unique: int(first, 1, "index unique")? != 0,
                method: None,
                predicate: if int(first, 3, "index partial")? != 0 {
                    Some(predicate.ok_or_else(|| unexpected("partial index predicate"))?)
                } else {
                    None
                },
            }),
        }
    }
    Ok((unique_keys, indexes))
}

/// Rows of the foreign-key query: one per column, grouped by key id.
fn parse_foreign_keys(table: &TableRef, rows: &[Vec<Value>]) -> Result<Vec<ForeignKey>, DbError> {
    let action = |r: &[Value], i: usize| -> Result<Option<String>, DbError> {
        Ok(opt_text(r, i, "foreign key action")?
            .filter(|a| !a.eq_ignore_ascii_case("NO ACTION"))
            .map(str::to_string))
    };
    rows.chunk_by(|a, b| a.first() == b.first())
        .map(|group| {
            let first = &group[0];
            let mut columns = Vec::with_capacity(group.len());
            let mut referenced_columns = Vec::with_capacity(group.len());
            for r in group {
                columns.push(text(r, 3, "foreign key column")?.to_string());
                // NULL only when the parent has no such key: the key is broken, show what there is.
                if let Some(to) = opt_text(r, 4, "referenced column")? {
                    referenced_columns.push(to.to_string());
                }
            }
            Ok(ForeignKey {
                name: None,
                columns,
                references: TableRef {
                    database: table.database.clone(),
                    schema: None,
                    name: text(first, 2, "referenced table")?.to_string(),
                },
                referenced_columns,
                on_update: action(first, 5)?,
                on_delete: action(first, 6)?,
            })
        })
        .collect()
}

/// Splits `CREATE INDEX … ON t (a, lower(b) DESC) WHERE p` into the key
/// expressions as written and the predicate, reading quotes and brackets so a
/// `(` or `,` inside a name or string doesn't count.
fn index_parts(sql: &str) -> (Vec<String>, Option<String>) {
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut key_start = 0;
    let mut list_end = None;
    for (i, c) in sql.char_indices() {
        if let Some(q) = quote {
            // A doubled quote closes and reopens, which reads the same.
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '[' => quote = Some(']'),
            '(' => {
                depth += 1;
                if depth == 1 {
                    key_start = i + 1;
                }
            }
            ',' if depth == 1 => {
                keys.push(sql[key_start..i].trim().to_string());
                key_start = i + 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    keys.push(sql[key_start..i].trim().to_string());
                    list_end = Some(i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let predicate = list_end.and_then(|end| {
        let rest = sql[end..].trim_start();
        rest.get(..5)
            .filter(|w| w.eq_ignore_ascii_case("WHERE"))
            .map(|_| rest[5..].trim().to_string())
    });
    (keys, predicate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::row;
    use rt_core::{Product, ServerInfo, TypeCategory, Version};

    fn d() -> Dialect {
        Dialect::for_server(&ServerInfo {
            product: Product::Sqlite,
            version: Version::new(3, 54, 1),
        })
        .unwrap()
    }

    #[test]
    fn queries_bind_names_and_quote_the_database() {
        let t = TableRef {
            database: Some("aux \"db\"".into()),
            schema: None,
            name: "Mixed Case".into(),
        };
        let qs = table_schema(&d(), &t);
        assert_eq!(qs.len(), 5);
        for q in &qs {
            assert_eq!(
                q.params,
                vec![Value::text("aux \"db\""), Value::text("Mixed Case")]
            );
            assert!(!q.text.contains("Mixed Case"));
        }
        assert!(qs[2].text.contains("\"aux \"\"db\"\"\".sqlite_master"));
        assert!(qs[4].text.contains("\"aux \"\"db\"\"\".sqlite_master"));
        let q = ddl(&d(), &t);
        assert!(
            q.text.contains("\"aux \"\"db\"\"\".sqlite_master") && !q.text.contains("Mixed Case")
        );
        assert!(
            objects(&d(), "main")
                .text
                .contains("\"main\".sqlite_master")
        );
    }

    #[test]
    fn index_parts_reads_quotes_and_predicates() {
        let cases: &[(&str, &[&str], Option<&str>)] = &[
            ("CREATE INDEX i ON t (a)", &["a"], None),
            (
                "CREATE INDEX \"child lower(email)\" ON child (lower(email), \"parent_id\" DESC)",
                &["lower(email)", "\"parent_id\" DESC"],
                None,
            ),
            (
                "CREATE UNIQUE INDEX child_email_live ON child (email) WHERE deleted_at IS NULL",
                &["email"],
                Some("deleted_at IS NULL"),
            ),
            (
                "create index [a(b] on `t,u` (substr(x, 1, 2), 'it''s,)') where y in (1, 2)",
                &["substr(x, 1, 2)", "'it''s,)'"],
                Some("y in (1, 2)"),
            ),
            ("", &[], None),
        ];
        for (sql, keys, predicate) in cases {
            let (k, p) = index_parts(sql);
            assert_eq!(k, *keys, "{sql}");
            assert_eq!(p.as_deref(), *predicate, "{sql}");
        }
    }

    #[test]
    fn databases_and_objects() {
        assert_eq!(
            crate::catalog::parse_databases(&[row(&[Some("main")]), row(&[Some("aux db")])]).ok(),
            Some(vec!["main".to_string(), "aux db".to_string()])
        );
        let objects = parse_objects(&[
            row(&[Some("table"), Some("k_pk"), Some("k_pk")]),
            row(&[Some("trigger"), Some("k_pk_touch"), Some("k_pk")]),
            row(&[Some("view"), Some("v_pk"), Some("v_pk")]),
        ]);
        let Ok(objects) = objects else {
            panic!("{objects:?}")
        };
        assert_eq!(
            objects
                .iter()
                .map(|o| (o.kind, o.table.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (ObjectKind::Table, None),
                (ObjectKind::Trigger, Some("k_pk")),
                (ObjectKind::View, None)
            ]
        );
        assert!(parse_objects(&[row(&[Some("index"), Some("i"), Some("t")])]).is_err());
    }

    /// Rows captured from SQLite 3.51 for:
    /// `CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent ON DELETE CASCADE,
    ///  parent_code TEXT, email TEXT, deleted_at TEXT, total REAL GENERATED ALWAYS AS (1) STORED,
    ///  FOREIGN KEY (parent_code) REFERENCES parent (code) ON UPDATE SET NULL)` plus two indexes.
    #[test]
    fn child_table() {
        let t = TableRef {
            database: Some("main".into()),
            schema: None,
            name: "child".into(),
        };
        let kind = vec![row(&[Some("table"), Some("0")])];
        let columns = vec![
            row(&[
                Some("id"),
                Some("INTEGER"),
                Some("0"),
                None,
                Some("1"),
                Some("0"),
            ]),
            row(&[
                Some("parent_id"),
                Some("INTEGER"),
                Some("0"),
                None,
                Some("0"),
                Some("0"),
            ]),
            row(&[
                Some("parent_code"),
                Some("TEXT"),
                Some("0"),
                None,
                Some("0"),
                Some("0"),
            ]),
            row(&[
                Some("email"),
                Some("TEXT"),
                Some("1"),
                Some("'x'"),
                Some("0"),
                Some("0"),
            ]),
            row(&[
                Some("total"),
                Some("REAL"),
                Some("0"),
                None,
                Some("0"),
                Some("3"),
            ]),
            row(&[
                Some("untyped"),
                Some(""),
                Some("0"),
                None,
                Some("0"),
                Some("0"),
            ]),
        ];
        let expr_sql =
            "CREATE INDEX \"child lower(email)\" ON child (lower(email), \"parent_id\" DESC)";
        let live_sql =
            "CREATE UNIQUE INDEX child_email_live ON child (email) WHERE deleted_at IS NULL";
        let indexes = vec![
            row(&[
                Some("child lower(email)"),
                Some("0"),
                Some("c"),
                Some("0"),
                Some("0"),
                None,
                Some(expr_sql),
            ]),
            row(&[
                Some("child lower(email)"),
                Some("0"),
                Some("c"),
                Some("0"),
                Some("1"),
                Some("parent_id"),
                Some(expr_sql),
            ]),
            row(&[
                Some("child_email_live"),
                Some("1"),
                Some("c"),
                Some("1"),
                Some("0"),
                Some("email"),
                Some(live_sql),
            ]),
            row(&[
                Some("sqlite_autoindex_child_1"),
                Some("1"),
                Some("u"),
                Some("0"),
                Some("0"),
                Some("parent_code"),
                None,
            ]),
        ];
        let fks = vec![
            row(&[
                Some("0"),
                Some("0"),
                Some("parent"),
                Some("parent_code"),
                Some("code"),
                Some("SET NULL"),
                Some("NO ACTION"),
            ]),
            row(&[
                Some("1"),
                Some("0"),
                Some("parent"),
                Some("parent_id"),
                Some("id"),
                Some("NO ACTION"),
                Some("CASCADE"),
            ]),
        ];
        let s = parse_table_schema(&d(), &t, &[kind, columns, indexes, fks, vec![]]);
        let Ok(s) = s else { panic!("{s:?}") };

        assert_eq!(s.kind, TableKind::Table);
        assert_eq!(s.primary_key, Some(vec!["id".to_string()]));
        let id = &s.columns[0];
        assert!(
            id.identity == Some(rt_core::Identity::ByDefault) && !id.nullable,
            "INTEGER PRIMARY KEY is the rowid alias"
        );
        assert_eq!(s.columns[3].default.as_deref(), Some("'x'"));
        assert!(!s.columns[3].nullable);
        assert!(s.columns[4].generated);
        assert_eq!(s.columns[5].ty.category, TypeCategory::Other);
        assert_eq!(
            s.unique_keys,
            vec![UniqueKey {
                name: None,
                columns: vec!["parent_code".into()]
            }]
        );
        assert_eq!(s.indexes.len(), 2);
        assert_eq!(s.indexes[0].columns, vec!["lower(email)", "parent_id"]);
        assert_eq!(s.indexes[0].predicate, None);
        assert!(s.indexes[1].unique);
        assert_eq!(
            s.indexes[1].predicate.as_deref(),
            Some("deleted_at IS NULL")
        );
        assert_eq!(s.foreign_keys.len(), 2);
        assert_eq!(s.foreign_keys[0].referenced_columns, vec!["code"]);
        assert_eq!(s.foreign_keys[0].on_update.as_deref(), Some("SET NULL"));
        assert_eq!(s.foreign_keys[0].on_delete, None);
        assert_eq!(s.foreign_keys[1].on_delete.as_deref(), Some("CASCADE"));
        assert_eq!(
            s.foreign_keys[1].references.database.as_deref(),
            Some("main")
        );
    }

    #[test]
    fn key_nullability_follows_sqlite_rules() {
        let t = TableRef::new("t");
        let col = |name: &str, ty: &str, pk: &str| {
            row(&[Some(name), Some(ty), Some("0"), None, Some(pk), Some("0")])
        };
        // WITHOUT ROWID: key columns are never NULL.
        let s = parse_table_schema(
            &d(),
            &t,
            &[
                vec![row(&[Some("table"), Some("1")])],
                vec![col("a", "INTEGER", "1"), col("b", "TEXT", "2")],
                vec![],
                vec![],
                vec![],
            ],
        );
        let Ok(s) = s else { panic!("{s:?}") };
        assert_eq!(s.primary_key, Some(vec!["a".to_string(), "b".to_string()]));
        assert!(
            s.columns
                .iter()
                .all(|c| !c.nullable && c.identity.is_none())
        );
        // A rowid table's `INT PRIMARY KEY` is not the rowid alias and can hold NULL.
        let s = parse_table_schema(
            &d(),
            &t,
            &[
                vec![row(&[Some("table"), Some("0")])],
                vec![col("x", "INT", "1")],
                vec![],
                vec![],
                vec![],
            ],
        );
        let Ok(s) = s else { panic!("{s:?}") };
        assert!(s.columns[0].nullable && s.columns[0].identity.is_none());
        // A missing table, and a wrong result count.
        assert!(parse_table_schema(&d(), &t, &[vec![], vec![], vec![], vec![], vec![]]).is_err());
        assert!(parse_table_schema(&d(), &t, &[vec![]]).is_err());
    }

    #[test]
    fn trigger_timing_and_event_from_its_text() {
        let t = |sql: &str| trigger(&d(), "t", sql).map(|t| (t.timing, t.events));
        let ok = |timing: &str, event: &str| Ok((timing.to_string(), vec![event.to_string()]));
        assert_eq!(
            t("CREATE TRIGGER k_pk_touch AFTER UPDATE ON k_pk BEGIN SELECT 1; END"),
            ok("AFTER", "UPDATE")
        );
        assert_eq!(
            t(
                "create temp trigger if not exists main.\"before\" /* x */ instead of delete on v begin select 1; end"
            ),
            ok("INSTEAD OF", "DELETE")
        );
        assert_eq!(
            t("CREATE TRIGGER [after] INSERT ON t BEGIN SELECT 1; END"),
            ok("BEFORE", "INSERT")
        );
        assert_eq!(
            t("CREATE TRIGGER x before update of a, b on t begin select 1; end"),
            ok("BEFORE", "UPDATE")
        );
        assert!(t("CREATE TABLE t (a)").is_err());
    }
}
