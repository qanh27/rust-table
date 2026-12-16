//! MySQL and MariaDB catalog: `information_schema`. Database and table names
//! are bound parameters (`?`); a table without a database is looked up in the
//! session's current one (`COALESCE(?, DATABASE())`).
//!
//! The two flavours differ, so each has its own [`Catalog`] over one parser:
//! - MariaDB's `COLUMN_DEFAULT` is SQL (`'x'`, `NULL` as text); MySQL's is the
//!   bare value, with `DEFAULT_GENERATED` in `EXTRA` for expressions.
//! - MariaDB names a column's CHECK after the column and keeps the table in
//!   `CHECK_CONSTRAINTS`; MySQL names are unique per database.
//! - MariaDB has no expression indexes (`STATISTICS.EXPRESSION`).
//! - MariaDB reports RESTRICT for a foreign key that names no action.
//! - MariaDB's JSON is `longtext` with a `json_valid(col)` check: the column
//!   gets the Json category from that check.

use rt_core::{
    Check, ColumnType, DbError, DbObject, Definition, IdColumn, Index, ObjectKind, ObjectRef,
    Relations, SchemaModel, TableKeys, TableKind, TableRef, TableSchema, Trigger, TypeCategory,
    Value, ViewSource,
};

use std::collections::{BTreeMap, HashMap};

use super::type_category;
use crate::catalog::{
    Catalog, Keys, Sql, base_type, by_table, index_prefixes, no_such_table, opt_text, parse_keys,
    text, unexpected, view_tables,
};
use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_literal};
use crate::quote_table;

pub(crate) static MYSQL: Catalog = Catalog {
    databases,
    objects,
    parse_objects,
    table_schema: table_schema_mysql,
    parse_table_schema: parse_table_schema_mysql,
    ddl,
    parse_ddl,
    // MySQL names origins in its column definitions.
    origins: None,
    relations,
    parse_relations: parse_relations_mysql,
    definition,
    parse_definition,
    id_columns,
    parse_id_columns,
    schema: schema_mysql,
    parse_schema: parse_schema_mysql,
    users: Some(&super::users::MYSQL),
};

pub(crate) static MARIADB: Catalog = Catalog {
    databases,
    objects,
    parse_objects,
    table_schema: table_schema_mariadb,
    parse_table_schema: parse_table_schema_mariadb,
    ddl,
    parse_ddl,
    // MySQL names origins in its column definitions.
    origins: None,
    relations,
    parse_relations: parse_relations_mariadb,
    definition,
    parse_definition,
    id_columns,
    parse_id_columns,
    schema: schema_mariadb,
    parse_schema: parse_schema_mariadb,
    users: Some(&super::users::MARIADB),
};

/// Leaves out `Engine::info().system_databases`, the one list of them.
pub fn databases() -> Sql {
    let system = rt_core::Engine::MySql.info().system_databases;
    let marks = vec!["?"; system.len()].join(", ");
    Sql::new(
        format!(
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA \
             WHERE SCHEMA_NAME NOT IN ({marks}) ORDER BY SCHEMA_NAME"
        ),
        system.iter().map(|n| Value::Text((*n).into())).collect(),
    )
}

/// Tables, views, functions, procedures and triggers of `database`.
/// `TABLE_ROWS` is the server's estimate (InnoDB samples it).
pub fn objects(_: &Dialect, database: &str) -> Sql {
    Sql::new(
        "SELECT name, kind, tbl, estimate FROM ( \
           SELECT TABLE_NAME AS name, \
             CASE TABLE_TYPE WHEN 'VIEW' THEN 'view' ELSE 'table' END AS kind, \
             NULL AS tbl, CASE WHEN TABLE_TYPE <> 'VIEW' THEN TABLE_ROWS END AS estimate \
           FROM information_schema.TABLES \
           WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED') \
           UNION ALL \
           SELECT ROUTINE_NAME, LOWER(ROUTINE_TYPE), NULL, NULL FROM information_schema.ROUTINES \
           WHERE ROUTINE_SCHEMA = ? AND ROUTINE_TYPE IN ('FUNCTION', 'PROCEDURE') \
           UNION ALL \
           SELECT TRIGGER_NAME, 'trigger', EVENT_OBJECT_TABLE, NULL FROM information_schema.TRIGGERS \
           WHERE TRIGGER_SCHEMA = ? \
         ) AS o \
         ORDER BY FIELD(kind, 'table', 'view', 'function', 'procedure', 'trigger'), name",
        vec![Value::text(database); 3],
    )
}

