//! DuckDB catalog: the `duckdb_*` table functions, which cover every
//! attached database, so each query names its database (`$1`) and schema
//! (`$2`). DuckDB keeps each table's and view's `CREATE` (`sql`), shown as
//! the DDL and copied by schema diff. Macros are listed as functions;
//! tables have no triggers.

use rt_core::{
    Check, ColumnType, DbError, Definition, EnumType, IdColumn, Index, ObjectKind, ObjectRef,
    Relations, SchemaModel, TableKeys, TableKind, TableRef, TableSchema, TypeCategory, Value,
    ViewSource,
};

use super::{enum_labels, type_category};
use crate::catalog::{
    Catalog, Keys, Sql, by_table, no_such_table, opt_text, parse_keys, per_table, text, unexpected,
    view_tables,
};
use crate::dialect::Dialect;
use crate::quote::{quote_literal, quote_table};

pub(crate) static CATALOG: Catalog = Catalog {
    databases,
    objects,
    parse_objects: crate::engines::postgres::catalog::parse_objects,
    table_schema,
    parse_table_schema,
    ddl,
    parse_ddl,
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

/// The attached databases, by name; DuckDB's own (`system`, `temp`) left out.
pub fn databases() -> Sql {
    Sql::new(
        "SELECT database_name FROM duckdb_databases() WHERE NOT internal ORDER BY database_name",
        vec![],
    )
}

/// The kinds' order in the sidebar, as `objects` sorts them.
const KIND_ORDER: &str = "array_position(['table', 'view', 'function'], kind)";

/// Tables, views and macros of database `$1`, as Postgres's objects query
/// gives them: schema, name, kind, trigger table (none), row estimate.
pub fn objects(_: &Dialect, database: &str) -> Sql {
    Sql::new(
        format!(
            "SELECT * FROM (\
             SELECT schema_name, table_name, 'table', NULL::VARCHAR, estimated_size \
             FROM duckdb_tables() WHERE database_name = $1 AND NOT internal \
             UNION ALL \
             SELECT schema_name, view_name, 'view', NULL, NULL \
             FROM duckdb_views() WHERE database_name = $1 AND NOT internal \
             UNION ALL \
             SELECT DISTINCT schema_name, function_name, 'function', NULL, NULL \
             FROM duckdb_functions() WHERE database_name = $1 AND NOT internal \
               AND function_type IN ('macro', 'table_macro') \
             ) AS o(schema, name, kind, tbl, estimate) \
             ORDER BY schema, {KIND_ORDER}, name"
        ),
        vec![Value::text(database)],
    )
}

/// `$1` database, `$2` schema, `$3` name: the table's (or the session's
/// current) database and schema where it names none.
fn named_params(table: &TableRef) -> Vec<Value> {
    let or_null = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::text);
    vec![
        or_null(&table.database),
        or_null(&table.schema),
        Value::text(&table.name),
    ]
}

/// The condition on alias `a` for one table (`whole`: every table of the
/// schema), with [`named_params`] or [`schema_params`] bound.
fn scope(a: &str, column: &str, whole: bool) -> String {
    let mut out = format!(
        "{a}database_name = coalesce($1, current_database()) \
         AND {a}schema_name = coalesce($2, current_schema())"
    );
    if !whole {
        out.push_str(&format!(" AND {a}{column} = $3"));
    }
    out
}

/// One table's structure, in the order [`parse_table_schema`] takes the
/// rows: the relation, columns, keys (a row per column), checks, indexes.
pub fn table_schema(_: &Dialect, table: &TableRef) -> Vec<Sql> {
    let params = named_params(table);
    let mut out = vec![Sql::new(
        format!(
            "SELECT 'table', comment FROM duckdb_tables() WHERE {} \
             UNION ALL SELECT 'view', comment FROM duckdb_views() WHERE {}",
            scope("", "table_name", false),
            scope("", "view_name", false)
        ),
        params.clone(),
    )];
    out.extend(table_queries(false, params));
    out
}

