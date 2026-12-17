//! Statements that find or change one row by its key. `key_predicate` is the
//! one `WHERE` that identifies a row: the full-value fetch, UPDATE, DELETE
//! and reading a new row back all use it.

use std::collections::BTreeMap;

use rt_core::{
    ChangeSet, Column, ColumnType, Identity, ReadOnlyReason, TableRef, TypeCategory, Value,
};

use crate::engines::base_name;
use crate::{Dialect, Sql, bytes_literal, quote_ident, quote_literal, quote_table};

/// One key column of a row: its name, type, and the value the row was
/// loaded with.
#[derive(Debug, Clone, Copy)]
pub struct KeyPart<'a> {
    pub column: &'a str,
    pub ty: &'a ColumnType,
    pub value: &'a Value,
}

/// `a = $1 AND b = $2`: the row whose key columns hold `key`'s values, the
/// values bound (with the dialect's casts). Floating-point columns compare
/// as text, the server's own printing of the stored value, because the
/// text the app has is that printing and need not parse back to the same
/// bits. A NULL part (a unique key's column) matches with IS NULL.
pub fn key_predicate(d: &Dialect, key: &[KeyPart], params: &mut Vec<Value>) -> String {
    key.iter()
        .map(|k| {
            let col = quote_ident(d, k.column);
            if k.value.is_null() {
                return format!("{col} IS NULL");
            }
            params.push(k.value.clone());
            let loose = d.loose_affinity
                && match k.ty.category {
                    TypeCategory::Other => !matches!(k.value, Value::Bytes(_)),
                    TypeCategory::Binary => matches!(k.value, Value::Text(_)),
                    _ => false,
                };
            if loose {
                d.same_text(&col, k.ty, &d.param(params.len()))
            } else if approximate(k.ty) {
                format!("CAST({col} AS {}) = {}", d.text_type, d.param(params.len()))
            } else {
                format!("{col} = {}", d.compare_param(params.len(), k.ty, k.value))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// `SELECT column FROM table WHERE <key>`: one value of one row, read whole
/// (`Job::FetchValue`).
pub fn value_query(d: &Dialect, table: &TableRef, column: &str, key: &[KeyPart]) -> Sql {
    let mut params = Vec::new();
    let predicate = key_predicate(d, key, &mut params);
    Sql::new(
        format!(
            "SELECT {} FROM {} WHERE {predicate}",
            quote_ident(d, column),
            quote_table(d, table)
        ),
        params,
    )
}

/// One statement of a change set.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeStatement {
    pub sql: Sql,
    /// An UPDATE or DELETE: it must change exactly one row, or the commit
    /// rolls back.
    pub one_row: bool,
    /// An INSERT: how to read back the row it made (server defaults).
    pub read_back: Option<ReadBack>,
}

/// How the row an INSERT made is read back, with what the server filled in.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadBack {
    /// The INSERT ends `RETURNING` the table's columns, in order.
    Returning,
    /// Run this right after the INSERT, in the same transaction: the
    /// table's columns of that row.
    Query(Sql),
    /// It can't be found: no `RETURNING`, and neither the key nor a
    /// generated id is known.
    Unknown,
}

/// How `insert` puts values in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueMode {
    /// Bound parameters, with the dialect's write casts: edits, imports.
    Params,
    /// Literals, text that runs on its own: export, copy as INSERT.
    Literals,
}

/// Why a change set has no SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// The table has no row key: its rows can't be named.
    NoKey,
    /// A key value was cut for display (over 1 MiB): it can't name the row.
    CutKey,
    /// A change names a column the table doesn't have.
    NoSuchColumn,
    /// A value to write was cut for display: writing it would lose the rest.
    CutValue,
    /// A computed column can't be written.
    Generated,
    /// A row doesn't have one value per column, or there are no rows.
    RowShape,
    /// A loaded row's column set to DEFAULT where UPDATE has no DEFAULT
    /// (SQLite).
    NoUpdateDefault,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            WriteError::NoKey => "the table has no key: its rows can't be named",
            WriteError::CutKey => "a key value was cut for display: its row can't be named",
            WriteError::NoSuchColumn => "a change names a column the table doesn't have",
            WriteError::CutValue => "a value was cut for display: writing it would lose the rest",
            WriteError::Generated => "a computed column can't be written",
            WriteError::RowShape => "a row doesn't have one value per column",
            WriteError::NoUpdateDefault => "this database can't set a saved row's value to DEFAULT",
        })
    }
}

