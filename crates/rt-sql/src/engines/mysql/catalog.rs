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
    Check, ColumnType, DbError, DbObject, Index, ObjectKind, TableKind, TableRef, TableSchema,
    Trigger, TypeCategory, Value,
};

use super::type_category;
use crate::catalog::{Catalog, Keys, Sql, no_such_table, opt_text, parse_keys, text, unexpected};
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
};

/// The table's database (bound first) and name (bound second), on the
/// `information_schema` table aliased `alias` (`""` for none, or `"k."`).
fn named(alias: &str) -> String {
    format!("{alias}TABLE_SCHEMA = COALESCE(?, DATABASE()) AND {alias}TABLE_NAME = ?")
}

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
    let checks = if mariadb {
        "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS \
         WHERE CONSTRAINT_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ? \
         ORDER BY CONSTRAINT_NAME"
            .to_string()
    } else {
        format!(
            "SELECT cc.CONSTRAINT_NAME, cc.CHECK_CLAUSE FROM information_schema.TABLE_CONSTRAINTS tc \
             JOIN information_schema.CHECK_CONSTRAINTS cc \
               ON cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME \
             WHERE {} AND tc.CONSTRAINT_TYPE = 'CHECK' ORDER BY cc.CONSTRAINT_NAME",
            named("tc.")
        )
    };
    let expression = if mariadb { "NULL" } else { "EXPRESSION" };
    vec![
        Sql::new(
            format!(
                "SELECT TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES WHERE {}",
                named("")
            ),
            params.clone(),
        ),
        Sql::new(
            format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, \
                   COLUMN_COMMENT, GENERATION_EXPRESSION, DATA_TYPE \
                 FROM information_schema.COLUMNS WHERE {} ORDER BY ORDINAL_POSITION",
                named("")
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
                named("k.")
            ),
            params.clone(),
        ),
        Sql::new(checks, params.clone()),
        // Unique indexes are the unique constraints above.
        Sql::new(
            format!(
                "SELECT INDEX_NAME, INDEX_TYPE, SEQ_IN_INDEX, COLUMN_NAME, {expression}, \
                   COLLATION, SUB_PART \
                 FROM information_schema.STATISTICS WHERE {} AND NON_UNIQUE = 1 \
                 ORDER BY INDEX_NAME, SEQ_IN_INDEX",
                named("")
            ),
            params.clone(),
        ),
        // Rows only for triggers the user may see (the TRIGGER privilege).
        Sql::new(
            "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION \
             FROM information_schema.TRIGGERS \
             WHERE EVENT_OBJECT_SCHEMA = COALESCE(?, DATABASE()) AND EVENT_OBJECT_TABLE = ? \
             ORDER BY TRIGGER_NAME",
            params,
        ),
    ]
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