pub fn parse_objects(rows: &[Vec<Value>]) -> Result<Vec<DbObject>, DbError> {
    rows.iter()
        .map(|r| {
            let kind = match text(r, 1, "object kind")? {
                "table" => ObjectKind::Table,
                "view" => ObjectKind::View,
                "function" => ObjectKind::Function,
                "procedure" => ObjectKind::Procedure,
                "trigger" => ObjectKind::Trigger,
                _ => return Err(unexpected("object kind")),
            };
            Ok(DbObject {
                schema: None,
                name: text(r, 0, "object name")?.to_string(),
                kind,
                table: opt_text(r, 2, "trigger table")?.map(str::to_string),
                estimated_rows: match opt_text(r, 3, "estimated rows")? {
                    Some(n) => Some(n.parse().map_err(|_| unexpected("estimated rows"))?),
                    None => None,
                },
            })
        })
        .collect()
}

fn table_schema_mysql(d: &Dialect, table: &TableRef) -> Vec<Sql> {
    table_schema(d, table, false)
}

fn table_schema_mariadb(d: &Dialect, table: &TableRef) -> Vec<Sql> {
    table_schema(d, table, true)
}

/// The queries for one table's structure, in the order the parser takes
/// their rows: the table, columns, key constraints (a row per column),
/// checks, other indexes (a row per column), triggers.
fn table_schema(_: &Dialect, table: &TableRef, mariadb: bool) -> Vec<Sql> {
    let params = vec![
        table.database.as_deref().map_or(Value::Null, Value::text),
        Value::text(&table.name),
    ];
    // The table's database (bound first) and name (bound second), in the
    // columns `db` and `name`.
    let on = |db: &str, name: &str| format!("{db} = COALESCE(?, DATABASE()) AND {name} = ?");
    let checks = if mariadb {
        format!(
            "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS \
             WHERE {} ORDER BY CONSTRAINT_NAME",
            on("CONSTRAINT_SCHEMA", "TABLE_NAME")
        )
    } else {
        format!(
            "SELECT cc.CONSTRAINT_NAME, cc.CHECK_CLAUSE FROM information_schema.TABLE_CONSTRAINTS tc \
             JOIN information_schema.CHECK_CONSTRAINTS cc \
               ON cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME \
             WHERE {} AND tc.CONSTRAINT_TYPE = 'CHECK' ORDER BY cc.CONSTRAINT_NAME",
            on("tc.TABLE_SCHEMA", "tc.TABLE_NAME")
        )
    };
    let expression = if mariadb { "NULL" } else { "EXPRESSION" };
    let table_on = on("TABLE_SCHEMA", "TABLE_NAME");
    vec![
        Sql::new(
            format!(
                "SELECT TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES WHERE {table_on}"
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT {COLUMNS} FROM information_schema.COLUMNS WHERE {table_on} \
                 ORDER BY ORDINAL_POSITION"
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT k.CONSTRAINT_NAME, tc.CONSTRAINT_TYPE, k.ORDINAL_POSITION, k.COLUMN_NAME, \
                   k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, \
                   rc.UPDATE_RULE, rc.DELETE_RULE \
                 FROM information_schema.KEY_COLUMN_USAGE k \
                 JOIN information_schema.TABLE_CONSTRAINTS tc \
                   ON tc.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND tc.TABLE_NAME = k.TABLE_NAME \
                   AND tc.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
                 LEFT JOIN information_schema.REFERENTIAL_CONSTRAINTS rc \
                   ON rc.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND rc.TABLE_NAME = k.TABLE_NAME \
                   AND rc.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
                 WHERE {} AND tc.CONSTRAINT_TYPE IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY') \
                 ORDER BY FIELD(tc.CONSTRAINT_TYPE, 'PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY'), \
                   k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
                on("k.TABLE_SCHEMA", "k.TABLE_NAME")
            ),
            params.clone(),
        ),
        Sql::new(checks, params.clone()),
        // Unique indexes are the unique constraints above.
        Sql::new(
            format!(
                "SELECT INDEX_NAME, INDEX_TYPE, SEQ_IN_INDEX, COLUMN_NAME, {expression}, \
                   COLLATION, SUB_PART \
                 FROM information_schema.STATISTICS WHERE {table_on} AND NON_UNIQUE = 1 \
                 ORDER BY INDEX_NAME, SEQ_IN_INDEX"
            ),
            params.clone(),
        ),
        // Rows only for triggers the user may see (the TRIGGER privilege).
        Sql::new(
            format!(
                "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION \
                 FROM information_schema.TRIGGERS WHERE {} ORDER BY TRIGGER_NAME",
                on("EVENT_OBJECT_SCHEMA", "EVENT_OBJECT_TABLE")
            ),
            params,
        ),
    ]
}

/// The columns [`parse_table_schema`] reads of `information_schema.COLUMNS`.
const COLUMNS: &str = "COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, \
     COLUMN_COMMENT, GENERATION_EXPRESSION, DATA_TYPE";

fn schema_mysql(_: &Dialect, database: &str, _: Option<&str>) -> Vec<Sql> {
    schema(database, false)
}

fn schema_mariadb(_: &Dialect, database: &str, _: Option<&str>) -> Vec<Sql> {
    schema(database, true)
}

