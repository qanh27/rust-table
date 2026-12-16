//! How schema diff's changes are written for MySQL and MariaDB: in place,
//! each statement committed on its own (MySQL's DDL isn't transactional).

use rt_core::{Column, DbError, Definition, Identity, Index, ObjectKind, TableRef, TableSchema};

use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_literal, quote_table};
use crate::schema_diff::{Alter, constraint, index_columns, list};

pub(crate) static ALTER: Alter = Alter {
    transactional: false,
    rebuilds: false,
    around_rebuild: None,
    index_build: None,
    header: &[
        "MySQL commits each statement on its own: if one fails, the ones before it stay done.",
    ],
    create_table,
    add_column,
    alter_column,
    drop_primary_key,
    drop_unique,
    drop_foreign_key,
    drop_check,
    create_index,
    drop_index,
    table_comment,
    drop_definition,
    replaces_routines: false,
};

/// A column as `CREATE TABLE` and `MODIFY COLUMN` write it. A generated
/// column is written STORED (the catalog doesn't say which).
fn column(d: &Dialect, c: &Column) -> String {
    let mut out = format!("{} {}", quote_ident(d, &c.name), c.ty.engine_name);
    if c.generated
        && let Some(e) = &c.default
    {
        out.push_str(&format!(" GENERATED ALWAYS AS ({e}) STORED"));
    }
    if !c.nullable {
        out.push_str(" NOT NULL");
    }
    if !c.generated
        && let Some(e) = &c.default
    {
        out.push_str(&format!(" DEFAULT {e}"));
    }
    if c.identity == Some(Identity::ByDefault) || c.identity == Some(Identity::Always) {
        out.push_str(" AUTO_INCREMENT");
    }
    if let Some(comment) = &c.comment {
        out.push_str(&format!(" COMMENT {}", quote_literal(d, comment)));
    }
    out
}

fn create_table(d: &Dialect, s: &TableSchema, _: Option<&str>) -> Result<Vec<String>, DbError> {
    let mut body: Vec<String> = s.columns.iter().map(|c| column(d, c)).collect();
    if let Some(pk) = &s.primary_key {
        body.push(format!("PRIMARY KEY ({})", list(d, pk)));
    }
    for u in &s.unique_keys {
        body.push(format!(
            "{}UNIQUE ({})",
            constraint(d, u.name.as_deref()),
            list(d, &u.columns)
        ));
    }
    for c in &s.checks {
        body.push(format!(
            "{}CHECK ({})",
            constraint(d, c.name.as_deref()),
            c.expression
        ));
    }
    let mut create = format!(
        "CREATE TABLE {} (\n    {}\n)",
        quote_table(d, &s.table),
        body.join(",\n    ")
    );
    if let Some(c) = &s.comment {
        create.push_str(&format!(" COMMENT = {}", quote_literal(d, c)));
    }
    let mut out = vec![create];
    out.extend(s.indexes.iter().map(|i| create_index(d, s, i)));
    Ok(out)
}

fn add_column(d: &Dialect, s: &TableSchema, c: &Column) -> Vec<String> {
    vec![format!(
        "ALTER TABLE {} ADD COLUMN {}",
        quote_table(d, &s.table),
        column(d, c)
    )]
}

fn alter_column(d: &Dialect, s: &TableSchema, _: &Column, to: &Column) -> Vec<String> {
    vec![format!(
        "ALTER TABLE {} MODIFY COLUMN {}",
        quote_table(d, &s.table),
        column(d, to)
    )]
}

fn drop_primary_key(d: &Dialect, t: &TableRef, _: Option<&str>) -> String {
    format!("ALTER TABLE {} DROP PRIMARY KEY", quote_table(d, t))
}

fn drop_unique(d: &Dialect, t: &TableRef, name: &str) -> String {
    format!(
        "ALTER TABLE {} DROP INDEX {}",
        quote_table(d, t),
        quote_ident(d, name)
    )
}

fn drop_foreign_key(d: &Dialect, t: &TableRef, name: &str) -> String {
    format!(
        "ALTER TABLE {} DROP FOREIGN KEY {}",
        quote_table(d, t),
        quote_ident(d, name)
    )
}

fn drop_check(d: &Dialect, t: &TableRef, name: &str) -> String {
    format!(
        "ALTER TABLE {} DROP CONSTRAINT {}",
        quote_table(d, t),
        quote_ident(d, name)
    )
}

/// FULLTEXT and SPATIAL are kinds of index; BTREE and HASH the default.
fn create_index(d: &Dialect, s: &TableSchema, i: &Index) -> String {
    let kind = match i.method.as_deref() {
        Some(m @ ("FULLTEXT" | "SPATIAL")) => format!("{m} "),
        _ if i.unique => "UNIQUE ".into(),
        _ => String::new(),
    };
    format!(
        "CREATE {kind}INDEX {} ON {} ({})",
        quote_ident(d, &i.name),
        quote_table(d, &s.table),
        index_columns(d, s, i)
    )
}

fn drop_index(d: &Dialect, t: &TableRef, i: &Index) -> String {
    format!(
        "DROP INDEX {} ON {}",
        quote_ident(d, &i.name),
        quote_table(d, t)
    )
}

fn table_comment(d: &Dialect, t: &TableRef, text: Option<&str>) -> String {
    format!(
        "ALTER TABLE {} COMMENT = {}",
        quote_table(d, t),
        quote_literal(d, text.unwrap_or(""))
    )
}

fn drop_definition(d: &Dialect, def: &Definition, _: Option<&str>) -> String {
    let what = match def.kind {
        ObjectKind::View | ObjectKind::MaterializedView | ObjectKind::Table => "VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
    };
    format!("DROP {what} {}", quote_ident(d, &def.name))
}