/// `INSERT INTO table (columns) VALUES (…), …`: the one INSERT builder.
/// Each row has one value per column; columns not listed take their
/// DEFAULT, and with none listed the one row is all defaults.
pub fn insert(
    d: &Dialect,
    table: &TableRef,
    columns: &[&Column],
    rows: &[Vec<Value>],
    mode: ValueMode,
) -> Result<Sql, WriteError> {
    let name = quote_table(d, table);
    if rows.is_empty() || rows.iter().any(|r| r.len() != columns.len()) {
        return Err(WriteError::RowShape);
    }
    if columns.is_empty() {
        return if rows.len() == 1 {
            Ok(Sql::new(
                format!("INSERT INTO {name}{}", d.all_defaults),
                Vec::new(),
            ))
        } else {
            Err(WriteError::RowShape)
        };
    }
    if columns.iter().any(|c| c.generated) {
        return Err(WriteError::Generated);
    }
    let mut params = Vec::new();
    let mut tuples = Vec::with_capacity(rows.len());
    for row in rows {
        let mut values = Vec::with_capacity(row.len());
        for (c, v) in columns.iter().zip(row) {
            values.push(match (mode, v) {
                (_, Value::Truncated { .. }) => return Err(WriteError::CutValue),
                (ValueMode::Params, v) => {
                    params.push(v.clone());
                    d.write_param(params.len(), &c.ty, v)
                }
                (ValueMode::Literals, Value::Null | Value::Missing) => "NULL".to_string(),
                (ValueMode::Literals, Value::Bson(b)) => text_literal(d, &c.ty, &b.shell()),
                (ValueMode::Literals, Value::Text(t)) => text_literal(d, &c.ty, t),
                (ValueMode::Literals, Value::Bytes(b)) => bytes_literal(d, b),
            });
        }
        tuples.push(format!("({})", values.join(", ")));
    }
    let names: Vec<String> = columns.iter().map(|c| quote_ident(d, &c.name)).collect();
    // Postgres refuses a value for an always-generated identity without it.
    let overriding = if columns.iter().any(|c| c.identity == Some(Identity::Always)) {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };
    Ok(Sql::new(
        format!(
            "INSERT INTO {name} ({}){overriding} VALUES {}",
            names.join(", "),
            tuples.join(", ")
        ),
        params,
    ))
}

/// A text value as a literal: numbers and bools unquoted where the column's
/// type says so and the text is plainly one, so the file doesn't lean on
/// the server converting text; anything else is quoted.
fn text_literal(d: &Dialect, ty: &ColumnType, t: &str) -> String {
    match ty.category {
        TypeCategory::Numeric if is_plain_number(t) && !is_negative_zero(t) => t.to_string(),
        TypeCategory::Bool => match t.to_ascii_lowercase().as_str() {
            "t" | "true" | "1" => d.bool_text(true).to_string(),
            "f" | "false" | "0" => d.bool_text(false).to_string(),
            _ => quote_literal(d, t),
        },
        _ => quote_literal(d, t),
    }
}

/// `-0`, `-0.0`, `-0e5`: unquoted, Postgres reads it as the integer 0 and
/// a float column loses the sign; quoted, it is cast and keeps it.
fn is_negative_zero(t: &str) -> bool {
    t.strip_prefix('-').is_some_and(|rest| {
        let mantissa = rest.split(['e', 'E']).next().unwrap_or(rest);
        mantissa.bytes().all(|b| b == b'0' || b == b'.')
    })
}

/// An optional sign, digits with an optional fraction, and an optional
/// exponent: a literal every engine reads as a number. `NaN`, `Infinity`
/// and anything printed unusually are not.
fn is_plain_number(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    let mut n = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        n += digits(&mut i);
    }
    if n == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// The INSERT of one new row of `changes`, and how its row is read back.
fn insert_new_row(
    d: &Dialect,
    table: &TableRef,
    columns: &[Column],
    key: &[usize],
    cells: &BTreeMap<usize, Value>,
) -> Result<ChangeStatement, WriteError> {
    let mut set = Vec::with_capacity(cells.len());
    for &i in cells.keys() {
        set.push(columns.get(i).ok_or(WriteError::NoSuchColumn)?);
    }
    let mut sql = insert(
        d,
        table,
        &set,
        &[cells.values().cloned().collect()],
        ValueMode::Params,
    )?;
    let names = columns
        .iter()
        .map(|c| quote_ident(d, &c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let name = quote_table(d, table);
    let read_back = if d.returning.insert {
        let returned: Vec<String> = columns
            .iter()
            .map(|c| d.returned(&quote_ident(d, &c.name)))
            .collect();
        sql.text
            .push_str(&format!(" RETURNING {}", returned.join(", ")));
        ReadBack::Returning
    } else if key.iter().all(|i| cells.contains_key(i)) {
        let mut params = Vec::new();
        let parts: Vec<KeyPart> = key
            .iter()
            .map(|&i| KeyPart {
                column: &columns[i].name,
                ty: &columns[i].ty,
                value: &cells[&i],
            })
            .collect();
        let at = key_predicate(d, &parts, &mut params);
        ReadBack::Query(Sql::new(
            format!("SELECT {names} FROM {name} WHERE {at}"),
            params,
        ))
    } else if let ([i], Some(id)) = (key, d.last_insert_id)
        && columns[*i].identity.is_some()
    {
        let col = quote_ident(d, &columns[*i].name);
        ReadBack::Query(Sql::new(
            format!("SELECT {names} FROM {name} WHERE {col} = {id}"),
            Vec::new(),
        ))
    } else {
        ReadBack::Unknown
    };
    Ok(ChangeStatement {
        sql,
        one_row: false,
        read_back: Some(read_back),
    })
}

/// The one table whose rows the result of `sql` shows, before
/// its structure is fetched for `rt_core::result_key`. The text must read
/// one relation alone (`classify::single_relation`: no join, set operation
/// or derived table) and every column must come from one table
/// (`rt_core::result_table`, over `rt_core::result_origins`) of that name:
/// a view or a CTE in between reads one name and reports another.
pub fn result_table<'a>(
    d: &Dialect,
    sql: &str,
    origins: &'a [rt_core::Origin],
) -> Result<&'a TableRef, ReadOnlyReason> {
    let relation = crate::classify::single_relation(d, sql)?;
    let table = rt_core::result_table(origins)?;
    if !relation.names(&table.name) {
        return Err(ReadOnlyReason::View);
    }
    Ok(table)
}