/// `CatalogRequest::Schema`: each `information_schema` view read once for
/// the whole database, without joins (MySQL joins them slowly: two
/// minutes at 5,000 tables), its rows led by their table's name; the
/// parser puts each table's together as [`table_schema`] reads them. Then
/// views, routines with their parameters, and triggers, whose `CREATE` is
/// written from these columns: `SHOW CREATE` reads one object at a time.
fn schema(database: &str, mariadb: bool) -> Vec<Sql> {
    let db = || vec![Value::text(database)];
    let expression = if mariadb { "NULL" } else { "EXPRESSION" };
    let check_table = if mariadb { "TABLE_NAME" } else { "NULL" };
    vec![
        Sql::new(
            "SELECT TABLE_NAME, TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED')",
            db(),
        ),
        Sql::new(
            format!(
                "SELECT TABLE_NAME, {COLUMNS} FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME, ORDINAL_POSITION"
            ),
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE \
             FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION, COLUMN_NAME, \
               REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
             FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE \
             FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            format!(
                "SELECT {check_table}, CONSTRAINT_NAME, CHECK_CLAUSE \
                 FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = ?"
            ),
            db(),
        ),
        Sql::new(
            format!(
                "SELECT TABLE_NAME, INDEX_NAME, INDEX_TYPE, SEQ_IN_INDEX, COLUMN_NAME, {expression}, \
                   COLLATION, SUB_PART \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND NON_UNIQUE = 1 \
                 ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX"
            ),
            db(),
        ),
        Sql::new(
            "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, \
               ACTION_ORIENTATION, ACTION_STATEMENT \
             FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? \
             ORDER BY EVENT_OBJECT_TABLE, TRIGGER_NAME",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, VIEW_DEFINITION, CHECK_OPTION FROM information_schema.VIEWS \
             WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
            db(),
        ),
        Sql::new(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE, DTD_IDENTIFIER, ROUTINE_DEFINITION, IS_DETERMINISTIC, \
               SQL_DATA_ACCESS, SECURITY_TYPE, ROUTINE_COMMENT \
             FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? \
             ORDER BY ROUTINE_TYPE, ROUTINE_NAME",
            db(),
        ),
        Sql::new(
            "SELECT SPECIFIC_NAME, ROUTINE_TYPE, PARAMETER_MODE, PARAMETER_NAME, DTD_IDENTIFIER \
             FROM information_schema.PARAMETERS WHERE SPECIFIC_SCHEMA = ? AND ORDINAL_POSITION > 0 \
             ORDER BY ROUTINE_TYPE, SPECIFIC_NAME, ORDINAL_POSITION",
            db(),
        ),
    ]
}

/// A table's rows of each of [`table_schema`]'s six queries.
type TableRows = [Vec<Vec<Value>>; 6];

/// Each table's rows of [`schema`]'s table reads, in [`table_schema`]'s
/// shape: the table, columns, keys, checks, indexes, triggers.
fn tables_of(results: &[Vec<Vec<Value>>]) -> Result<BTreeMap<String, TableRows>, DbError> {
    let [
        tables,
        columns,
        constraints,
        key_columns,
        rules,
        checks,
        indexes,
        triggers,
        ..,
    ] = results
    else {
        return Err(unexpected("schema result count"));
    };
    let name = |r: &[Value]| text(r, 0, "table").map(str::to_string);
    let rest = |r: &[Value]| r[1.min(r.len())..].to_vec();
    let mut out: BTreeMap<String, TableRows> = BTreeMap::new();
    for r in tables {
        out.entry(name(r)?).or_default()[0].push(rest(r));
    }
    let mut push = |table: String, at: usize, row: Vec<Value>| {
        if let Some(t) = out.get_mut(&table) {
            t[at].push(row);
        }
    };
    for r in columns {
        push(name(r)?, 1, rest(r));
    }
    // Keys: a row per column, with the constraint's type and actions.
    let mut kinds: HashMap<(String, String), String> = HashMap::new();
    for r in constraints {
        kinds.insert(
            (name(r)?, text(r, 1, "constraint name")?.to_string()),
            text(r, 2, "constraint type")?.to_string(),
        );
    }
    let mut actions: HashMap<(String, String), (Value, Value)> = HashMap::new();
    for r in rules {
        actions.insert(
            (name(r)?, text(r, 1, "constraint name")?.to_string()),
            (r[2].clone(), r[3].clone()),
        );
    }
    let mut keys: Vec<(String, usize, String, i64, Vec<Value>)> = Vec::new();
    for r in key_columns {
        let at = (name(r)?, text(r, 1, "constraint name")?.to_string());
        let Some(kind) = kinds.get(&at) else { continue };
        let Some(order) = ["PRIMARY KEY", "UNIQUE", "FOREIGN KEY"]
            .iter()
            .position(|k| k == kind)
        else {
            continue;
        };
        let (update, delete) = actions
            .get(&at)
            .cloned()
            .unwrap_or((Value::Null, Value::Null));
        let position = crate::catalog::int(r, 2, "key position")?;
        let mut row = vec![r[1].clone(), Value::text(kind)];
        row.extend(r[2..7].iter().cloned());
        row.extend([update, delete]);
        keys.push((at.0, order, at.1, position, row));
    }
    keys.sort_by(|a, b| (&a.0, a.1, &a.2, a.3).cmp(&(&b.0, b.1, &b.2, b.3)));
    for (table, _, _, _, row) in keys {
        push(table, 2, row);
    }
    // Checks: MySQL's name no table; their table is the constraint's.
    let mut check_rows: Vec<(String, String, Vec<Value>)> = Vec::new();
    for r in checks {
        let check = text(r, 1, "check name")?.to_string();
        let table = match opt_text(r, 0, "check table")? {
            Some(t) => t.to_string(),
            None => match kinds
                .iter()
                .find(|((_, n), kind)| *n == check && kind.as_str() == "CHECK")
            {
                Some(((t, _), _)) => t.clone(),
                None => continue,
            },
        };
        check_rows.push((table, check, rest(r)));
    }
    check_rows.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    for (table, _, row) in check_rows {
        push(table, 3, row);
    }
    for r in indexes {
        push(name(r)?, 4, rest(r));
    }
    for r in triggers {
        push(
            text(r, 1, "trigger table")?.to_string(),
            5,
            vec![r[0].clone(), r[2].clone(), r[3].clone()],
        );
    }
    Ok(out)
}