/// [`table_schema`]'s statements after the relation's: for one table, or
/// for every table of the schema (`whole`), each row then led by the
/// schema and table so many tables' rows can be told apart.
fn table_queries(whole: bool, params: Vec<Value>) -> Vec<Sql> {
    let lead = |a: &str| {
        if whole {
            format!("{a}schema_name, {a}table_name, ")
        } else {
            String::new()
        }
    };
    let s = |a: &str| scope(a, "table_name", whole);
    vec![
        Sql::new(
            format!(
                "SELECT {}c.column_name, c.data_type, c.is_nullable, c.column_default, \
                   coalesce(i.is_generated = 'ALWAYS', false), c.comment \
                 FROM duckdb_columns() c LEFT JOIN information_schema.columns i \
                   ON i.table_catalog = c.database_name AND i.table_schema = c.schema_name \
                   AND i.table_name = c.table_name AND i.column_name = c.column_name \
                 WHERE {} ORDER BY {}c.column_index",
                lead("c."),
                s("c."),
                lead("c.")
            ),
            params.clone(),
        ),
        // A row per constrained column; a foreign key's referenced table is
        // in the same schema (DuckDB names only the table).
        Sql::new(
            format!(
                "SELECT {}c.constraint_name, c.constraint_type, k.ord, \
                   c.constraint_column_names[k.ord], c.schema_name, c.referenced_table, \
                   c.referenced_column_names[k.ord], 'NO ACTION', 'NO ACTION' \
                 FROM duckdb_constraints() c, range(1, len(c.constraint_column_names) + 1) AS k(ord) \
                 WHERE {} AND c.constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY') \
                 ORDER BY {}c.constraint_type, c.constraint_name, k.ord",
                lead("c."),
                s("c."),
                lead("c.")
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT {}c.constraint_name, c.expression FROM duckdb_constraints() c \
                 WHERE {} AND c.constraint_type = 'CHECK' ORDER BY {}c.constraint_name",
                lead("c."),
                s("c."),
                lead("c.")
            ),
            params.clone(),
        ),
        // Indexes made with CREATE INDEX (keys' own aren't listed).
        Sql::new(
            format!(
                "SELECT {}x.index_name, x.is_unique, x.expressions FROM duckdb_indexes() x \
                 WHERE {} ORDER BY {}x.index_name",
                lead("x."),
                s("x."),
                lead("x.")
            ),
            params,
        ),
    ]
}

pub fn parse_table_schema(
    d: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    let [rel_rows, rest @ ..] = results else {
        return Err(unexpected("table schema result count"));
    };
    let Some(rel) = rel_rows.first() else {
        return Err(no_such_table(table));
    };
    let kind = match text(rel, 0, "relation kind")? {
        "view" => TableKind::View,
        _ => TableKind::Table,
    };
    let mut s = parse_table(d, table.clone(), rest)?;
    s.kind = kind;
    s.comment = opt_text(rel, 1, "table comment")?.map(str::to_string);
    Ok(s)
}

