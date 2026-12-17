//! Postgres catalog: `pg_catalog` tables, with the server's own printers
//! (`format_type`, `pg_get_expr`, `pg_get_indexdef`) for type names and
//! expressions. Schema and table names are bound parameters (`$n::text`).
//! Every column is a type the driver prints from the binary protocol
//! (name, text, "char", bool, int2/4/8, oid).
//!
//! A session sees one database's catalog: [`objects`] lists the session's
//! current database, so the service runs it on a session switched there.

use rt_core::{
    Check, ColumnType, DbError, DbObject, Definition, EnumType, IdColumn, Identity, Index,
    ObjectKind, ObjectRef, Relations, ResolvedOrigin, SchemaModel, TableKeys, TableKind, TableRef,
    TableSchema, Trigger, TypeCategory, Value, ViewSource,
};

use super::type_category;
use crate::catalog::{
    Catalog, Keys, Origins, Sql, by_table, index_prefixes, int, no_such_table, opt_text,
    parse_keys, per_table, text, unexpected,
};
use crate::dialect::Dialect;
use crate::quote::pg_printed_ident;

pub(crate) static CATALOG: Catalog = Catalog {
    databases,
    objects,
    parse_objects,
    table_schema,
    parse_table_schema,
    ddl,
    parse_ddl,
    origins: Some(Origins {
        query: origins,
        parse: parse_origins,
    }),
    relations,
    parse_relations,
    definition,
    parse_definition,
    id_columns,
    parse_id_columns,
    schema,
    parse_schema,
    users: Some(&super::users::USERS),
};

/// Schemas the user doesn't browse: the system catalogs, TOAST and
/// temporary schemas.
const USER_SCHEMAS: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
     AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp\\_%'";

/// The table named by `$1` (schema) and `$2` (name), as `c` in namespace `n`.
const TABLE: &str = "JOIN pg_class c ON c.oid = {} \
     JOIN pg_namespace n ON n.oid = c.relnamespace";
const NAMED: &str = "n.nspname = $1::text AND c.relname = $2::text";

/// The columns of the tables `oids` (what a result column's
/// `PgAttribute` origin names). The OIDs are bound, as one array.
pub fn origins(oids: &[u32]) -> Sql {
    let list: Vec<String> = oids.iter().map(u32::to_string).collect();
    Sql::new(
        "SELECT c.oid, a.attnum, n.nspname, c.relname, a.attname \
         FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE a.attrelid = ANY($1::text::oid[]) AND a.attnum > 0 AND NOT a.attisdropped",
        vec![Value::text(&format!("{{{}}}", list.join(",")))],
    )
}

pub fn parse_origins(rows: &[Vec<Value>]) -> Result<Vec<ResolvedOrigin>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(ResolvedOrigin {
                table_oid: u32::try_from(int(r, 0, "table oid")?)
                    .map_err(|_| unexpected("table oid"))?,
                attnum: i16::try_from(int(r, 1, "attnum")?).map_err(|_| unexpected("attnum"))?,
                table: TableRef::in_schema(text(r, 2, "schema")?, text(r, 3, "table")?),
                column: text(r, 4, "column")?.to_string(),
            })
        })
        .collect()
}

/// Databases a client can connect to, by name.
pub fn databases() -> Sql {
    Sql::new(
        "SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname",
        vec![],
    )
}

/// Tables (partitioned and foreign ones too), views, materialized views,
/// functions, procedures and triggers of the current database, without
/// extensions' routines. `reltuples` is -1 for a table never analyzed
/// (PG 14+): no estimate then.
pub fn objects(_: &Dialect, _database: &str) -> Sql {
    Sql::new(
        format!(
            "SELECT * FROM (\
             SELECT n.nspname, c.relname, \
               CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'matview' ELSE 'table' END, \
               NULL::name, \
               CASE WHEN c.relkind IN ('r', 'm') AND c.reltuples >= 0 THEN c.reltuples::int8 END \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm') AND {USER_SCHEMAS} \
             UNION ALL \
             SELECT n.nspname, p.proname, \
               CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END, NULL, NULL \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE p.prokind IN ('f', 'p') AND {USER_SCHEMAS} \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass \
                 AND d.objid = p.oid AND d.deptype = 'e') \
             UNION ALL \
             SELECT n.nspname, t.tgname, 'trigger', c.relname, NULL \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
               JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE NOT t.tgisinternal AND {USER_SCHEMAS} \
             ) AS o(schema, name, kind, tbl, estimate) \
             ORDER BY schema, array_position(ARRAY['table', 'view', 'matview', 'function', \
               'procedure', 'trigger'], kind), name"
        ),
        vec![],
    )
}