fn parse_schema_mysql(
    d: &Dialect,
    database: &str,
    _: Option<&str>,
    results: &[Vec<Vec<Value>>],
) -> Result<SchemaModel, DbError> {
    parse_schema(d, database, results, false)
}

fn parse_schema_mariadb(
    d: &Dialect,
    database: &str,
    _: Option<&str>,
    results: &[Vec<Vec<Value>>],
) -> Result<SchemaModel, DbError> {
    parse_schema(d, database, results, true)
}

/// [`schema`]'s rows read. A view's text names its own database
/// (`` `shop`.`orders` ``); that is left out, so the same view in two
/// databases reads the same.
fn parse_schema(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
    mariadb: bool,
) -> Result<SchemaModel, DbError> {
    let [.., trigger_rows, view_rows, routine_rows, parameter_rows] = results else {
        return Err(unexpected("schema result count"));
    };
    let mut model = SchemaModel {
        database: database.to_string(),
        ..SchemaModel::default()
    };
    for (name, results) in tables_of(results)? {
        let table = TableRef {
            database: Some(database.to_string()),
            schema: None,
            name,
        };
        let mut t = parse_table_schema(d, &table, &results, mariadb)?;
        // The model is compared with another database's: names in it are
        // its own.
        t.table.database = None;
        for fk in &mut t.foreign_keys {
            if fk.references.database.as_deref() == Some(database) {
                fk.references.database = None;
            }
        }
        model.tables.push(t);
    }
    let own = format!("{}.", quote_ident(d, database));
    for r in view_rows {
        let name = text(r, 0, "view name")?;
        let check = match opt_text(r, 2, "view check option")? {
            Some("CASCADED") => "\nWITH CASCADED CHECK OPTION",
            Some("LOCAL") => "\nWITH LOCAL CHECK OPTION",
            _ => "",
        };
        model.definitions.push(Definition {
            kind: ObjectKind::View,
            name: name.to_string(),
            table: None,
            sql: opt_text(r, 1, "view definition")?
                .filter(|body| !body.is_empty())
                .map(|body| {
                    format!(
                        "CREATE VIEW {} AS {}{check}",
                        quote_ident(d, name),
                        body.replace(&own, "")
                    )
                }),
        });
    }
    let mut parameters: std::collections::HashMap<(String, String), Vec<String>> =
        std::collections::HashMap::new();
    for r in parameter_rows {
        let key = (
            text(r, 1, "routine type")?.to_string(),
            text(r, 0, "routine name")?.to_string(),
        );
        let mode = match opt_text(r, 2, "parameter mode")? {
            Some(m) if key.0 == "PROCEDURE" => format!("{m} "),
            _ => String::new(),
        };
        parameters.entry(key).or_default().push(format!(
            "{mode}{} {}",
            quote_ident(d, opt_text(r, 3, "parameter name")?.unwrap_or_default()),
            text(r, 4, "parameter type")?
        ));
    }
    for r in routine_rows {
        let name = text(r, 0, "routine name")?;
        let kind = text(r, 1, "routine type")?;
        let args = parameters
            .remove(&(kind.to_string(), name.to_string()))
            .unwrap_or_default()
            .join(", ");
        let sql = opt_text(r, 3, "routine body")?.map(|body| {
            let mut head = format!("CREATE {kind} {}({args})", quote_ident(d, name));
            if kind == "FUNCTION" {
                head.push_str(&format!(
                    " RETURNS {}",
                    opt_text(r, 2, "return type").ok().flatten().unwrap_or("")
                ));
            }
            if opt_text(r, 4, "deterministic").ok().flatten() == Some("YES") {
                head.push_str("\nDETERMINISTIC");
            }
            match opt_text(r, 5, "data access").ok().flatten() {
                Some(a) if a != "CONTAINS SQL" => head.push_str(&format!("\n{a}")),
                _ => {}
            }
            if opt_text(r, 6, "security").ok().flatten() == Some("INVOKER") {
                head.push_str("\nSQL SECURITY INVOKER");
            }
            match opt_text(r, 7, "comment").ok().flatten() {
                Some(c) if !c.is_empty() => {
                    head.push_str(&format!("\nCOMMENT {}", quote_literal(d, c)))
                }
                _ => {}
            }
            format!("{head}\n{}", body.trim_end().trim_end_matches(';'))
        });
        model.definitions.push(Definition {
            kind: if kind == "PROCEDURE" {
                ObjectKind::Procedure
            } else {
                ObjectKind::Function
            },
            name: name.to_string(),
            table: None,
            sql,
        });
    }
    for r in trigger_rows {
        let name = text(r, 0, "trigger name")?;
        let table = text(r, 1, "trigger table")?;
        model.definitions.push(Definition {
            kind: ObjectKind::Trigger,
            name: name.to_string(),
            table: Some(table.to_string()),
            sql: Some(format!(
                "CREATE TRIGGER {} {} {} ON {} FOR EACH {} {}",
                quote_ident(d, name),
                text(r, 2, "trigger timing")?,
                text(r, 3, "trigger event")?,
                quote_ident(d, table),
                text(r, 4, "trigger orientation")?,
                text(r, 5, "trigger statement")?
                    .trim_end()
                    .trim_end_matches(';')
            )),
        });
    }
    Ok(model)
}

