//! How schema diff's changes are written for DuckDB: like SQLite, a
//! table whose columns, keys or checks change is made again
//! (`Step::RebuildTable`). DuckDB can't alter a table that has an index
//! (but to add a column), change a key column's type, or add a constraint
//! to a table: a rebuild does all of these. A table another's foreign key
//! points at can't be dropped, so it can't be rebuilt either.

use rt_core::{Column, DbError, Definition, Index, ObjectKind, TableRef, TableSchema};

use crate::ddl;
use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_literal, quote_table};
use crate::schema_diff::{Alter, create_as, rebuilt, rebuilt_key, rebuilt_named};

pub(crate) static ALTER: Alter = Alter {
    transactional: true,
    rebuilds: true,
    around_rebuild: None,
    index_build: None,
    header: &["One transaction: if a statement fails, nothing changes."],
    create_table,
    add_column,
    alter_column: rebuilt,
    drop_primary_key: rebuilt_key,
    drop_unique: rebuilt_named,
    drop_foreign_key: rebuilt_named,
    drop_check: rebuilt_named,
    create_index,
    drop_index,
    table_comment,
    drop_definition,
    replaces_routines: false,
};

/// The stored `CREATE` (with its keys, checks and foreign keys) in the
/// target's schema, then the indexes and comments.
fn create_table(d: &Dialect, s: &TableSchema, sql: Option<&str>) -> Result<Vec<String>, DbError> {
    let Some(sql) = sql else {
        return ddl::create_table(d, s);
    };
    let create = create_as(d, sql, &quote_table(d, &s.table))
        .ok_or_else(|| DbError::other(format!("{}'s CREATE couldn't be read", s.table.name)))?;
    let mut out = vec![create];
    out.extend(s.indexes.iter().map(|i| create_index(d, s, i)));
    if let Some(c) = &s.comment {
        out.push(table_comment(d, &s.table, Some(c)));
    }
    for c in &s.columns {
        if c.comment.is_some() {
            out.push(column_comment(d, &s.table, &c.name, c.comment.as_deref()));
        }
    }
    Ok(out)
}

/// DuckDB adds a column without constraints: NOT NULL follows on its own.
fn add_column(d: &Dialect, s: &TableSchema, c: &Column) -> Vec<String> {
    let table = quote_table(d, &s.table);
    let col = quote_ident(d, &c.name);
    let mut def = format!("{col} {}", c.ty.engine_name);
    match (&c.default, c.generated) {
        (Some(e), true) => def.push_str(&format!(" GENERATED ALWAYS AS ({e})")),
        (Some(e), false) => def.push_str(&format!(" DEFAULT {e}")),
        (None, _) => {}
    }
    let mut out = vec![format!("ALTER TABLE {table} ADD COLUMN {def}")];
    if !c.nullable {
        out.push(format!(
            "ALTER TABLE {table} ALTER COLUMN {col} SET NOT NULL"
        ));
    }
    if c.comment.is_some() {
        out.push(column_comment(d, &s.table, &c.name, c.comment.as_deref()));
    }
    out
}

fn column_comment(d: &Dialect, t: &TableRef, column: &str, text: Option<&str>) -> String {
    format!(
        "COMMENT ON COLUMN {}.{} IS {}",
        quote_table(d, t),
        quote_ident(d, column),
        text.map_or("NULL".into(), |c| quote_literal(d, c))
    )
}

fn create_index(d: &Dialect, s: &TableSchema, i: &Index) -> String {
    ddl::create_index(d, &quote_table(d, &s.table), i)
}

fn drop_index(d: &Dialect, t: &TableRef, i: &Index) -> String {
    format!(
        "DROP INDEX {}",
        quote_table(
            d,
            &TableRef {
                database: None,
                schema: t.schema.clone(),
                name: i.name.clone(),
            }
        )
    )
}

fn table_comment(d: &Dialect, t: &TableRef, text: Option<&str>) -> String {
    format!(
        "COMMENT ON TABLE {} IS {}",
        quote_table(d, t),
        text.map_or("NULL".into(), |c| quote_literal(d, c))
    )
}

/// A macro over a table (`AS TABLE …`) drops as `MACRO TABLE`.
fn drop_definition(d: &Dialect, def: &Definition, schema: Option<&str>) -> String {
    let named = quote_table(
        d,
        &TableRef {
            database: None,
            schema: schema.map(str::to_string),
            name: def.name.clone(),
        },
    );
    match def.kind {
        ObjectKind::Function | ObjectKind::Procedure => {
            let table = def
                .sql
                .as_deref()
                .is_some_and(|s| s.contains(") AS TABLE "));
            format!("DROP MACRO {}{named}", if table { "TABLE " } else { "" })
        }
        _ => format!("DROP VIEW {named}"),
    }
}
