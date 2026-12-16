//! How schema diff's changes are written for SQLite: a table whose
//! columns, keys or checks change is made again (`Step::RebuildTable`), so
//! only tables, indexes, views and triggers are written on their own.

use rt_core::{Column, DbError, Definition, Index, ObjectKind, TableRef, TableSchema};

use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_table};
use crate::schema_diff::{Alter, index_columns};

pub(crate) static ALTER: Alter = Alter {
    transactional: true,
    rebuilds: true,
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
    table_comment: no_comments,
    drop_definition,
    replaces_routines: false,
};

/// The stored `CREATE`, then the table's indexes.
fn create_table(d: &Dialect, s: &TableSchema, sql: Option<&str>) -> Result<Vec<String>, DbError> {
    let sql =
        sql.ok_or_else(|| DbError::other(format!("{}'s CREATE wasn't read", s.table.name)))?;
    let mut out = vec![sql.to_string()];
    out.extend(s.indexes.iter().map(|i| create_index(d, s, i)));
    Ok(out)
}

fn add_column(d: &Dialect, s: &TableSchema, c: &Column) -> Vec<String> {
    let mut column = format!("{} {}", quote_ident(d, &c.name), c.ty.engine_name);
    if !c.nullable {
        column.push_str(" NOT NULL");
    }
    if let Some(e) = &c.default {
        column.push_str(&format!(" DEFAULT {e}"));
    }
    vec![format!(
        "ALTER TABLE {} ADD COLUMN {column}",
        quote_table(d, &s.table)
    )]
}

// Columns, keys and checks change by a rebuild: these are never asked for.
fn rebuilt(_: &Dialect, _: &TableSchema, _: &Column, _: &Column) -> Vec<String> {
    Vec::new()
}

fn rebuilt_key(_: &Dialect, t: &TableRef, _: Option<&str>) -> String {
    format!("-- {}: rebuilt", t.name)
}

fn rebuilt_named(_: &Dialect, t: &TableRef, _: &str) -> String {
    format!("-- {}: rebuilt", t.name)
}

fn no_comments(_: &Dialect, t: &TableRef, _: Option<&str>) -> String {
    format!("-- {}: SQLite has no comments", t.name)
}

fn create_index(d: &Dialect, s: &TableSchema, i: &Index) -> String {
    let mut out = format!(
        "CREATE {}INDEX {} ON {} ({})",
        if i.unique { "UNIQUE " } else { "" },
        quote_ident(d, &i.name),
        quote_table(d, &s.table),
        index_columns(d, s, i)
    );
    if let Some(p) = &i.predicate {
        out.push_str(&format!(" WHERE {p}"));
    }
    out
}

fn drop_index(d: &Dialect, _: &TableRef, i: &Index) -> String {
    format!("DROP INDEX {}", quote_ident(d, &i.name))
}

fn drop_definition(d: &Dialect, def: &Definition, _: Option<&str>) -> String {
    let what = match def.kind {
        ObjectKind::Trigger => "TRIGGER",
        _ => "VIEW",
    };
    format!("DROP {what} {}", quote_ident(d, &def.name))
}