/// `SHOW CREATE TABLE`, which also shows a view (with the SHOW VIEW
/// privilege).
fn ddl(d: &Dialect, table: &TableRef) -> Sql {
    Sql::new(
        format!("SHOW CREATE TABLE {}", quote_table(d, table)),
        vec![],
    )
}

/// The second column of `SHOW CREATE`, with a `;`.
fn parse_ddl(rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    let Some(r) = rows.first() else {
        return Err(unexpected("no such table"));
    };
    Ok(Some(format!("{};", text(r, 1, "create statement")?)))
}

fn parse_table_schema_mysql(
    d: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    parse_table_schema(d, table, results, false)
}

fn parse_table_schema_mariadb(
    d: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<TableSchema, DbError> {
    parse_table_schema(d, table, results, true)
}

/// `results` holds the rows of each table-schema query, in order.
fn parse_table_schema(
    d: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
    mariadb: bool,
) -> Result<TableSchema, DbError> {
    let [
        table_rows,
        column_rows,
        key_rows,
        check_rows,
        index_rows,
        trigger_rows,
    ] = results
    else {
        return Err(unexpected("table schema result count"));
    };
    let Some(t) = table_rows.first() else {
        return Err(no_such_table(table));
    };
    let kind = match text(t, 0, "table type")? {
        "VIEW" => TableKind::View,
        "BASE TABLE" | "SYSTEM VERSIONED" => TableKind::Table,
        _ => return Err(unexpected("table type")),
    };

    let checks: Vec<Check> = check_rows
        .iter()
        .map(|r| {
            let clause = text(r, 1, "check expression")?;
            Ok(Check {
                name: Some(text(r, 0, "check name")?.to_string()),
                expression: if mariadb {
                    clause.to_string()
                } else {
                    unescape(clause)
                },
            })
        })
        .collect::<Result<_, DbError>>()?;

    let mut columns = Vec::with_capacity(column_rows.len());
    for r in column_rows {
        let name = text(r, 0, "column name")?.to_string();
        let engine_name = text(r, 1, "column type")?.to_string();
        let extra = opt_text(r, 4, "column extra")?
            .unwrap_or("")
            .to_ascii_lowercase();
        let generation = opt_text(r, 6, "generation expression")?.filter(|g| !g.is_empty());
        let json_check = format!("json_valid({})", quote_ident(d, &name));
        let category = if mariadb && checks.iter().any(|c| c.expression == json_check) {
            TypeCategory::Json
        } else {
            type_category(&engine_name)
        };
        let default = match generation {
            // A generated column's "default" is its expression.
            Some(g) => Some(g.to_string()),
            None => default(
                d,
                opt_text(r, 3, "column default")?,
                &extra,
                text(r, 7, "data type")?,
                mariadb,
            ),
        };
        let enum_labels = super::enum_labels(&engine_name);
        columns.push(rt_core::Column {
            name,
            ty: ColumnType {
                engine_name,
                category,
            },
            nullable: text(r, 2, "column nullable")? == "YES",
            default,
            identity: extra
                .contains("auto_increment")
                .then_some(rt_core::Identity::ByDefault),
            generated: generation.is_some(),
            comment: opt_text(r, 5, "column comment")?
                .filter(|c| !c.is_empty())
                .map(str::to_string),
            enum_labels,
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
                database: Some(text(r, 4, "referenced database")?.to_string()),
                schema: None,
                name: text(r, 5, "referenced table")?.to_string(),
            })
        },
        |a| Ok(action(a, mariadb)),
    )?;

    let mut indexes = Vec::new();
    for group in index_rows.chunk_by(|a, b| a.first() == b.first()) {
        let first = &group[0];
        let mut columns = Vec::with_capacity(group.len());
        let mut key = Some(Vec::with_capacity(group.len()));
        for r in group {
            let plain = opt_text(r, 3, "index column")?
                .filter(|_| matches!(opt_text(r, 6, "index prefix"), Ok(None)));
            match (plain, key.as_mut()) {
                (Some(name), Some(k)) => k.push(name.to_string()),
                _ => key = None,
            }
            let mut column = match (
                opt_text(r, 3, "index column")?,
                opt_text(r, 4, "index expression")?,
            ) {
                (Some(c), _) => c.to_string(),
                (None, Some(e)) => format!("({e})"),
                (None, None) => return Err(unexpected("index column")),
            };
            if let Some(prefix) = opt_text(r, 6, "index prefix")? {
                column = format!("{column}({prefix})");
            }
            if opt_text(r, 5, "index order")? == Some("D") {
                column.push_str(" DESC");
            }
            columns.push(column);
        }
        indexes.push(Index {
            name: text(first, 0, "index name")?.to_string(),
            columns,
            key,
            unique: false,
            method: Some(text(first, 1, "index type")?.to_string()),
            predicate: None,
        });
    }

    Ok(TableSchema {
        table: table.clone(),
        kind,
        columns,
        primary_key,
        primary_key_name,
        unique_keys,
        indexes,
        foreign_keys,
        checks,
        // A view's comment is the word "VIEW".
        exclusions: vec![],
        comment: match kind {
            TableKind::View => None,
            _ => opt_text(t, 1, "table comment")?
                .filter(|c| !c.is_empty())
                .map(str::to_string),
        },
        triggers: trigger_rows
            .iter()
            .map(|r| {
                Ok(Trigger {
                    name: text(r, 0, "trigger name")?.to_string(),
                    timing: text(r, 1, "trigger timing")?.to_string(),
                    events: vec![text(r, 2, "trigger event")?.to_string()],
                })
            })
            .collect::<Result<_, DbError>>()?,
    })
}

