//! How schema diff's changes are written for Postgres: in place, in one
//! transaction.

use rt_core::{Column, DbError, Definition, Identity, Index, ObjectKind, TableRef, TableSchema};

use crate::ddl;
use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_literal, quote_table};
use crate::schema_diff::Alter;

pub(crate) static ALTER: Alter = Alter {
    transactional: true,
    rebuilds: false,
    around_rebuild: None,
    index_build: Some(
        "blocks writes to the table while the index builds; for a big table, build it with \
         CREATE INDEX CONCURRENTLY, outside a transaction",
    ),
    header: &["One transaction: if a statement fails, nothing changes."],
    create_table,
    add_column,
    alter_column,
    drop_primary_key,
    drop_unique: drop_constraint,
    drop_foreign_key: drop_constraint,
    drop_check: drop_constraint,
    create_index,
    drop_index,
    table_comment,
    drop_definition,
    replaces_routines: true,
};

fn create_table(d: &Dialect, s: &TableSchema, _: Option<&str>) -> Result<Vec<String>, DbError> {
    ddl::create_table(d, s)
}

fn add_column(d: &Dialect, s: &TableSchema, c: &Column) -> Vec<String> {
    let table = quote_table(d, &s.table);
    let mut out = vec![format!(
        "ALTER TABLE {table} ADD COLUMN {}",
        ddl::column(d, s, c)
    )];
    if let Some(comment) = &c.comment {
        out.push(column_comment(d, &s.table, &c.name, Some(comment)));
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

fn alter_column(d: &Dialect, s: &TableSchema, from: &Column, to: &Column) -> Vec<String> {
    let table = quote_table(d, &s.table);
    let col = quote_ident(d, &to.name);
    let alter = |what: String| format!("ALTER TABLE {table} ALTER COLUMN {col} {what}");
    // A generated column's expression can't be changed in place; it holds
    // no data of its own, so it is made again.
    if from.generated != to.generated || (to.generated && from.default != to.default) {
        let mut out = vec![format!("ALTER TABLE {table} DROP COLUMN {col}")];
        out.extend(add_column(d, s, to));
        return out;
    }
    let mut out = Vec::new();
    if from.identity.is_some() && from.identity != to.identity {
        out.push(alter("DROP IDENTITY".into()));
    }
    if from.ty.engine_name != to.ty.engine_name {
        out.push(alter(format!(
            "TYPE {ty} USING {col}::{ty}",
            ty = to.ty.engine_name
        )));
    }
    if from.default != to.default && to.identity.is_none() {
        out.push(alter(match &to.default {
            Some(e) => format!("SET DEFAULT {e}"),
            None => "DROP DEFAULT".into(),
        }));
    }
    if let Some(i) = to.identity.filter(|_| from.identity != to.identity) {
        if from.default.is_some() {
            out.push(alter("DROP DEFAULT".into()));
        }
        out.push(alter(format!(
            "ADD GENERATED {} AS IDENTITY",
            match i {
                Identity::Always => "ALWAYS",
                Identity::ByDefault => "BY DEFAULT",
            }
        )));
    }
    if from.nullable != to.nullable {
        out.push(alter(
            if to.nullable {
                "DROP NOT NULL"
            } else {
                "SET NOT NULL"
            }
            .into(),
        ));
    }
    if from.comment != to.comment {
        out.push(column_comment(d, &s.table, &to.name, to.comment.as_deref()));
    }
    out
}

fn drop_primary_key(d: &Dialect, t: &TableRef, name: Option<&str>) -> String {
    drop_constraint(d, t, name.unwrap_or(&format!("{}_pkey", t.name)))
}

fn drop_constraint(d: &Dialect, t: &TableRef, name: &str) -> String {
    format!(
        "ALTER TABLE {} DROP CONSTRAINT {}",
        quote_table(d, t),
        quote_ident(d, name)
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

/// A function's name carries its arguments (`total(integer)`): the name
/// part is quoted, the arguments kept as the server wrote them.
fn drop_definition(d: &Dialect, def: &Definition, schema: Option<&str>) -> String {
    let named = |name: &str| {
        quote_table(
            d,
            &TableRef {
                database: None,
                schema: schema.map(str::to_string),
                name: name.to_string(),
            },
        )
    };
    let routine = || match def.name.split_once('(') {
        Some((name, args)) => format!("{}({args}", named(name)),
        None => named(&def.name),
    };
    match def.kind {
        ObjectKind::View | ObjectKind::Table => format!("DROP VIEW {}", named(&def.name)),
        ObjectKind::MaterializedView => format!("DROP MATERIALIZED VIEW {}", named(&def.name)),
        ObjectKind::Function => format!("DROP FUNCTION {}", routine()),
        ObjectKind::Procedure => format!("DROP PROCEDURE {}", routine()),
        ObjectKind::Trigger => format!(
            "DROP TRIGGER {} ON {}",
            quote_ident(d, &def.name),
            named(def.table.as_deref().unwrap_or_default())
        ),
    }
}