pub fn parse_objects(rows: &[Vec<Value>]) -> Result<Vec<DbObject>, DbError> {
    rows.iter()
        .map(|r| {
            let kind = match text(r, 2, "object kind")? {
                "table" => ObjectKind::Table,
                "view" => ObjectKind::View,
                "matview" => ObjectKind::MaterializedView,
                "function" => ObjectKind::Function,
                "procedure" => ObjectKind::Procedure,
                "trigger" => ObjectKind::Trigger,
                _ => return Err(unexpected("object kind")),
            };
            Ok(DbObject {
                schema: Some(text(r, 0, "object schema")?.to_string()),
                name: text(r, 1, "object name")?.to_string(),
                kind,
                table: opt_text(r, 3, "trigger table")?.map(str::to_string),
                estimated_rows: match opt_text(r, 4, "estimated rows")? {
                    Some(n) => Some(n.parse().map_err(|_| unexpected("estimated rows"))?),
                    None => None,
                },
            })
        })
        .collect()
}

/// The queries for one table's structure, in the order
/// [`parse_table_schema`] takes their rows: the relation, columns, key and
/// foreign-key constraints (a row per column), checks, other indexes (a row
/// per key column), triggers. A table without a schema is looked for in
/// `public`.
pub fn table_schema(_: &Dialect, table: &TableRef) -> Vec<Sql> {
    let params = vec![
        Value::text(table.schema.as_deref().unwrap_or("public")),
        Value::text(&table.name),
    ];
    table_queries(NAMED, "", params)
}

/// Tables of schema `$1` that aren't partitions.
const IN_SCHEMA: &str = "n.nspname = $1::text AND c.relkind IN ('r', 'p') AND NOT c.relispartition";

