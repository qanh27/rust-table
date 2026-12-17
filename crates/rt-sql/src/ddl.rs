//! Generated DDL. [`create_table`] writes a Postgres table from the schema
//! model: the DDL view, export's "include CREATE TABLE" and the v0.2
//! structure editor all use it. MySQL and SQLite show the server's own DDL
//! (`SHOW CREATE TABLE`, `sqlite_master.sql`) instead.
//!
//! What the model doesn't hold isn't written: partitioning, storage
//! parameters, identity sequence options, tablespaces, owners and grants. Nor are
//! triggers, which the model lists but whose functions it doesn't hold, nor
//! a key or foreign key's DEFERRABLE, a unique key's `NULLS NOT DISTINCT`
//! and INCLUDE columns (EXCLUDE constraints are written,
//! as the server prints them).

use rt_core::{Column, DbError, Identity, TableKind, TableRef, TableSchema};

use crate::dialect::Dialect;
use crate::quote::{pg_printed_ident, pg_printed_literal, quote_ident, quote_literal, quote_table};

/// The DDL tab's text: the server's own `CREATE` (`CatalogData::Ddl`), or
/// for a Postgres table [`create_table`]'s statements, each ending in `;`
/// with a blank line between.
pub fn text(d: &Dialect, s: &TableSchema, server: Option<String>) -> Result<String, DbError> {
    match server {
        Some(text) => Ok(text),
        None => Ok(create_table(d, s)?
            .iter()
            .map(|st| format!("{st};"))
            .collect::<Vec<_>>()
            .join("\n\n")),
    }
}