/// A table from [`table_queries`]' rows (without their lead).
fn parse_table(
    d: &Dialect,
    table: TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    let [column_rows, key_rows, check_rows, index_rows] = results else {
        return Err(unexpected("table schema result count"));
    };
    let mut columns = Vec::with_capacity(column_rows.len());
    for r in column_rows {
        let engine_name = text(r, 1, "column type")?.to_string();
        let category = type_category(&engine_name);
        columns.push(rt_core::Column {
            name: text(r, 0, "column name")?.to_string(),
            enum_labels: if category == TypeCategory::Enum {
                enum_labels(&engine_name)
            } else {
                Vec::new()
            },
            ty: ColumnType {
                engine_name,
                category,
            },
            nullable: text(r, 2, "column nullable")? == "true",
            // A generated column's "default" is its expression.
            default: opt_text(r, 3, "column default")?.map(str::to_string),
            identity: None,
            generated: text(r, 4, "column generated")? == "true",
            comment: opt_text(r, 5, "column comment")?.map(str::to_string),
        });
    }
    let Keys {
        primary_key,
        primary_key_name,
        unique_keys,
        foreign_keys,
    } = parse_keys(
        key_rows,
        ["PRIMARY KEY", "UNIQUE", "FOREIGN KEY"],
        |r| {
            Ok(TableRef {
                database: table.database.clone(),
                schema: Some(text(r, 4, "referenced schema")?.to_string()),
                name: text(r, 5, "referenced table")?.to_string(),
            })
        },
        |_| Ok(None),
    )?;
    let checks = check_rows
        .iter()
        .map(|r| {
            Ok(Check {
                name: Some(text(r, 0, "check name")?.to_string()),
                expression: text(r, 1, "check expression")?.to_string(),
            })
        })
        .collect::<Result<_, DbError>>()?;
    let indexes = index_rows
        .iter()
        .map(|r| {
            let parts = index_parts(text(r, 2, "index expressions")?);
            let key = parts.iter().map(|(_, c)| c.clone()).collect();
            Ok(Index {
                name: text(r, 0, "index name")?.to_string(),
                columns: parts
                    .into_iter()
                    .map(|(sql, column)| match column {
                        Some(c) => crate::quote::quote_ident(d, &c),
                        None => sql,
                    })
                    .collect(),
                key,
                unique: text(r, 1, "index unique")? == "true",
                method: None,
                predicate: None,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(TableSchema {
        table,
        kind: TableKind::Table,
        columns,
        primary_key,
        primary_key_name,
        unique_keys,
        indexes,
        foreign_keys,
        checks,
        exclusions: Vec::new(),
        comment: None,
        triggers: Vec::new(),
    })
}

/// An index's parts from `duckdb_indexes().expressions`, which DuckDB
/// prints as a list (`[a, '((a + 1))']`): each part's SQL, and the
/// column where the part is one.
fn index_parts(expressions: &str) -> Vec<(String, Option<String>)> {
    split_list(expressions)
        .into_iter()
        .map(|part| {
            let column = plain_column(&part);
            (part, column)
        })
        .collect()
}

/// The items of a list as DuckDB prints one (`[a, 'b, c', 'it\'s']`): a
/// quoted item has `\` before a `'` or `\` of its own.
fn split_list(text: &str) -> Vec<String> {
    let inner = text
        .trim()
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .unwrap_or(text);
    let mut items = Vec::new();
    let mut item = String::new();
    // An item was begun (`''` is an empty one).
    let mut begun = false;
    let mut depth = 0usize;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        begun = true;
        match c {
            '\'' if item.is_empty() => {
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => item.extend(chars.next()),
                        '\'' => break,
                        c => item.push(c),
                    }
                }
            }
            '(' | '[' | '{' => {
                depth += 1;
                item.push(c);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                item.push(c);
            }
            ',' if depth == 0 => {
                items.push(std::mem::take(&mut item));
                if chars.peek() == Some(&' ') {
                    chars.next();
                }
            }
            c => item.push(c),
        }
    }
    if begun {
        items.push(item);
    }
    items
}

/// `part` names one column: a plain word or a quoted name.
fn plain_column(part: &str) -> Option<String> {
    if let Some(inner) = part.strip_prefix('"').and_then(|p| p.strip_suffix('"')) {
        return Some(inner.replace("\"\"", "\""));
    }
    let mut chars = part.chars();
    let first = chars.next()?;
    ((first.is_alphabetic() || first == '_') && chars.all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| part.to_string())
}

/// A table's or view's `CREATE`; a table's indexes follow.
pub fn ddl(_: &Dialect, table: &TableRef) -> Sql {
    Sql::new(
        format!(
            "SELECT t.sql || coalesce((SELECT chr(10) || string_agg(x.sql, chr(10) \
               ORDER BY x.index_name) FROM duckdb_indexes() x WHERE {}), '') \
             FROM duckdb_tables() t WHERE {} \
             UNION ALL SELECT sql FROM duckdb_views() WHERE {}",
            scope("x.", "table_name", false),
            scope("t.", "table_name", false),
            scope("", "view_name", false)
        ),
        named_params(table),
    )
}

pub fn parse_ddl(rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    let Some(r) = rows.first() else {
        return Err(unexpected("no such table"));
    };
    Ok(opt_text(r, 0, "definition")?.map(str::to_string))
}

/// How database `$1`'s tables connect: key constraints (a row per column,
/// with whether the column takes NULL), indexes, and views' text.
pub fn relations(_: &Dialect, database: &str) -> Vec<Sql> {
    let params = || vec![Value::text(database)];
    vec![
        Sql::new(
            "SELECT c.schema_name, c.table_name, c.constraint_name, c.constraint_type, c.ord, \
               c.constraint_column_names[c.ord], c.schema_name, c.referenced_table, \
               c.referenced_column_names[c.ord], 'NO ACTION', 'NO ACTION', col.is_nullable \
             FROM (SELECT c.*, k.ord FROM duckdb_constraints() c, \
               range(1, len(c.constraint_column_names) + 1) AS k(ord) \
               WHERE c.database_name = $1 \
                 AND c.constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY')) c \
             LEFT JOIN duckdb_columns() col ON col.database_name = c.database_name \
               AND col.schema_name = c.schema_name AND col.table_name = c.table_name \
               AND col.column_name = c.constraint_column_names[c.ord] \
             ORDER BY c.schema_name, c.table_name, c.constraint_type, c.constraint_name, c.ord",
            params(),
        ),
        Sql::new(
            "SELECT schema_name, table_name, index_name, expressions FROM duckdb_indexes() \
             WHERE database_name = $1 ORDER BY schema_name, table_name, index_name",
            params(),
        ),
        Sql::new(
            "SELECT schema_name, view_name, sql FROM duckdb_views() \
             WHERE database_name = $1 AND NOT internal ORDER BY schema_name, view_name",
            params(),
        ),
    ]
}

pub fn parse_relations(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
) -> Result<Relations, DbError> {
    let [key_rows, index_rows, view_rows] = results else {
        return Err(unexpected("relations result count"));
    };
    let in_db = |schema: &str, name: &str| TableRef {
        database: Some(database.to_string()),
        schema: Some(schema.to_string()),
        name: name.to_string(),
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(in_db(text(r, 0, "schema")?, text(r, 1, "table")?))
    };
    let mut tables: Vec<TableKeys> = Vec::new();
    for (table, rows) in by_table(key_rows, 2, named)? {
        let Keys {
            primary_key,
            unique_keys,
            foreign_keys,
            ..
        } = parse_keys(
            &rows,
            ["PRIMARY KEY", "UNIQUE", "FOREIGN KEY"],
            |r| {
                Ok(in_db(
                    text(r, 4, "referenced schema")?,
                    text(r, 5, "referenced table")?,
                ))
            },
            |_| Ok(None),
        )?;
        let mut nullable = Vec::new();
        for r in &rows {
            let column = text(r, 3, "key column")?;
            if opt_text(r, 9, "key column nullable")? == Some("true")
                && !nullable.iter().any(|c| c == column)
            {
                nullable.push(column.to_string());
            }
        }
        tables.push(TableKeys {
            primary_key,
            unique_keys,
            foreign_keys,
            nullable,
            ..TableKeys::new(table)
        });
    }
    tables.sort_by(|a, b| a.table.cmp(&b.table));
    for (table, rows) in by_table(index_rows, 2, named)? {
        let mut prefixes: Vec<Vec<String>> = Vec::new();
        for r in &rows {
            let columns: Vec<String> = index_parts(text(r, 1, "index expressions")?)
                .into_iter()
                .map_while(|(_, c)| c)
                .collect();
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
    let views = view_rows
        .iter()
        .map(|r| {
            let schema = text(r, 0, "view schema")?;
            // `a.b` in a view's text is schema `a`'s table `b`.
            let tables = view_tables(d, opt_text(r, 2, "view sql")?.unwrap_or(""), None)
                .into_iter()
                .map(|t| in_db(t.database.as_deref().unwrap_or(schema), &t.name))
                .collect();
            Ok(ViewSource {
                view: in_db(schema, text(r, 1, "view name")?),
                tables,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Relations { tables, views })
}

/// A view's `CREATE`, or each macro of the name (overloads) as a
/// `CREATE MACRO`, a line between.
pub fn definition(d: &Dialect, o: &ObjectRef) -> Result<Sql, DbError> {
    let table = TableRef {
        database: Some(o.database.clone()),
        schema: o.schema.clone(),
        name: o.name.clone(),
    };
    Ok(match o.kind {
        ObjectKind::View | ObjectKind::MaterializedView => ddl(d, &table),
        ObjectKind::Function | ObjectKind::Procedure => Sql::new(
            format!(
                "SELECT string_agg({} || '(' || array_to_string(parameters, ', ') || ') AS ' \
                   || CASE function_type WHEN 'table_macro' THEN 'TABLE ' ELSE '' END \
                   || macro_definition, chr(10)) \
                 FROM duckdb_functions() WHERE {} AND NOT internal \
                   AND function_type IN ('macro', 'table_macro')",
                // Named in its schema, not the file: the text runs in any.
                quote_literal(
                    d,
                    &format!(
                        "CREATE MACRO {}",
                        quote_table(
                            d,
                            &TableRef {
                                database: None,
                                ..table.clone()
                            }
                        )
                    )
                ),
                scope("", "function_name", false)
            ),
            named_params(&table),
        ),
        ObjectKind::Trigger => return Err(DbError::other("DuckDB has no triggers")),
        ObjectKind::Table => return Err(DbError::other("a table's text is its Structure DDL")),
    })
}

pub fn parse_definition(_: &ObjectRef, rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    match rows.first() {
        Some(r) => Ok(opt_text(r, 0, "definition")?.map(|s| s.trim_end_matches(';').to_string())),
        None => Err(unexpected("no such object")),
    }
}

/// Columns of database `$1`'s tables whose names end in `id` (any case),
/// with their type's name.
pub fn id_columns(_: &Dialect, database: &str) -> Sql {
    Sql::new(
        "SELECT c.schema_name, c.table_name, c.column_name, lower(c.data_type) \
         FROM duckdb_columns() c JOIN duckdb_tables() t ON t.database_name = c.database_name \
           AND t.schema_name = c.schema_name AND t.table_name = c.table_name \
         WHERE c.database_name = $1 AND NOT t.internal AND lower(c.column_name) LIKE '%id' \
         ORDER BY 1, 2, c.column_index",
        vec![Value::text(database)],
    )
}

pub fn parse_id_columns(rows: &[Vec<Value>]) -> Result<Vec<IdColumn>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(IdColumn {
                table: TableRef::in_schema(text(r, 0, "schema")?, text(r, 1, "table")?),
                column: text(r, 2, "column")?.to_string(),
                ty: text(r, 3, "type")?.to_string(),
            })
        })
        .collect()
}

/// `$1` database, `$2` schema (`main` when none is named).
fn schema_params(database: &str, schema: Option<&str>) -> Vec<Value> {
    vec![Value::text(database), Value::text(schema.unwrap_or("main"))]
}

/// `CatalogRequest::Schema`: the tables (each with its stored `CREATE`),
/// then [`table_queries`] for all of them, then the views, macros and enum
/// types.
pub fn schema(_: &Dialect, database: &str, schema: Option<&str>) -> Vec<Sql> {
    let params = || schema_params(database, schema);
    let mut out = vec![Sql::new(
        format!(
            "SELECT schema_name, table_name, comment, sql FROM duckdb_tables() \
             WHERE {} AND NOT internal ORDER BY schema_name, table_name",
            scope("", "table_name", true)
        ),
        params(),
    )];
    out.extend(table_queries(true, params()));
    out.extend([
        Sql::new(
            format!(
                "SELECT view_name, sql FROM duckdb_views() WHERE {} AND NOT internal \
                 ORDER BY view_name",
                scope("", "view_name", true)
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT function_name, string_agg('CREATE MACRO ' || function_name || '(' \
                   || array_to_string(parameters, ', ') || ') AS ' \
                   || CASE function_type WHEN 'table_macro' THEN 'TABLE ' ELSE '' END \
                   || macro_definition, chr(10) ORDER BY macro_definition) \
                 FROM duckdb_functions() WHERE {} AND NOT internal \
                   AND function_type IN ('macro', 'table_macro') \
                 GROUP BY function_name ORDER BY function_name",
                scope("", "function_name", true)
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT type_name, unnest(labels) FROM duckdb_types() \
                 WHERE {} AND NOT internal AND logical_type = 'ENUM' ORDER BY type_name",
                scope("", "type_name", true)
            ),
            params(),
        ),
    ]);
    out
}

/// [`schema`]'s rows read.
pub fn parse_schema(
    d: &Dialect,
    database: &str,
    schema: Option<&str>,
    results: &[Vec<Vec<Value>>],
) -> Result<SchemaModel, DbError> {
    let (tables, rest) = results.split_at(results.len().min(5));
    let [view_rows, macro_rows, enum_rows] = rest else {
        return Err(unexpected("schema result count"));
    };
    let mut model = SchemaModel {
        database: database.to_string(),
        schema: Some(schema.unwrap_or("main").to_string()),
        ..SchemaModel::default()
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef::in_schema(
            text(r, 0, "schema")?,
            text(r, 1, "table")?,
        ))
    };
    for (table, results) in per_table(tables, 2, named)? {
        let [listed, rest @ ..] = results.as_slice() else {
            return Err(unexpected("schema result count"));
        };
        let mut s = parse_table(d, table, rest)?;
        if let Some(r) = listed.first() {
            s.comment = opt_text(r, 0, "table comment")?.map(str::to_string);
            if let Some(sql) = opt_text(r, 1, "table sql")? {
                model
                    .table_sql
                    .insert(s.table.name.clone(), sql.trim_end_matches(';').to_string());
            }
        }
        model.tables.push(s);
    }
    for r in view_rows {
        model.definitions.push(Definition {
            kind: ObjectKind::View,
            name: text(r, 0, "view name")?.to_string(),
            table: None,
            sql: opt_text(r, 1, "view sql")?.map(|s| s.trim_end_matches(';').to_string()),
        });
    }
    for r in macro_rows {
        model.definitions.push(Definition {
            kind: ObjectKind::Function,
            name: text(r, 0, "macro name")?.to_string(),
            table: None,
            sql: opt_text(r, 1, "macro definition")?.map(str::to_string),
        });
    }
    for group in enum_rows.chunk_by(|a, b| a.first() == b.first()) {
        model.enums.push(EnumType {
            name: text(&group[0], 0, "enum name")?.to_string(),
            labels: group
                .iter()
                .map(|r| text(r, 1, "enum label").map(str::to_string))
                .collect::<Result<_, _>>()?,
        });
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_split_as_duckdb_prints_them() {
        assert_eq!(split_list("[a, '((a + 1))']"), ["a", "((a + 1))"]);
        assert_eq!(split_list("['it\\'s', b]"), ["it's", "b"]);
        assert_eq!(split_list("[lower(a, b), c]"), ["lower(a, b)", "c"]);
        assert_eq!(split_list("['']"), [""]);
        assert!(split_list("[]").is_empty());
    }

    #[test]
    fn index_parts_name_their_columns() {
        assert_eq!(
            index_parts("[a, '\"b c\"', '((a + 1))']"),
            [
                ("a".to_string(), Some("a".to_string())),
                ("\"b c\"".to_string(), Some("b c".to_string())),
                ("((a + 1))".to_string(), None),
            ]
        );
    }
}