/// MySQL's `CHECK_CLAUSE` escapes quotes and backslashes as in a string
/// literal (`like _utf8mb4\'%@%\'`); `SHOW CREATE TABLE` doesn't.
fn unescape(clause: &str) -> String {
    let mut out = String::with_capacity(clause.len());
    let mut chars = clause.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some(next @ ('\'' | '\\'))) => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// The default as SQL, as `SHOW CREATE TABLE` prints it.
fn default(
    d: &Dialect,
    raw: Option<&str>,
    extra: &str,
    data_type: &str,
    mariadb: bool,
) -> Option<String> {
    let raw = raw?;
    if mariadb {
        // Already SQL; a nullable column without a default says `NULL`.
        return (raw != "NULL").then(|| raw.to_string());
    }
    let numeric = matches!(
        data_type,
        "tinyint"
            | "smallint"
            | "mediumint"
            | "int"
            | "bigint"
            | "decimal"
            | "float"
            | "double"
            | "bit"
            | "year"
    );
    if extra.contains("default_generated") || numeric {
        Some(raw.to_string())
    } else {
        Some(quote_literal(d, raw))
    }
}

/// `UPDATE_RULE` / `DELETE_RULE`; the default (NO ACTION, and MariaDB's
/// RESTRICT, which it reports for both) is `None`.
/// How `database`'s tables connect, in the order the parser takes their
/// rows: key columns, foreign keys' rules, every index's columns with
/// their NULLABLE (InnoDB indexes every key's columns, so that is each key
/// column's), and the views' SQL (read for the tables they name).
/// Each reads one `information_schema` view on the database by equality;
/// they are joined here, as MySQL joins those views table by table (a
/// minute at 5,000 tables, against half a second). `KEY_COLUMN_USAGE` has
/// only primary, unique and foreign keys, so a key's type comes from its
/// row: `TABLE_CONSTRAINTS` takes MariaDB seconds to list.
pub fn relations(_: &Dialect, database: &str) -> Vec<Sql> {
    let db = || vec![Value::text(database)];
    vec![
        Sql::new(
            "SELECT TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION, COLUMN_NAME, \
               REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
             FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE \
             FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX, COLUMN_NAME, NULLABLE \
             FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ?",
            db(),
        ),
        Sql::new(
            "SELECT TABLE_NAME, VIEW_DEFINITION FROM information_schema.VIEWS \
             WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
            db(),
        ),
    ]
}