/// The statements that make `changes` to `table`, in order: deletes, then
/// updates, then inserts. Each
/// loaded row gets one statement, named by its loaded key; with
/// `only_if_unchanged`, its other loaded values too (NULL-safe), so a row
/// changed since it was loaded matches nothing and the commit fails. Values
/// are always bound. `columns` are the table's, in the change set's order.
pub fn change_set_sql(
    d: &Dialect,
    table: &TableRef,
    columns: &[Column],
    changes: &ChangeSet,
    only_if_unchanged: bool,
) -> Result<Vec<ChangeStatement>, WriteError> {
    let key = changes.key();
    if key.is_empty() {
        return Err(WriteError::NoKey);
    }
    let column = |i: usize| columns.get(i).ok_or(WriteError::NoSuchColumn);
    let name = quote_table(d, table);
    // The WHERE naming the loaded `row`: its key (as `key_predicate`, so the
    // key's index serves it), then with `only_if_unchanged` its other values.
    let predicate = |row: &[Value], params: &mut Vec<Value>| {
        let mut parts = Vec::with_capacity(key.len());
        for &i in key {
            let value = row.get(i).ok_or(WriteError::NoSuchColumn)?;
            if matches!(value, Value::Truncated { .. }) {
                return Err(WriteError::CutKey);
            }
            let c = column(i)?;
            parts.push(KeyPart {
                column: &c.name,
                ty: &c.ty,
                value,
            });
        }
        let mut at = key_predicate(d, &parts, params);
        if only_if_unchanged {
            for (i, value) in row.iter().enumerate() {
                if key.contains(&i) {
                    continue;
                }
                if let Some(same) = unchanged(d, column(i)?, value, params) {
                    at.push_str(" AND ");
                    at.push_str(&same);
                }
            }
        }
        Ok(at)
    };
    let mut out = Vec::new();
    for row in changes.deletes() {
        let mut params = Vec::new();
        let at = predicate(row, &mut params)?;
        out.push(ChangeStatement {
            sql: Sql::new(format!("DELETE FROM {name} WHERE {at}"), params),
            one_row: true,
            read_back: None,
        });
    }
    for edit in changes.updates() {
        let mut params = Vec::new();
        let mut sets = Vec::new();
        for (&i, value) in &edit.cells {
            let c = column(i)?;
            if matches!(value, Value::Truncated { .. }) {
                return Err(WriteError::CutValue);
            }
            if c.generated {
                return Err(WriteError::Generated);
            }
            params.push(value.clone());
            sets.push(format!(
                "{} = {}",
                quote_ident(d, &c.name),
                d.write_param(params.len(), &c.ty, value)
            ));
        }
        for &i in &edit.defaults {
            let c = column(i)?;
            if !d.update_default {
                return Err(WriteError::NoUpdateDefault);
            }
            if c.generated {
                return Err(WriteError::Generated);
            }
            sets.push(format!("{} = DEFAULT", quote_ident(d, &c.name)));
        }
        let at = predicate(&edit.loaded, &mut params)?;
        out.push(ChangeStatement {
            sql: Sql::new(
                format!("UPDATE {name} SET {} WHERE {at}", sets.join(", ")),
                params,
            ),
            one_row: true,
            read_back: None,
        });
    }
    for row in changes.inserts() {
        out.push(insert_new_row(d, table, columns, key, &row.cells)?);
    }
    Ok(out)
}