/// [`table_schema`]'s statements for the tables `scope` picks (a condition
/// on `c` and `n`); `lead` is put first in each select list and each order,
/// to tell many tables' rows apart.
fn table_queries(scope: &str, lead: &str, params: Vec<Value>) -> Vec<Sql> {
    let on = |rel: &str| TABLE.replace("{}", rel);
    let order = |rest: &str| format!("ORDER BY {lead}{rest}");
    vec![
        Sql::new(
            format!(
                "SELECT {lead}c.relkind, obj_description(c.oid, 'pg_class') \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {scope}"
            ),
            params.clone(),
        ),
        // attidentity: 'a' always, 'd' by default, '' none; attgenerated: 's' stored.
        Sql::new(
            format!(
                "SELECT {lead}a.attname, format_type(a.atttypid, a.atttypmod), t.typtype, a.attnotnull, \
                   pg_get_expr(d.adbin, d.adrelid, true), a.attidentity, a.attgenerated, \
                   col_description(c.oid, a.attnum) \
                 FROM pg_attribute a {} \
                 JOIN pg_type t ON t.oid = a.atttypid \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE {scope} AND a.attnum > 0 AND NOT a.attisdropped \
                 {}",
                on("a.attrelid"),
                order("a.attnum")
            ),
            params.clone(),
        ),
        // A row per constrained column; `fa` is a foreign key's referenced column.
        Sql::new(
            format!(
                "SELECT {lead}con.conname, con.contype, k.ord, a.attname, fn.nspname, fc.relname, \
                   fa.attname, con.confupdtype, con.confdeltype \
                 FROM pg_constraint con {} \
                 CROSS JOIN LATERAL unnest(con.conkey, COALESCE(con.confkey, con.conkey)) \
                   WITH ORDINALITY AS k(attnum, fattnum, ord) \
                 JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
                 LEFT JOIN pg_class fc ON fc.oid = con.confrelid \
                 LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace \
                 LEFT JOIN pg_attribute fa ON fa.attrelid = con.confrelid AND fa.attnum = k.fattnum \
                 WHERE {scope} AND con.contype IN ('p', 'u', 'f') \
                 {}",
                on("con.conrelid"),
                order("con.contype, con.conname, k.ord")
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT {lead}con.conname, CASE con.contype WHEN 'c' \
                   THEN pg_get_expr(con.conbin, con.conrelid, true) \
                   ELSE pg_get_constraintdef(con.oid, true) END, con.contype \
                 FROM pg_constraint con {} \
                 WHERE {scope} AND con.contype IN ('c', 'x') {}",
                on("con.conrelid"),
                order("con.conname")
            ),
            params.clone(),
        ),
        // Indexes that don't back a primary key, unique or exclusion constraint.
        // `indoption` bit 1 is DESC, bit 2 NULLS FIRST; the defaults (ASC
        // NULLS LAST, DESC NULLS FIRST) are left out, as `\d` does.
        Sql::new(
            format!(
                "SELECT {lead}i.relname, x.indisunique, am.amname, pg_get_expr(x.indpred, x.indrelid, true), \
                   k.ord, pg_get_indexdef(x.indexrelid, k.ord, true) || \
                   CASE x.indoption[k.ord - 1] & 3 WHEN 1 THEN ' DESC NULLS LAST' \
                     WHEN 2 THEN ' NULLS FIRST' WHEN 3 THEN ' DESC' ELSE '' END, \
                   (SELECT a.attname FROM pg_attribute a WHERE a.attrelid = x.indrelid \
                     AND a.attnum = x.indkey[k.ord - 1] AND x.indkey[k.ord - 1] <> 0) \
                 FROM pg_index x {} \
                 JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_am am ON am.oid = i.relam \
                 CROSS JOIN LATERAL generate_series(1, x.indnkeyatts::int) AS k(ord) \
                 WHERE {scope} AND x.indisvalid AND NOT EXISTS (SELECT 1 FROM pg_constraint con \
                   WHERE con.conindid = x.indexrelid AND con.contype IN ('p', 'u', 'x')) \
                 {}",
                on("x.indrelid"),
                order("i.relname, k.ord")
            ),
            params.clone(),
        ),
        // tgtype bits: 2 BEFORE, 64 INSTEAD OF (else AFTER); 4 INSERT,
        // 8 DELETE, 16 UPDATE, 32 TRUNCATE.
        Sql::new(
            format!(
                "SELECT {lead}t.tgname, t.tgtype FROM pg_trigger t {} \
                 WHERE {scope} AND NOT t.tgisinternal {}",
                on("t.tgrelid"),
                order("t.tgname")
            ),
            params.clone(),
        ),
        // Enum columns' labels, in the type's order.
        Sql::new(
            format!(
                "SELECT {lead}a.attname, e.enumlabel FROM pg_attribute a {} \
                 JOIN pg_enum e ON e.enumtypid = a.atttypid \
                 WHERE {scope} AND a.attnum > 0 AND NOT a.attisdropped \
                 {}",
                on("a.attrelid"),
                order("a.attnum, e.enumsortorder")
            ),
            params,
        ),
    ]
}