/// The statements that create `s`, in order: `CREATE TABLE` with its keys,
/// checks and foreign keys inline, then `CREATE INDEX` for each other index,
/// then `COMMENT ON` for the table and its columns. A column whose default is
/// its own sequence (`nextval('<table>_<column>_seq'::regclass)`) is written
/// as `serial`/`bigserial`/`smallserial`, which creates that sequence.
pub fn create_table(d: &Dialect, s: &TableSchema) -> Result<Vec<String>, DbError> {
    if s.kind != TableKind::Table {
        return Err(DbError::other(format!(
            "{} is not a table; DDL is generated for tables only",
            s.table.name
        )));
    }
    let table = qualified(d, &s.table);
    let mut body: Vec<String> = s.columns.iter().map(|c| column(d, s, c)).collect();
    let list = |cols: &[String]| {
        cols.iter()
            .map(|c| quote_ident(d, c))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(pk) = &s.primary_key {
        body.push(format!(
            "{}PRIMARY KEY ({})",
            constraint(d, s.primary_key_name.as_deref()),
            list(pk)
        ));
    }
    for u in &s.unique_keys {
        body.push(format!(
            "{}UNIQUE ({})",
            constraint(d, u.name.as_deref()),
            list(&u.columns)
        ));
    }
    for c in &s.checks {
        body.push(format!(
            "{}CHECK ({})",
            constraint(d, c.name.as_deref()),
            c.expression
        ));
    }
    for x in &s.exclusions {
        body.push(format!(
            "{}{}",
            constraint(d, x.name.as_deref()),
            x.expression
        ));
    }
    for fk in &s.foreign_keys {
        let mut clause = format!(
            "{}FOREIGN KEY ({}) REFERENCES {} ({})",
            constraint(d, fk.name.as_deref()),
            list(&fk.columns),
            qualified(d, &fk.references),
            list(&fk.referenced_columns)
        );
        if let Some(a) = &fk.on_update {
            clause.push_str(&format!(" ON UPDATE {a}"));
        }
        if let Some(a) = &fk.on_delete {
            clause.push_str(&format!(" ON DELETE {a}"));
        }
        body.push(clause);
    }
    let mut out = vec![format!(
        "CREATE TABLE {table} (\n    {}\n)",
        body.join(",\n    ")
    )];
    for i in &s.indexes {
        out.push(create_index(d, &table, i));
    }
    if let Some(c) = &s.comment {
        out.push(format!(
            "COMMENT ON TABLE {table} IS {}",
            quote_literal(d, c)
        ));
    }
    for col in &s.columns {
        if let Some(c) = &col.comment {
            out.push(format!(
                "COMMENT ON COLUMN {table}.{} IS {}",
                quote_ident(d, &col.name),
                quote_literal(d, c)
            ));
        }
    }
    Ok(out)
}

/// A Postgres `CREATE INDEX` of `i` on `table` (quoted).
pub(crate) fn create_index(d: &Dialect, table: &str, i: &rt_core::Index) -> String {
    let mut stmt = format!(
        "CREATE {}INDEX {} ON {table}",
        if i.unique { "UNIQUE " } else { "" },
        quote_ident(d, &i.name)
    );
    if let Some(m) = &i.method {
        stmt.push_str(&format!(" USING {m}"));
    }
    // Each entry is already SQL: a quoted column or an expression, with any order.
    stmt.push_str(&format!(" ({})", i.columns.join(", ")));
    if let Some(p) = &i.predicate {
        stmt.push_str(&format!(" WHERE {p}"));
    }
    stmt
}

/// Empties table `t`: the dialect's TRUNCATE, or SQLite's
/// `DELETE FROM`.
pub fn truncate(d: &Dialect, t: &TableRef) -> String {
    format!("{} {}", d.truncate, quote_table(d, t))
}

/// Drops `t`, a `kind`.
pub fn drop(d: &Dialect, t: &TableRef, kind: TableKind) -> String {
    let what = match kind {
        TableKind::Table => "TABLE",
        TableKind::View => "VIEW",
        TableKind::MaterializedView => "MATERIALIZED VIEW",
    };
    format!("DROP {what} {}", quote_table(d, t))
}

/// `t` as [`quote_table`] writes it, without its database: a dump names
/// the schema, so it loads into whichever database it is run in.
fn qualified(d: &Dialect, t: &TableRef) -> String {
    quote_table(
        d,
        &TableRef {
            database: None,
            ..t.clone()
        },
    )
}

/// After rows that carry their own ids are loaded into the table
/// [`create_table`] wrote, each serial or identity column's sequence is
/// moved past them, or the next row without an id would take an id already
/// used (Postgres; `pg_dump` does the same). The column's
/// largest value; an empty table changes nothing.
pub fn sequence_resets(d: &Dialect, s: &TableSchema) -> Vec<String> {
    let table = qualified(d, &s.table);
    s.columns
        .iter()
        .filter(|c| c.identity.is_some() || serial_type(s, c).is_some())
        .map(|c| {
            let column = quote_ident(d, &c.name);
            format!(
                "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence({}, {}), max({column})) \
                 FROM {table} HAVING max({column}) IS NOT NULL",
                quote_literal(d, &table),
                quote_literal(d, &c.name),
            )
        })
        .collect()
}

fn constraint(d: &Dialect, name: Option<&str>) -> String {
    name.map(|n| format!("CONSTRAINT {} ", quote_ident(d, n)))
        .unwrap_or_default()
}

pub(crate) fn column(d: &Dialect, s: &TableSchema, c: &Column) -> String {
    let serial = serial_type(s, c);
    let mut out = format!(
        "{} {}",
        quote_ident(d, &c.name),
        serial.unwrap_or(&c.ty.engine_name)
    );
    match (c.identity, c.generated, &c.default) {
        (Some(Identity::Always), ..) => out.push_str(" GENERATED ALWAYS AS IDENTITY"),
        (Some(Identity::ByDefault), ..) => out.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
        (None, true, Some(expr)) => out.push_str(&format!(" GENERATED ALWAYS AS ({expr}) STORED")),
        (None, false, Some(_)) if serial.is_some() => {}
        (None, false, Some(expr)) => out.push_str(&format!(" DEFAULT {expr}")),
        _ => {}
    }
    if !c.nullable {
        out.push_str(" NOT NULL");
    }
    out
}

/// `serial` and friends for an integer column whose default is the sequence
/// Postgres would create for it, as `pg_get_expr` prints it.
fn serial_type(s: &TableSchema, c: &Column) -> Option<&'static str> {
    let ty = match c.ty.engine_name.as_str() {
        "integer" => "serial",
        "bigint" => "bigserial",
        "smallint" => "smallserial",
        _ => return None,
    };
    let name = pg_printed_ident(&format!("{}_{}_seq", s.table.name, c.name));
    let names = match &s.table.schema {
        Some(schema) if schema != "public" => {
            vec![format!("{}.{name}", pg_printed_ident(schema)), name]
        }
        _ => vec![name],
    };
    let default = c.default.as_deref()?;
    names
        .iter()
        .any(|n| default == format!("nextval({}::regclass)", pg_printed_literal(n)))
        .then_some(ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::{
        Check, ColumnType, ForeignKey, Index, Product, ServerInfo, TypeCategory, UniqueKey, Version,
    };

    /// Truncate and drop as each engine writes them.
    #[test]
    fn truncate_and_drop() {
        let t = TableRef {
            database: None,
            schema: Some("public".into()),
            name: "order".into(),
        };
        let other = TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "order".into(),
        };
        let at = |product, major| {
            Dialect::for_server(&ServerInfo {
                product,
                version: Version::new(major, 0, 0),
            })
            .unwrap()
        };
        let (pg, my, lite) = (pg(), at(Product::MySql, 8), at(Product::Sqlite, 3));
        assert_eq!(truncate(&pg, &t), r#"TRUNCATE TABLE "public"."order""#);
        assert_eq!(truncate(&my, &other), "TRUNCATE TABLE `shop`.`order`");
        assert_eq!(truncate(&lite, &other), r#"DELETE FROM "shop"."order""#);
        assert_eq!(
            drop(&pg, &t, TableKind::Table),
            r#"DROP TABLE "public"."order""#
        );
        assert_eq!(
            drop(&my, &other, TableKind::View),
            "DROP VIEW `shop`.`order`"
        );
        assert_eq!(
            drop(&pg, &t, TableKind::MaterializedView),
            r#"DROP MATERIALIZED VIEW "public"."order""#
        );
    }

    fn pg() -> Dialect {
        Dialect::for_server(&ServerInfo {
            product: Product::Postgres,
            version: Version::new(17, 0, 0),
        })
        .unwrap()
    }

    fn col(name: &str, ty: &str, nullable: bool) -> Column {
        Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: ty.into(),
                category: TypeCategory::Other,
            },
            nullable,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        }
    }

    #[test]
    fn a_table_with_everything() {
        let mut id = col("id", "integer", false);
        id.default = Some("nextval('\"order item_id_seq\"'::regclass)".into());
        let mut total = col("total", "numeric", true);
        total.generated = true;
        total.default = Some("price * qty::numeric".into());
        let mut note = col("note", "text", true);
        note.default = Some("'it''s'::text".into());
        note.comment = Some("Free text; it's optional".into());
        let s = TableSchema {
            table: TableRef::in_schema("sales", "order item"),
            kind: TableKind::Table,
            columns: vec![id, col("code", "character varying(10)", false), total, note],
            primary_key: Some(vec!["id".into()]),
            primary_key_name: None,
            unique_keys: vec![UniqueKey {
                name: Some("order_code".into()),
                columns: vec!["code".into()],
            }],
            indexes: vec![Index {
                name: "order lower(code)".into(),
                columns: vec!["lower((code)::text)".into(), "id DESC".into()],
                key: None,
                unique: false,
                method: Some("btree".into()),
                predicate: Some("note IS NOT NULL".into()),
            }],
            foreign_keys: vec![ForeignKey {
                name: Some("order_code_fk".into()),
                columns: vec!["code".into()],
                references: TableRef::in_schema("public", "codes"),
                referenced_columns: vec!["code".into()],
                on_update: None,
                on_delete: Some("CASCADE".into()),
            }],
            checks: vec![Check {
                name: Some("code_shape".into()),
                expression: "length((code)::text) > 2".into(),
            }],
            exclusions: vec![],
            comment: Some("Lines".into()),
            triggers: vec![],
        };
        let ddl = create_table(&pg(), &s).unwrap_or_default();
        assert_eq!(
            ddl,
            [
                "CREATE TABLE \"sales\".\"order item\" (\n    \
                 \"id\" serial NOT NULL,\n    \
                 \"code\" character varying(10) NOT NULL,\n    \
                 \"total\" numeric GENERATED ALWAYS AS (price * qty::numeric) STORED,\n    \
                 \"note\" text DEFAULT 'it''s'::text,\n    \
                 PRIMARY KEY (\"id\"),\n    \
                 CONSTRAINT \"order_code\" UNIQUE (\"code\"),\n    \
                 CONSTRAINT \"code_shape\" CHECK (length((code)::text) > 2),\n    \
                 CONSTRAINT \"order_code_fk\" FOREIGN KEY (\"code\") REFERENCES \"public\".\"codes\" (\"code\") ON DELETE CASCADE\n)",
                "CREATE INDEX \"order lower(code)\" ON \"sales\".\"order item\" USING btree \
                 (lower((code)::text), id DESC) WHERE note IS NOT NULL",
                "COMMENT ON TABLE \"sales\".\"order item\" IS 'Lines'",
                "COMMENT ON COLUMN \"sales\".\"order item\".\"note\" IS 'Free text; it''s optional'",
            ]
        );
    }

    #[test]
    fn identity_kinds_and_foreign_sequences() {
        let mut always = col("a", "bigint", false);
        always.identity = Some(Identity::Always);
        let mut by_default = col("b", "integer", false);
        by_default.identity = Some(Identity::ByDefault);
        // Another table's sequence stays a default.
        let mut shared = col("c", "integer", false);
        shared.default = Some("nextval('other_seq'::regclass)".into());
        let s = TableSchema {
            table: TableRef::new("t"),
            kind: TableKind::Table,
            columns: vec![always, by_default, shared],
            primary_key: None,
            primary_key_name: None,
            unique_keys: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            checks: vec![],
            exclusions: vec![],
            comment: None,
            triggers: vec![],
        };
        let ddl = create_table(&pg(), &s).unwrap_or_default();
        assert_eq!(
            ddl,
            ["CREATE TABLE \"t\" (\n    \
              \"a\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL,\n    \
              \"b\" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n    \
              \"c\" integer DEFAULT nextval('other_seq'::regclass) NOT NULL\n)"]
        );
        assert_eq!(
            text(&pg(), &s, None).ok().as_deref(),
            Some(format!("{};", ddl[0]).as_str())
        );
        assert_eq!(
            text(&pg(), &s, Some("CREATE VIEW v AS SELECT 1;".into()))
                .ok()
                .as_deref(),
            Some("CREATE VIEW v AS SELECT 1;")
        );
        // The two identity columns' sequences move past the rows loaded;
        // another table's sequence is left alone.
        assert_eq!(
            sequence_resets(&pg(), &s),
            [
                "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence('\"t\"', 'a'), max(\"a\")) \
                 FROM \"t\" HAVING max(\"a\") IS NOT NULL",
                "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence('\"t\"', 'b'), max(\"b\")) \
                 FROM \"t\" HAVING max(\"b\") IS NOT NULL",
            ]
        );
        let view = TableSchema {
            kind: TableKind::View,
            ..s
        };
        assert!(create_table(&pg(), &view).is_err());
    }
}