/// "`column` still holds `value`", exactly, or `None` where it can't be
/// told: a value cut for display, or geometry (whose text has no one
/// form). Exact types compare typed; the rest by the server's text, which
/// is what the drivers loaded (`same_text`).
fn unchanged(
    d: &Dialect,
    column: &Column,
    value: &Value,
    params: &mut Vec<Value>,
) -> Option<String> {
    let col = quote_ident(d, &column.name);
    let ty = &column.ty;
    match value {
        Value::Null => return Some(format!("{col} IS NULL")),
        Value::Truncated { .. } => return None,
        _ => {}
    }
    let as_text = match ty.category {
        TypeCategory::Geometry => return None,
        TypeCategory::Text | TypeCategory::Json | TypeCategory::Array | TypeCategory::Other => true,
        TypeCategory::Numeric => approximate(ty),
        TypeCategory::Bool
        | TypeCategory::DateTime
        | TypeCategory::Uuid
        | TypeCategory::Enum
        | TypeCategory::Binary => false,
    };
    params.push(value.clone());
    let n = params.len();
    Some(if as_text && !matches!(value, Value::Bytes(_)) {
        d.same_text(&col, ty, &d.param(n))
    } else {
        format!("{col} = {}", d.compare_param(n, ty, value))
    })
}

/// A floating-point type: its values are approximate.
fn approximate(ty: &ColumnType) -> bool {
    ty.category == TypeCategory::Numeric
        && matches!(
            base_name(&ty.engine_name)
                .split_whitespace()
                .next()
                .unwrap_or(""),
            "real" | "float" | "float4" | "float8" | "double"
        )
}

/// A value as a literal for `column`: text that runs on its own.
fn literal(d: &Dialect, column: &Column, value: &Value) -> Result<String, WriteError> {
    Ok(match value {
        // SQL has no missing field or BSON: NULL, and the shell's text.
        Value::Null | Value::Missing => "NULL".to_string(),
        Value::Bson(b) => text_literal(d, &column.ty, &b.shell()),
        Value::Text(t) => text_literal(d, &column.ty, t),
        Value::Bytes(b) => bytes_literal(d, b),
        Value::Truncated { .. } => return Err(WriteError::CutValue),
    })
}

/// "`column` holds `value`" with the value as a literal, or `None` where it
/// can't be told exactly (geometry, floating point): compared as
/// `unchanged` compares, typed or by the server's text.
fn holds(d: &Dialect, column: &Column, value: &Value) -> Result<Option<String>, WriteError> {
    let col = quote_ident(d, &column.name);
    let as_text = match column.ty.category {
        TypeCategory::Geometry => return Ok(None),
        TypeCategory::Numeric if approximate(&column.ty) => return Ok(None),
        TypeCategory::Text | TypeCategory::Json | TypeCategory::Array | TypeCategory::Other => true,
        _ => false,
    };
    Ok(Some(match value {
        Value::Null => format!("{col} IS NULL"),
        Value::Text(t) if as_text => d.same_text(&col, &column.ty, &quote_literal(d, t)),
        v => format!("{col} = {}", literal(d, column, v)?),
    }))
}

/// The statements that put back what a committed revision changed, values
/// written as literals so they run on their own (a SQL tab): deleted rows
/// inserted again, edited cells set back to their loaded values, and rows
/// it inserted (`inserted`: as read back, every column) deleted. Each
/// UPDATE and DELETE names its row by key and changes it only if it still
/// holds what the revision wrote, so a row changed since is left alone.
/// A cell set to DEFAULT is set back unguarded (what the server wrote is
/// unknown).
pub fn undo_sql(
    d: &Dialect,
    table: &TableRef,
    columns: &[Column],
    changes: &ChangeSet,
    inserted: &[Vec<Value>],
) -> Result<Vec<String>, WriteError> {
    let key = changes.key();
    if key.is_empty() {
        return Err(WriteError::NoKey);
    }
    let column = |i: usize| columns.get(i).ok_or(WriteError::NoSuchColumn);
    let name = quote_table(d, table);
    // The WHERE naming `row` by its key, then each of `also` as it holds.
    let at = |row: &[Value], also: &mut dyn Iterator<Item = usize>| {
        let mut parts = Vec::new();
        for i in key.iter().copied().chain(also) {
            let value = row.get(i).ok_or(WriteError::NoSuchColumn)?;
            if matches!(value, Value::Truncated { .. }) {
                return Err(WriteError::CutKey);
            }
            if let Some(p) = holds(d, column(i)?, value)? {
                parts.push(p);
            }
        }
        Ok::<_, WriteError>(parts.join(" AND "))
    };
    let mut out = Vec::new();
    for row in changes.deletes() {
        let written: Vec<&Column> = columns.iter().filter(|c| !c.generated).collect();
        let values: Vec<Value> = columns
            .iter()
            .zip(row)
            .filter(|(c, _)| !c.generated)
            .map(|(_, v)| v.clone())
            .collect();
        out.push(insert(d, table, &written, &[values], ValueMode::Literals)?.text);
    }
    for edit in changes.updates() {
        // The row as the revision left it: its key may have changed.
        let mut now = edit.loaded.clone();
        for (&i, v) in &edit.cells {
            if let Some(slot) = now.get_mut(i) {
                *slot = v.clone();
            }
        }
        let mut sets = Vec::new();
        for &i in edit.cells.keys().chain(&edit.defaults) {
            let c = column(i)?;
            let old = edit.loaded.get(i).ok_or(WriteError::NoSuchColumn)?;
            sets.push(format!(
                "{} = {}",
                quote_ident(d, &c.name),
                literal(d, c, old)?
            ));
        }
        let guarded = &mut edit.cells.keys().copied().filter(|i| !key.contains(i));
        out.push(format!(
            "UPDATE {name} SET {} WHERE {}",
            sets.join(", "),
            at(&now, guarded)?
        ));
    }
    for row in inserted {
        out.push(format!(
            "DELETE FROM {name} WHERE {}",
            at(row, &mut std::iter::empty())?
        ));
    }
    Ok(out)
}