/// `CatalogRequest::Schema`: [`table_queries`] for every table of the
/// schema (`public` when none is named), then the views, functions and
/// procedures (not an extension's), triggers and enum types, each as its
/// `CREATE`.
pub fn schema(_: &Dialect, _database: &str, schema: Option<&str>) -> Vec<Sql> {
    let params = || vec![Value::text(schema.unwrap_or("public"))];
    let not_extension = |class: &str, oid: &str| {
        format!(
            "NOT EXISTS (SELECT 1 FROM pg_depend dep WHERE dep.classid = '{class}'::regclass \
               AND dep.objid = {oid} AND dep.deptype = 'e')"
        )
    };
    let mut out = table_queries(IN_SCHEMA, "n.nspname, c.relname, ", params());
    out.extend([
        Sql::new(
            format!(
                "SELECT c.relname, c.relkind, pg_get_viewdef(c.oid, true) \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1::text AND c.relkind IN ('v', 'm') AND {} \
                 ORDER BY c.relname",
                not_extension("pg_class", "c.oid")
            ),
            params(),
        ),
        Sql::new(
            format!(
                "SELECT p.proname || '(' || pg_get_function_identity_arguments(p.oid) || ')', \
                   p.prokind, pg_get_functiondef(p.oid) \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1::text AND p.prokind IN ('f', 'p') AND {} \
                 ORDER BY 1",
                not_extension("pg_proc", "p.oid")
            ),
            params(),
        ),
        Sql::new(
            "SELECT t.tgname, c.relname, pg_get_triggerdef(t.oid, true) \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1::text AND NOT t.tgisinternal ORDER BY c.relname, t.tgname",
            params(),
        ),
        Sql::new(
            format!(
                "SELECT t.typname, e.enumlabel FROM pg_type t \
                 JOIN pg_namespace n ON n.oid = t.typnamespace \
                 JOIN pg_enum e ON e.enumtypid = t.oid \
                 WHERE n.nspname = $1::text AND {} \
                 ORDER BY t.typname, e.enumsortorder",
                not_extension("pg_type", "t.oid")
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
    let (tables, rest) = results.split_at(results.len().min(7));
    let [view_rows, routine_rows, trigger_rows, enum_rows] = rest else {
        return Err(unexpected("schema result count"));
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef::in_schema(
            text(r, 0, "schema")?,
            text(r, 1, "table")?,
        ))
    };
    let mut model = SchemaModel {
        database: database.to_string(),
        schema: Some(schema.unwrap_or("public").to_string()),
        ..SchemaModel::default()
    };
    for (table, results) in per_table(tables, 2, named)? {
        model.tables.push(parse_table_schema(d, &table, &results)?);
    }
    let schema = model.schema.clone().unwrap_or_default();
    let qualified =
        |name: &str| format!("{}.{}", pg_printed_ident(&schema), pg_printed_ident(name));
    for r in view_rows {
        let name = text(r, 0, "view name")?;
        let (kind, create) = match text(r, 1, "view kind")? {
            "m" => (ObjectKind::MaterializedView, "CREATE MATERIALIZED VIEW"),
            _ => (ObjectKind::View, "CREATE VIEW"),
        };
        model.definitions.push(Definition {
            kind,
            name: name.to_string(),
            table: None,
            sql: opt_text(r, 2, "view definition")?.map(|body| {
                format!(
                    "{create} {} AS\n{}",
                    qualified(name),
                    body.trim_end_matches(';').trim_end()
                )
            }),
        });
    }
    for r in routine_rows {
        model.definitions.push(Definition {
            kind: match text(r, 1, "routine kind")? {
                "p" => ObjectKind::Procedure,
                _ => ObjectKind::Function,
            },
            name: text(r, 0, "routine name")?.to_string(),
            table: None,
            sql: opt_text(r, 2, "routine definition")?.map(|s| s.trim_end().to_string()),
        });
    }
    for r in trigger_rows {
        model.definitions.push(Definition {
            kind: ObjectKind::Trigger,
            name: text(r, 0, "trigger name")?.to_string(),
            table: Some(text(r, 1, "trigger table")?.to_string()),
            sql: opt_text(r, 2, "trigger definition")?.map(str::to_string),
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

/// A view's or materialized view's definition, written as its `CREATE`
/// with the server's own quoting; NULL for a table (`ddl::create_table`
/// writes that).
pub fn ddl(_: &Dialect, table: &TableRef) -> Sql {
    Sql::new(
        format!(
            "SELECT CASE c.relkind WHEN 'v' THEN 'CREATE VIEW ' \
               WHEN 'm' THEN 'CREATE MATERIALIZED VIEW ' END \
               || quote_ident(n.nspname) || '.' || quote_ident(c.relname) || E' AS\\n' \
               || pg_get_viewdef(c.oid, true) \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {NAMED}"
        ),
        vec![
            Value::text(table.schema.as_deref().unwrap_or("public")),
            Value::text(&table.name),
        ],
    )
}

pub fn parse_ddl(rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    let Some(r) = rows.first() else {
        return Err(unexpected("no such table"));
    };
    Ok(opt_text(r, 0, "view definition")?.map(str::to_string))
}

/// `results` holds the rows of each [`table_schema`] query, in order.
pub fn parse_table_schema(
    _: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    let [
        rel_rows,
        column_rows,
        key_rows,
        check_rows,
        index_rows,
        trigger_rows,
        enum_rows,
    ] = results
    else {
        return Err(unexpected("table schema result count"));
    };
    let Some(rel) = rel_rows.first() else {
        return Err(no_such_table(table));
    };
    let kind = match text(rel, 0, "relation kind")? {
        "r" | "p" | "f" => TableKind::Table,
        "v" => TableKind::View,
        "m" => TableKind::MaterializedView,
        _ => return Err(unexpected("relation kind")),
    };
    let table = TableRef {
        schema: Some(table.schema.clone().unwrap_or_else(|| "public".into())),
        ..table.clone()
    };

    let mut columns = Vec::with_capacity(column_rows.len());
    for r in column_rows {
        let engine_name = text(r, 1, "column type")?.to_string();
        let category = if text(r, 2, "type kind")? == "e" {
            TypeCategory::Enum
        } else {
            type_category(&engine_name)
        };
        columns.push(rt_core::Column {
            name: text(r, 0, "column name")?.to_string(),
            ty: ColumnType {
                engine_name,
                category,
            },
            nullable: text(r, 3, "column not null")? == "f",
            // A generated column's "default" is its expression.
            default: opt_text(r, 4, "column default")?.map(str::to_string),
            identity: match opt_text(r, 5, "column identity")? {
                Some("a") => Some(Identity::Always),
                Some("d") => Some(Identity::ByDefault),
                _ => None,
            },
            generated: opt_text(r, 6, "column generated")? == Some("s"),
            comment: opt_text(r, 7, "column comment")?.map(str::to_string),
            enum_labels: Vec::new(),
        });
    }
    for r in enum_rows {
        let name = text(r, 0, "enum column")?;
        let label = text(r, 1, "enum label")?;
        if let Some(c) = columns.iter_mut().find(|c| c.name == name) {
            c.enum_labels.push(label.to_string());
        }
    }

    let Keys {
        primary_key,
        primary_key_name,
        unique_keys,
        foreign_keys,
    } = parse_keys(
        key_rows,
        ["p", "u", "f"],
        |r| {
            Ok(TableRef {
                database: table.database.clone(),
                schema: Some(text(r, 4, "referenced schema")?.to_string()),
                name: text(r, 5, "referenced table")?.to_string(),
            })
        },
        action,
    )?;

    // Checks, then EXCLUDE constraints (these were
    // left out of the DDL).
    let (mut checks, mut exclusions) = (Vec::new(), Vec::new());
    for r in check_rows {
        let c = Check {
            name: Some(text(r, 0, "check name")?.to_string()),
            expression: text(r, 1, "check expression")?.to_string(),
        };
        match opt_text(r, 2, "constraint type")? {
            Some("x") => exclusions.push(c),
            _ => checks.push(c),
        }
    }

    let mut indexes = Vec::new();
    for group in index_rows.chunk_by(|a, b| a.first() == b.first()) {
        let first = &group[0];
        let mut columns = Vec::with_capacity(group.len());
        let mut key = Some(Vec::with_capacity(group.len()));
        for r in group {
            int(r, 4, "index position")?;
            columns.push(text(r, 5, "index column")?.to_string());
            match (opt_text(r, 6, "index column name")?, key.as_mut()) {
                (Some(name), Some(k)) => k.push(name.to_string()),
                _ => key = None,
            }
        }
        indexes.push(Index {
            name: text(first, 0, "index name")?.to_string(),
            columns,
            key,
            unique: text(first, 1, "index unique")? == "t",
            method: Some(text(first, 2, "index method")?.to_string()),
            predicate: opt_text(first, 3, "index predicate")?.map(str::to_string),
        });
    }

    Ok(TableSchema {
        table,
        kind,
        columns,
        primary_key,
        primary_key_name,
        unique_keys,
        indexes,
        foreign_keys,
        checks,
        exclusions,
        comment: opt_text(rel, 1, "table comment")?.map(str::to_string),
        triggers: trigger_rows
            .iter()
            .map(|r| {
                let ty = int(r, 1, "trigger type")?;
                let timing = match (ty & 2 != 0, ty & 64 != 0) {
                    (true, _) => "BEFORE",
                    (_, true) => "INSTEAD OF",
                    _ => "AFTER",
                };
                let events = [
                    (4, "INSERT"),
                    (16, "UPDATE"),
                    (8, "DELETE"),
                    (32, "TRUNCATE"),
                ]
                .iter()
                .filter(|(bit, _)| ty & bit != 0)
                .map(|(_, e)| (*e).to_string())
                .collect();
                Ok(Trigger {
                    name: text(r, 0, "trigger name")?.to_string(),
                    timing: timing.into(),
                    events,
                })
            })
            .collect::<Result<_, DbError>>()?,
    })
}

/// `pg_constraint.confupdtype` / `confdeltype`; NO ACTION is the default, `None`.
/// How the current database's tables connect, in the order
/// [`parse_relations`] takes their rows: key constraints (a row per column,
/// with the column's NOT NULL), indexes' columns (NULL for an expression
/// part), and the relations each view's rule depends on. The index columns
/// come from `unnest(indkey)`: subscripting `indkey` in the join is ~60×
/// slower at 5,000 tables.
pub fn relations(_: &Dialect, _database: &str) -> Vec<Sql> {
    vec![
        Sql::new(
            format!(
                "SELECT n.nspname, c.relname, con.conname, con.contype, k.ord, a.attname, \
                   fn.nspname, fc.relname, fa.attname, con.confupdtype, con.confdeltype, a.attnotnull \
                 FROM pg_constraint con JOIN pg_class c ON c.oid = con.conrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 CROSS JOIN LATERAL unnest(con.conkey, COALESCE(con.confkey, con.conkey)) \
                   WITH ORDINALITY AS k(attnum, fattnum, ord) \
                 JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
                 LEFT JOIN pg_class fc ON fc.oid = con.confrelid \
                 LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace \
                 LEFT JOIN pg_attribute fa ON fa.attrelid = con.confrelid AND fa.attnum = k.fattnum \
                 WHERE {USER_SCHEMAS} AND con.contype IN ('p', 'u', 'f') \
                 ORDER BY n.nspname, c.relname, con.contype, con.conname, k.ord"
            ),
            vec![],
        ),
        Sql::new(
            format!(
                "SELECT n.nspname, c.relname, i.relname, k.ord, a.attname \
                 FROM pg_index x JOIN pg_class c ON c.oid = x.indrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_class i ON i.oid = x.indexrelid \
                 CROSS JOIN LATERAL unnest(x.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) \
                 LEFT JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
                 WHERE {USER_SCHEMAS} AND x.indisvalid AND k.ord <= x.indnkeyatts \
                 ORDER BY n.nspname, c.relname, i.relname, k.ord"
            ),
            vec![],
        ),
        Sql::new(
            format!(
                "SELECT DISTINCT n.nspname, v.relname, tn.nspname, t.relname \
                 FROM pg_class v JOIN pg_namespace n ON n.oid = v.relnamespace \
                 JOIN pg_rewrite r ON r.ev_class = v.oid \
                 JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
                   AND d.refclassid = 'pg_class'::regclass \
                 JOIN pg_class t ON t.oid = d.refobjid AND t.oid <> v.oid \
                   AND t.relkind IN ('r', 'p', 'f', 'v', 'm') \
                 JOIN pg_namespace tn ON tn.oid = t.relnamespace \
                 WHERE v.relkind IN ('v', 'm') AND {USER_SCHEMAS} \
                 ORDER BY 1, 2, 3, 4"
            ),
            vec![],
        ),
    ]
}

pub fn parse_relations(
    _: &Dialect,
    _database: &str,
    results: &[Vec<Vec<Value>>],
) -> Result<Relations, DbError> {
    let [key_rows, index_rows, view_rows] = results else {
        return Err(unexpected("relations result count"));
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef::in_schema(
            text(r, 0, "schema")?,
            text(r, 1, "table")?,
        ))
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
            ["p", "u", "f"],
            |r| {
                Ok(TableRef::in_schema(
                    text(r, 4, "referenced schema")?,
                    text(r, 5, "referenced table")?,
                ))
            },
            action,
        )?;
        let mut nullable = Vec::new();
        for r in &rows {
            let column = text(r, 3, "key column")?;
            if text(r, 9, "key column not null")? == "f" && !nullable.iter().any(|c| c == column) {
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
    index_prefixes(&mut tables, index_rows, 2, named)?;
    let mut views = Vec::new();
    for (view, rows) in by_table(view_rows, 2, named)? {
        views.push(ViewSource {
            view,
            tables: rows.iter().map(|r| named(r)).collect::<Result<_, _>>()?,
        });
    }
    Ok(Relations { tables, views })
}

/// One object's text: a view's `CREATE`, a trigger's, or each function or
/// procedure of the name (overloads), a blank line between.
pub fn definition(d: &Dialect, o: &ObjectRef) -> Result<Sql, DbError> {
    let schema = Value::text(o.schema.as_deref().unwrap_or("public"));
    Ok(match o.kind {
        ObjectKind::View | ObjectKind::MaterializedView => ddl(
            d,
            &TableRef {
                database: None,
                schema: o.schema.clone(),
                name: o.name.clone(),
            },
        ),
        ObjectKind::Trigger => Sql::new(
            "SELECT pg_get_triggerdef(t.oid, true) || ';' FROM pg_trigger t \
             JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1::text AND t.tgname = $2::text \
               AND ($3::text IS NULL OR c.relname = $3::text) \
             ORDER BY c.relname LIMIT 1",
            vec![
                schema,
                Value::text(&o.name),
                o.table.as_deref().map_or(Value::Null, Value::text),
            ],
        ),
        ObjectKind::Function | ObjectKind::Procedure => Sql::new(
            "SELECT string_agg(pg_get_functiondef(p.oid), E'\\n' ORDER BY p.oid) \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = $1::text AND p.proname = $2::text AND p.prokind IN ('f', 'p')",
            vec![schema, Value::text(&o.name)],
        ),
        ObjectKind::Table => return Err(DbError::other("a table's text is its Structure DDL")),
    })
}

pub fn parse_definition(_: &ObjectRef, rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    match rows.first() {
        Some(r) => Ok(opt_text(r, 0, "definition")?.map(str::to_string)),
        None => Err(unexpected("no such object")),
    }
}

/// Columns of user tables whose names end in `id` (any case), with their
/// type's name.
pub fn id_columns(_: &Dialect, _database: &str) -> Sql {
    Sql::new(
        format!(
            "SELECT n.nspname, c.relname, a.attname, t.typname \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_type t ON t.oid = a.atttypid \
             WHERE c.relkind IN ('r', 'p', 'f') AND {USER_SCHEMAS} AND a.attnum > 0 \
               AND NOT a.attisdropped AND lower(a.attname) LIKE '%id' \
             ORDER BY 1, 2, a.attnum"
        ),
        vec![],
    )
}

pub fn parse_id_columns(rows: &[Vec<Value>]) -> Result<Vec<IdColumn>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(IdColumn {
                table: TableRef::in_schema(text(r, 0, "schema")?, text(r, 1, "table")?),
                column: text(r, 2, "column")?.to_string(),
                ty: text(r, 3, "type")?.to_ascii_lowercase(),
            })
        })
        .collect()
}

fn action(code: &str) -> Result<Option<String>, DbError> {
    Ok(match code {
        "a" => None,
        "r" => Some("RESTRICT".into()),
        "c" => Some("CASCADE".into()),
        "n" => Some("SET NULL".into()),
        "d" => Some("SET DEFAULT".into()),
        _ => return Err(unexpected("foreign key action")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::row;

    #[test]
    fn a_missing_table_says_so() {
        let d = Dialect::for_server(&rt_core::ServerInfo {
            product: rt_core::Product::Postgres,
            version: rt_core::Version::new(17, 0, 0),
        })
        .unwrap();
        let t = TableRef::new("nope");
        let empty = vec![vec![]; 7];
        let err = parse_table_schema(&d, &t, &empty).err();
        assert!(matches!(err, Some(DbError::Other { message, .. }) if message.contains("nope")));
        assert!(parse_table_schema(&d, &t, &[]).is_err());
        assert!(parse_ddl(&[]).is_err());
    }

    #[test]
    fn objects_parse_with_schema_and_estimate() {
        let rows = [
            row(&[Some("public"), Some("t"), Some("table"), None, Some("500")]),
            row(&[
                Some("public"),
                Some("t_touch"),
                Some("trigger"),
                Some("t"),
                None,
            ]),
        ];
        let objects = parse_objects(&rows).ok().unwrap_or_default();
        assert_eq!(objects.len(), 2);
        assert_eq!(objects[0].estimated_rows, Some(500));
        assert_eq!(objects[1].table.as_deref(), Some("t"));
        assert!(parse_objects(&[row(&[Some("s"), Some("x"), Some("index"), None, None])]).is_err());
    }

    #[test]
    fn actions() {
        assert_eq!(action("a").ok(), Some(None));
        assert_eq!(action("c").ok(), Some(Some("CASCADE".into())));
        assert!(action("?").is_err());
    }
}