fn parse_relations_mysql(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
) -> Result<Relations, DbError> {
    parse_relations(d, database, results, false)
}

fn parse_relations_mariadb(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
) -> Result<Relations, DbError> {
    parse_relations(d, database, results, true)
}

fn parse_relations(
    d: &Dialect,
    database: &str,
    results: &[Vec<Vec<Value>>],
    mariadb: bool,
) -> Result<Relations, DbError> {
    use std::collections::{HashMap, HashSet};
    let [column_rows, rule_rows, index_rows, view_rows] = results else {
        return Err(unexpected("relations result count"));
    };
    let named = |r: &[Value]| -> Result<TableRef, DbError> {
        Ok(TableRef {
            database: Some(database.to_string()),
            schema: None,
            name: text(r, 0, "table")?.to_string(),
        })
    };
    // Keyed by table and constraint name (unique per table).
    let key = |r: &[Value]| -> Result<(String, String), DbError> {
        Ok((
            text(r, 0, "table")?.to_string(),
            text(r, 1, "constraint name")?.to_string(),
        ))
    };
    let mut rules = HashMap::new();
    for r in rule_rows {
        rules.insert(key(r)?, (r[2].clone(), r[3].clone()));
    }
    let mut nullable_columns = HashSet::new();
    for r in index_rows {
        if let (Some(column), Some("YES")) = (
            opt_text(r, 3, "index column")?,
            opt_text(r, 4, "index column nullable")?,
        ) {
            nullable_columns.insert((text(r, 0, "table")?.to_string(), column.to_string()));
        }
    }
    // Rows as the single-table query has them, after the table's name:
    // constraint, type, position, column, referenced database, table and
    // column, rules; then whether the column is nullable.
    let order = |t: &str| {
        ["PRIMARY KEY", "UNIQUE", "FOREIGN KEY"]
            .iter()
            .position(|x| *x == t)
    };
    let mut key_rows: Vec<(String, usize, String, i64, Vec<Value>)> = Vec::new();
    for r in column_rows {
        let (table, constraint) = key(r)?;
        let t = if opt_text(r, 5, "referenced table")?.is_some() {
            "FOREIGN KEY"
        } else if constraint == "PRIMARY" {
            "PRIMARY KEY"
        } else {
            "UNIQUE"
        };
        let Some(rank) = order(t) else { continue };
        let column = text(r, 3, "key column")?.to_string();
        let (update, delete) = rules
            .get(&(table.clone(), constraint.clone()))
            .cloned()
            .unwrap_or((Value::Null, Value::Null));
        let nullable = nullable_columns.contains(&(table.clone(), column.clone()));
        let position = crate::catalog::int(r, 2, "key position")?;
        key_rows.push((
            table.clone(),
            rank,
            constraint.clone(),
            position,
            vec![
                Value::text(&table),
                Value::text(&constraint),
                Value::text(t),
                r[2].clone(),
                Value::text(&column),
                r[4].clone(),
                r[5].clone(),
                r[6].clone(),
                update,
                delete,
                Value::text(if nullable { "YES" } else { "NO" }),
            ],
        ));
    }
    key_rows.sort_by(|a, b| (&a.0, a.1, &a.2, a.3).cmp(&(&b.0, b.1, &b.2, b.3)));
    let key_rows: Vec<Vec<Value>> = key_rows.into_iter().map(|(.., r)| r).collect();
    let mut index_rows = index_rows.to_vec();
    fn at(r: &[Value]) -> (Option<&str>, Option<&str>, Option<i64>) {
        (
            text(r, 0, "").ok(),
            text(r, 1, "").ok(),
            crate::catalog::int(r, 2, "").ok(),
        )
    }
    index_rows.sort_by(|a, b| at(a).cmp(&at(b)));
    let mut tables = Vec::new();
    for (table, rows) in by_table(&key_rows, 1, named)? {
        let Keys {
            primary_key,
            unique_keys,
            foreign_keys,
            ..
        } = parse_keys(
            &rows,
            ["PRIMARY KEY", "UNIQUE", "FOREIGN KEY"],
            |r| {
                Ok(TableRef {
                    database: Some(text(r, 4, "referenced database")?.to_string()),
                    schema: None,
                    name: text(r, 5, "referenced table")?.to_string(),
                })
            },
            |a| Ok(action(a, mariadb)),
        )?;
        let mut nullable = Vec::new();
        for r in &rows {
            let column = text(r, 3, "key column")?;
            if text(r, 9, "key column nullable")? == "YES" && !nullable.iter().any(|c| c == column)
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
    index_prefixes(&mut tables, &index_rows, 1, named)?;
    let views = view_rows
        .iter()
        .map(|r| {
            Ok(ViewSource {
                view: named(r)?,
                tables: view_tables(
                    d,
                    opt_text(r, 1, "view definition")?.unwrap_or(""),
                    Some(database),
                ),
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Relations { tables, views })
}

/// `SHOW CREATE` for the object: its text is the second column for a
/// view, the third for a trigger, function or procedure (NULL there when
/// the user may not see it).
pub fn definition(d: &Dialect, o: &ObjectRef) -> Result<Sql, DbError> {
    let what = match o.kind {
        ObjectKind::View => "VIEW",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        _ => return Err(DbError::other("a table's text is its Structure DDL")),
    };
    Ok(Sql::new(
        format!(
            "SHOW CREATE {what} {}.{}",
            quote_ident(d, &o.database),
            quote_ident(d, &o.name)
        ),
        vec![],
    ))
}

pub fn parse_definition(o: &ObjectRef, rows: &[Vec<Value>]) -> Result<Option<String>, DbError> {
    let Some(r) = rows.first() else {
        return Err(unexpected("no such object"));
    };
    let at = if o.kind == ObjectKind::View { 1 } else { 2 };
    // MySQL keeps a routine's own `;`, MariaDB doesn't.
    Ok(opt_text(r, at, "definition")?.map(|t| {
        let t = t.trim_end();
        if t.ends_with(';') {
            t.to_string()
        } else {
            format!("{t};")
        }
    }))
}

/// Base-table columns of `database` whose names end in `id`.
pub fn id_columns(_: &Dialect, database: &str) -> Sql {
    Sql::new(
        "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, c.COLUMN_NAME, c.COLUMN_TYPE \
         FROM information_schema.COLUMNS c JOIN information_schema.TABLES t \
           ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
         WHERE c.TABLE_SCHEMA = ? AND t.TABLE_TYPE = 'BASE TABLE' AND c.COLUMN_NAME LIKE '%id' \
         ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION",
        vec![Value::text(database)],
    )
}

pub fn parse_id_columns(rows: &[Vec<Value>]) -> Result<Vec<IdColumn>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(IdColumn {
                table: TableRef {
                    database: Some(text(r, 0, "database")?.to_string()),
                    schema: None,
                    name: text(r, 1, "table")?.to_string(),
                },
                column: text(r, 2, "column")?.to_string(),
                ty: base_type(text(r, 3, "column type")?),
            })
        })
        .collect()
}

fn action(rule: &str, mariadb: bool) -> Option<String> {
    match rule {
        "NO ACTION" => None,
        "RESTRICT" if mariadb => None,
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::row;

    fn my() -> Dialect {
        super::super::dialect(&rt_core::ServerInfo {
            product: rt_core::Product::MySql,
            version: rt_core::Version::new(8, 0, 0),
        })
    }

    #[test]
    fn defaults_read_as_sql() {
        assert_eq!(
            default(&my(), Some("x"), "", "varchar", false).as_deref(),
            Some("'x'")
        );
        assert_eq!(
            default(&my(), Some("it's"), "", "varchar", false).as_deref(),
            Some("'it''s'")
        );
        assert_eq!(
            default(&my(), Some("0"), "", "int", false).as_deref(),
            Some("0")
        );
        assert_eq!(
            default(
                &my(),
                Some("CURRENT_TIMESTAMP(3)"),
                "default_generated",
                "datetime",
                false
            )
            .as_deref(),
            Some("CURRENT_TIMESTAMP(3)")
        );
        assert_eq!(default(&my(), None, "", "int", false), None);
        assert_eq!(
            default(&my(), Some("'x'"), "", "varchar", true).as_deref(),
            Some("'x'")
        );
        assert_eq!(default(&my(), Some("NULL"), "", "varchar", true), None);
    }

    #[test]
    fn check_clauses_lose_their_escapes() {
        assert_eq!(
            unescape(r"(`email` like _utf8mb4\'%@%\')"),
            "(`email` like _utf8mb4'%@%')"
        );
        assert_eq!(unescape(r"(`p` like \'a\\\\b\')"), r"(`p` like 'a\\b')");
        assert_eq!(unescape(r"(`qty` >= 0)"), "(`qty` >= 0)");
    }

    #[test]
    fn objects_and_actions() {
        let rows = [row(&[Some("t"), Some("table"), None, Some("2")])];
        let objects = parse_objects(&rows).ok().unwrap_or_default();
        assert_eq!(objects[0].estimated_rows, Some(2));
        assert_eq!(objects[0].schema, None);
        assert_eq!(action("CASCADE", false).as_deref(), Some("CASCADE"));
        assert_eq!(action("RESTRICT", false).as_deref(), Some("RESTRICT"));
        assert_eq!(action("RESTRICT", true), None);
        assert_eq!(action("NO ACTION", false), None);
    }

    #[test]
    fn a_missing_table_says_so() {
        let t = TableRef::new("nope");
        assert!(parse_table_schema(&my(), &t, &vec![vec![]; 6], false).is_err());
        assert!(parse_ddl(&[]).is_err());
        assert!(parse_table_schema(&my(), &t, &[], true).is_err());
    }
}