/// After an import into `table` wrote values for `columns`: the statements
/// that move their sequences past those values (Postgres; empty elsewhere).
pub fn sequence_catch_up(d: &Dialect, table: &TableRef, columns: &[Column]) -> Vec<String> {
    (d.sequence_catch_up)(d, table, columns)
}

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::*;

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(8, 0, 0),
        })
        .unwrap()
    }

    fn ty(name: &str, category: TypeCategory) -> ColumnType {
        ColumnType {
            engine_name: name.into(),
            category,
        }
    }

    /// The predicate for a composite key of a float, a timestamp and an
    /// integer, plus a NULL unique-key part, on each dialect.
    fn predicate(product: Product, types: [&str; 4]) -> (String, Vec<Value>) {
        let (f, t, i, n) = (
            ty(types[0], TypeCategory::Numeric),
            ty(types[1], TypeCategory::DateTime),
            ty(types[2], TypeCategory::Numeric),
            ty(types[3], TypeCategory::Text),
        );
        let values = [
            Value::text("0.1"),
            Value::text("2026-12-07 09:30:00.123456+13"),
            Value::text("9007199254740993"),
            Value::Null,
        ];
        let key = [
            KeyPart {
                column: "f",
                ty: &f,
                value: &values[0],
            },
            KeyPart {
                column: "at",
                ty: &t,
                value: &values[1],
            },
            KeyPart {
                column: "id",
                ty: &i,
                value: &values[2],
            },
            KeyPart {
                column: "code",
                ty: &n,
                value: &values[3],
            },
        ];
        let mut params = Vec::new();
        let text = key_predicate(&dialect(product), &key, &mut params);
        (text, params)
    }

    /// A change set touching every kind of column: (id, name, doc, f,
    /// shape, data), named by `id`.
    fn change_set_text(product: Product, types: [&str; 6], only_if_unchanged: bool) -> String {
        let d = dialect(product);
        let names = ["id", "name", "doc", "f", "shape", "data"];
        let columns: Vec<Column> = names
            .iter()
            .zip(types)
            .map(|(n, t)| Column {
                name: (*n).into(),
                ty: ty(t, d.type_category(t)),
                nullable: *n != "id",
                default: None,
                identity: (*n == "id").then_some(Identity::ByDefault),
                generated: false,
                comment: None,
                enum_labels: Vec::new(),
            })
            .collect();
        let row = |id: &str, name: &str| {
            vec![
                Value::text(id),
                Value::text(name),
                Value::text("{\"a\": 1}"),
                Value::text("0.1"),
                Value::text("(1,2)"),
                Value::Bytes(vec![0xde, 0xad].into()),
            ]
        };
        let mut c = ChangeSet::new(vec![0]);
        let one = row("1", "Ann");
        c.edit(&one, 0, Value::text("10")).unwrap();
        c.edit(&one, 1, Value::text("Anne")).unwrap();
        c.edit(&one, 2, Value::text("[]")).unwrap();
        let mut two = row("2", "Bo");
        two[1] = Value::Null;
        two[2] = Value::Truncated {
            prefix: "{\"big\"".into(),
            total_len: 2_000_000,
        };
        c.edit(&two, 3, Value::text("0.5")).unwrap();
        c.delete(&row("3", "Cy")).unwrap();
        let new = c.insert();
        c.edit_new(new, 1, Some(Value::text("Di"))).unwrap();
        c.insert();
        let keyed = c.insert();
        c.edit_new(keyed, 0, Some(Value::text("7"))).unwrap();
        let table = TableRef::new("people");
        let out = change_set_sql(&d, &table, &columns, &c, only_if_unchanged).unwrap();
        out.iter()
            .map(|s| {
                let params: Vec<String> = s.sql.params.iter().map(|v| format!("{v:?}")).collect();
                let back = match &s.read_back {
                    None => String::new(),
                    Some(ReadBack::Query(q)) => format!("\n  then: {} {:?}", q.text, q.params),
                    Some(r) => format!("\n  then: {r:?}"),
                };
                format!(
                    "{}{}\n  [{}]{back}",
                    if s.one_row { "(one row) " } else { "" },
                    s.sql.text,
                    params.join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Undo of a revision: the deleted row inserted again, edits set back
    /// guarded by what they wrote (floats and geometry unguarded), the
    /// inserted row deleted by key; values as literals.
    #[test]
    fn undo_sql_per_dialect() {
        for (name, product, types) in [
            (
                "postgres",
                Product::Postgres,
                ["integer", "text", "json", "double precision", "bytea"],
            ),
            (
                "mysql",
                Product::MySql,
                ["int", "varchar(20)", "json", "double", "blob"],
            ),
            (
                "sqlite",
                Product::Sqlite,
                ["INTEGER", "TEXT", "JSON", "REAL", "BLOB"],
            ),
        ] {
            let d = dialect(product);
            let names = ["id", "name", "doc", "f", "data"];
            let columns: Vec<Column> = names
                .iter()
                .zip(types)
                .map(|(n, t)| Column {
                    name: (*n).into(),
                    ty: ty(t, d.type_category(t)),
                    nullable: *n != "id",
                    default: None,
                    identity: None,
                    generated: false,
                    comment: None,
                    enum_labels: Vec::new(),
                })
                .collect();
            let row = |id: &str, name: &str| {
                vec![
                    Value::text(id),
                    Value::text(name),
                    Value::text("{\"a\": 1}"),
                    Value::text("0.1"),
                    Value::Bytes(vec![0xde, 0xad].into()),
                ]
            };
            let mut c = ChangeSet::new(vec![0]);
            let one = row("1", "O'Neil");
            c.edit(&one, 0, Value::text("10")).unwrap();
            c.edit(&one, 1, Value::Null).unwrap();
            c.edit(&one, 3, Value::text("0.5")).unwrap();
            c.delete(&row("3", "Cy")).unwrap();
            let inserted = [row("9", "Di")];
            let out = undo_sql(&d, &TableRef::new("people"), &columns, &c, &inserted).unwrap();
            insta::assert_snapshot!(format!("undo_{name}"), out.join("\n"));
        }
        let d = dialect(Product::Sqlite);
        let none = undo_sql(&d, &TableRef::new("t"), &[], &ChangeSet::new(vec![]), &[]);
        assert_eq!(none, Err(WriteError::NoKey));
    }

    /// One statement per row, deletes then updates then inserts;
    /// the guard on by default compares every loaded value but cut ones
    /// and geometry, text exactly; NULL-safe; values always bound.
    #[test]
    fn change_set_sql_per_dialect() {
        let pg = [
            "integer",
            "text",
            "json",
            "double precision",
            "point",
            "bytea",
        ];
        let my = ["int", "varchar(20)", "json", "double", "point", "blob"];
        let lite = ["INTEGER", "TEXT", "JSON", "REAL", "POINT", "BLOB"];
        for (name, product, types) in [
            ("postgres", Product::Postgres, pg),
            ("mysql", Product::MySql, my),
            ("sqlite", Product::Sqlite, lite),
        ] {
            insta::assert_snapshot!(
                format!("change_set_{name}"),
                change_set_text(product, types, true)
            );
            insta::assert_snapshot!(
                format!("change_set_{name}_unguarded"),
                change_set_text(product, types, false)
            );
        }
    }

    /// A loaded row's column set to DEFAULT is `= DEFAULT` in its
    /// UPDATE, after the bound values; SQLite's UPDATE has none.
    #[test]
    fn update_to_default() {
        let col = |name: &str, generated: bool| Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            nullable: true,
            default: None,
            identity: None,
            generated,
            comment: None,
            enum_labels: Vec::new(),
        };
        let columns = [
            col("id", false),
            col("a", false),
            col("b", false),
            col("g", true),
        ];
        let row = [Value::text("1"), Value::text("x"), Value::Null, Value::Null];
        let mut c = ChangeSet::new(vec![0]);
        c.set_default(&row, 2).unwrap();
        c.edit(&row, 1, Value::text("y")).unwrap();
        let table = TableRef::new("t");
        let text = |p| {
            change_set_sql(&dialect(p), &table, &columns, &c, false)
                .map(|s| s.iter().map(|s| s.sql.text.clone()).collect::<Vec<_>>())
        };
        assert_eq!(
            text(Product::Postgres),
            Ok(vec![
                r#"UPDATE "t" SET "a" = $1::text::text, "b" = DEFAULT WHERE "id" = $2::text::text"#
                    .to_string()
            ])
        );
        assert_eq!(
            text(Product::MySql),
            Ok(vec![
                "UPDATE `t` SET `a` = ?, `b` = DEFAULT WHERE `id` = ?".to_string()
            ])
        );
        assert_eq!(text(Product::Sqlite), Err(WriteError::NoUpdateDefault));
        let mut g = ChangeSet::new(vec![0]);
        g.set_default(&row, 3).unwrap();
        assert_eq!(
            change_set_sql(&dialect(Product::Postgres), &table, &columns, &g, false).map(|_| ()),
            Err(WriteError::Generated)
        );
    }

    /// The one INSERT builder, per dialect and mode: rows of one
    /// value per column, an always-generated identity, bytes, quotes.
    #[test]
    fn insert_per_dialect_and_mode() {
        for (name, product, types) in [
            ("postgres", Product::Postgres, ["integer", "text", "bytea"]),
            ("mysql", Product::MySql, ["int", "varchar(20)", "blob"]),
            ("sqlite", Product::Sqlite, ["INTEGER", "TEXT", "BLOB"]),
        ] {
            let d = dialect(product);
            let columns: Vec<Column> = ["id", "name", "data"]
                .iter()
                .zip(types)
                .map(|(n, t)| Column {
                    name: (*n).into(),
                    ty: ty(t, d.type_category(t)),
                    nullable: true,
                    default: None,
                    identity: (*n == "id" && product == Product::Postgres)
                        .then_some(Identity::Always),
                    generated: false,
                    comment: None,
                    enum_labels: Vec::new(),
                })
                .collect();
            let all: Vec<&Column> = columns.iter().collect();
            let rows = vec![
                vec![
                    Value::text("1"),
                    Value::text("it's a\\b"),
                    Value::Bytes(vec![0, 0xff].into()),
                ],
                vec![Value::text("2"), Value::Null, Value::Null],
            ];
            let t = TableRef::new("people");
            let mut text = String::new();
            for mode in [ValueMode::Params, ValueMode::Literals] {
                let sql = insert(&d, &t, &all, &rows, mode).unwrap();
                text.push_str(&format!("{mode:?}: {}\n  {:?}\n", sql.text, sql.params));
            }
            let named = insert(
                &d,
                &t,
                &all[1..2],
                &[vec![Value::text("x")]],
                ValueMode::Params,
            )
            .unwrap();
            text.push_str(&format!("one column: {}\n", named.text));
            let defaults = insert(&d, &t, &[], &[Vec::new()], ValueMode::Literals).unwrap();
            text.push_str(&format!("all defaults: {}", defaults.text));
            insta::assert_snapshot!(format!("insert_{name}"), text);
        }
    }

    #[test]
    fn literal_numbers_and_bools() {
        let cases: &[(&str, TypeCategory, &str)] = &[
            ("int", TypeCategory::Numeric, "100000"),
            ("numeric", TypeCategory::Numeric, "-157.13"),
            ("float", TypeCategory::Numeric, "1.5e-7"),
            ("nan", TypeCategory::Numeric, "NaN"),
            ("inf", TypeCategory::Numeric, "Infinity"),
            ("money", TypeCategory::Numeric, "$1.00"),
            ("negzero", TypeCategory::Numeric, "-0"),
            ("yes", TypeCategory::Bool, "t"),
            ("no", TypeCategory::Bool, "0"),
            ("odd", TypeCategory::Bool, "maybe"),
            ("code", TypeCategory::Text, "007"),
            ("gone", TypeCategory::Numeric, ""),
        ];
        let columns: Vec<Column> = cases
            .iter()
            .map(|(n, cat, _)| Column {
                name: (*n).into(),
                ty: ty(n, *cat),
                nullable: true,
                default: None,
                identity: None,
                generated: false,
                comment: None,
                enum_labels: Vec::new(),
            })
            .collect();
        let all: Vec<&Column> = columns.iter().collect();
        let mut row: Vec<Value> = cases.iter().map(|(_, _, v)| Value::text(v)).collect();
        *row.last_mut().unwrap() = Value::Null;
        let mut text = String::new();
        for product in [
            Product::Postgres,
            Product::MySql,
            Product::Sqlite,
            Product::DuckDb,
        ] {
            let d = dialect(product);
            let sql = insert(
                &d,
                &TableRef::new("t"),
                &all,
                &[row.clone()],
                ValueMode::Literals,
            )
            .unwrap();
            text.push_str(&format!("{product:?}: {}\n", sql.text));
        }
        insta::assert_snapshot!(text);
    }

    #[test]
    fn plain_numbers() {
        for t in ["0", "-1", "+2", "3.", ".5", "6.02e23", "1E-9", "-0.0"] {
            assert!(is_plain_number(t), "{t}");
        }
        for t in [
            "", "-", ".", "e5", "1e", "1e+", "1.2.3", " 1", "0x1F", "NaN", "1_000",
        ] {
            assert!(!is_plain_number(t), "{t}");
        }
    }

    #[test]
    fn insert_refusals() {
        let d = dialect(Product::Postgres);
        let t = TableRef::new("t");
        let mut c = Column {
            name: "a".into(),
            ty: ty("text", TypeCategory::Text),
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        };
        let p = ValueMode::Params;
        assert_eq!(insert(&d, &t, &[&c], &[], p), Err(WriteError::RowShape));
        assert_eq!(
            insert(&d, &t, &[&c], &[vec![]], p),
            Err(WriteError::RowShape)
        );
        assert_eq!(
            insert(&d, &t, &[], &[vec![], vec![]], p),
            Err(WriteError::RowShape)
        );
        let cut = Value::Truncated {
            prefix: "ab".into(),
            total_len: 9,
        };
        for mode in [ValueMode::Params, ValueMode::Literals] {
            assert_eq!(
                insert(&d, &t, &[&c], &[vec![cut.clone()]], mode),
                Err(WriteError::CutValue)
            );
        }
        c.generated = true;
        assert_eq!(
            insert(&d, &t, &[&c], &[vec![Value::Null]], p),
            Err(WriteError::Generated)
        );
        // An UPDATE refuses the same.
        let mut edit = ChangeSet::new(vec![0]);
        edit.edit(&[Value::text("1"), Value::text("x")], 1, cut)
            .unwrap();
        let cols = [
            Column {
                generated: false,
                ..c.clone()
            },
            Column {
                generated: false,
                ..c.clone()
            },
        ];
        assert_eq!(
            change_set_sql(&d, &t, &cols, &edit, false),
            Err(WriteError::CutValue)
        );
        let mut edit = ChangeSet::new(vec![0]);
        edit.edit(&[Value::text("1"), Value::text("x")], 1, Value::Null)
            .unwrap();
        let cols = [cols[0].clone(), c.clone()];
        assert_eq!(
            change_set_sql(&d, &t, &cols, &edit, false),
            Err(WriteError::Generated)
        );
    }

    #[test]
    fn change_set_sql_refusals() {
        let d = dialect(Product::Postgres);
        let t = TableRef::new("t");
        let col = |n: &str| Column {
            name: n.into(),
            ty: ty("text", TypeCategory::Text),
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        };
        let mut keyless = ChangeSet::new(Vec::new());
        keyless.edit(&[Value::text("a")], 0, Value::Null).unwrap();
        assert_eq!(
            change_set_sql(&d, &t, &[col("a")], &keyless, true),
            Err(WriteError::NoKey)
        );
        let mut cut = ChangeSet::new(vec![0]);
        let row = [
            Value::Truncated {
                prefix: "k".into(),
                total_len: 9,
            },
            Value::text("x"),
        ];
        cut.delete(&row).unwrap();
        assert_eq!(
            change_set_sql(&d, &t, &[col("k"), col("x")], &cut, false),
            Err(WriteError::CutKey)
        );
        let mut wide = ChangeSet::new(vec![0]);
        wide.edit(&[Value::text("1"), Value::text("x")], 1, Value::text("y"))
            .unwrap();
        assert_eq!(
            change_set_sql(&d, &t, &[col("k")], &wide, false),
            Err(WriteError::NoSuchColumn)
        );
        assert_eq!(
            change_set_sql(
                &d,
                &t,
                &[col("k"), col("x")],
                &ChangeSet::new(vec![0]),
                true
            ),
            Ok(Vec::new())
        );
    }

    #[test]
    fn key_predicates_per_dialect() {
        let (pg, params) = predicate(
            Product::Postgres,
            [
                "double precision",
                "timestamp with time zone",
                "bigint",
                "text",
            ],
        );
        assert_eq!(
            pg,
            r#"CAST("f" AS text) = $1 AND "at" = $2::text::timestamp with time zone AND "id" = $3::text::bigint AND "code" IS NULL"#
        );
        assert_eq!(params.len(), 3);
        assert_eq!(params[2], Value::text("9007199254740993"));
        let (my, params) = predicate(
            Product::MySql,
            ["float", "datetime(6)", "bigint", "varchar(8)"],
        );
        assert_eq!(
            my,
            "CAST(`f` AS CHAR) = ? AND `at` = ? AND `id` = ? AND `code` IS NULL"
        );
        assert_eq!(params.len(), 3);
        let (lite, _) = predicate(Product::Sqlite, ["REAL", "TEXT", "INTEGER", "TEXT"]);
        assert_eq!(
            lite,
            r#"CAST("f" AS TEXT) = ? AND "at" = ? AND "id" = ? AND "code" IS NULL"#
        );
        // Exact numbers aren't approximate.
        assert!(!approximate(&ty("numeric(12,2)", TypeCategory::Numeric)));
        assert!(!approximate(&ty("decimal(65,30)", TypeCategory::Numeric)));
        assert!(approximate(&ty("double unsigned", TypeCategory::Numeric)));
        assert!(approximate(&ty("float4", TypeCategory::Numeric)));
        assert!(!approximate(&ty("real", TypeCategory::Text)));
    }

    #[test]
    fn a_value_by_its_row_key() {
        let int = ty("integer", TypeCategory::Numeric);
        let (a, b) = (Value::text("7"), Value::text("x"));
        let text = ty("text", TypeCategory::Text);
        let key = [
            KeyPart {
                column: "id",
                ty: &int,
                value: &a,
            },
            KeyPart {
                column: "we\"ird",
                ty: &text,
                value: &b,
            },
        ];
        let q = value_query(
            &dialect(Product::Postgres),
            &TableRef::in_schema("public", "docs"),
            "body",
            &key,
        );
        assert_eq!(
            q.text,
            r#"SELECT "body" FROM "public"."docs" WHERE "id" = $1::text::integer AND "we""ird" = $2::text::text"#
        );
        assert_eq!(q.params, [a, b]);
    }
}
