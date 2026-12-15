//! Row keys: which columns identify one row, so an edit can change exactly that
//! row. A table without one is read-only, with the reason shown to the user.

use serde::{Deserialize, Serialize};

use crate::schema::{
    Column, ColumnMeta, ColumnOrigin, ResolvedOrigin, TableKind, TableRef, TableSchema,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKey {
    /// Column names in key order.
    Columns(Vec<String>),
    None(ReadOnlyReason),
}

/// Why a table's rows can't be edited. The UI turns it into copy from `DESIGN.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadOnlyReason {
    /// No primary key and no unique key at all.
    NoKey,
    /// Only unique keys with a nullable column: two rows may both hold NULL.
    NullableUniqueOnly,
    View,
    MaterializedView,
    /// A query result: a column isn't a table's column (an expression, a
    /// literal, an aggregate), or the server doesn't say whose it is.
    Expression,
    /// A query result: its columns come from more than one table.
    Join,
    /// A query result: the same column is in it twice.
    RepeatedColumn,
    /// A query result: the table's key columns aren't all in it.
    KeyNotSelected,
    /// A query result of `UNION`, `INTERSECT` or `EXCEPT`: its rows may
    /// come from different tables.
    SetOperation,
    /// A query result read from a CTE (`WITH`) or a subquery in `FROM`.
    Derived,
}

/// A result column's table and column, `None` when it isn't a table's
/// column (an expression, or the server doesn't say).
pub type Origin = Option<(TableRef, String)>;

/// Where each column of a query result comes from, by name: the driver's
/// `origin`, with Postgres's OIDs looked up in `resolved`
/// (`CatalogRequest::Origins`). `None`: not a table's column.
pub fn result_origins(columns: &[ColumnMeta], resolved: &[ResolvedOrigin]) -> Vec<Origin> {
    columns
        .iter()
        .map(|c| match &c.origin {
            None => None,
            Some(ColumnOrigin::Named { table, column }) => Some((table.clone(), column.clone())),
            Some(ColumnOrigin::PgAttribute { table_oid, attnum }) => resolved
                .iter()
                .find(|r| r.table_oid == *table_oid && r.attnum == *attnum)
                .map(|r| (r.table.clone(), r.column.clone())),
        })
        .collect()
}

/// The one table a query result's columns all come from (M3-01), whose
/// structure `result_key` then needs.
pub fn result_table(origins: &[Origin]) -> Result<&TableRef, ReadOnlyReason> {
    let mut table = None;
    for origin in origins {
        let (t, _) = origin.as_ref().ok_or(ReadOnlyReason::Expression)?;
        match table {
            None => table = Some(t),
            Some(seen) if seen != t => return Err(ReadOnlyReason::Join),
            Some(_) => {}
        }
    }
    table.ok_or(ReadOnlyReason::Expression)
}

/// How a query result's rows are edited: through its table's row key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultKey {
    /// The key's columns, as positions in the result, in key order.
    pub key: Vec<usize>,
    /// Each result column as the table's column, in result order: what
    /// `change_set_sql` takes.
    pub columns: Vec<Column>,
}

/// A query result is editable only when every column is a column of one
/// table (`result_table`), none twice, and that table's row key
/// (`RowKey::for_table`) is all in the result (M3-01).
pub fn result_key(origins: &[Origin], schema: &TableSchema) -> Result<ResultKey, ReadOnlyReason> {
    let table = result_table(origins)?;
    if *table != schema.table {
        return Err(ReadOnlyReason::Join);
    }
    let names: Vec<&str> = origins.iter().flatten().map(|(_, c)| c.as_str()).collect();
    if names
        .iter()
        .enumerate()
        .any(|(i, n)| names[..i].contains(n))
    {
        return Err(ReadOnlyReason::RepeatedColumn);
    }
    let key_names = match RowKey::for_table(schema) {
        RowKey::Columns(k) => k,
        RowKey::None(reason) => return Err(reason),
    };
    let key = key_names
        .iter()
        .map(|k| names.iter().position(|n| n == k))
        .collect::<Option<Vec<usize>>>()
        .ok_or(ReadOnlyReason::KeyNotSelected)?;
    let columns = names
        .iter()
        .map(|n| schema.column(n).cloned())
        .collect::<Option<Vec<Column>>>()
        .ok_or(ReadOnlyReason::Expression)?;
    Ok(ResultKey { key, columns })
}

impl RowKey {
    /// The primary key; else the shortest unique key (constraint, or full unique
    /// index on plain columns) whose columns are all NOT NULL; else none.
    pub fn for_table(schema: &TableSchema) -> RowKey {
        match schema.kind {
            TableKind::View => return RowKey::None(ReadOnlyReason::View),
            TableKind::MaterializedView => {
                return RowKey::None(ReadOnlyReason::MaterializedView);
            }
            TableKind::Table => {}
        }
        if let Some(pk) = schema.primary_key.as_ref().filter(|pk| !pk.is_empty()) {
            return RowKey::Columns(pk.clone());
        }
        let constraints = schema.unique_keys.iter().map(|k| &k.columns);
        // A partial index is unique only within its predicate; an expression
        // index names no column we could compare.
        let indexes = schema
            .indexes
            .iter()
            .filter(|i| i.unique && i.predicate.is_none())
            .filter_map(|i| i.key.as_ref());
        let candidates: Vec<&Vec<String>> = constraints
            .chain(indexes)
            .filter(|cols| !cols.is_empty() && cols.iter().all(|c| schema.column(c).is_some()))
            .collect();
        let not_null = |cols: &[String]| {
            cols.iter()
                .all(|c| schema.column(c).is_some_and(|col| !col.nullable))
        };
        match candidates
            .iter()
            .copied()
            .filter(|cols| not_null(cols))
            .min_by_key(|cols| cols.len())
        {
            Some(cols) => RowKey::Columns(cols.clone()),
            None if candidates.is_empty() => RowKey::None(ReadOnlyReason::NoKey),
            None => RowKey::None(ReadOnlyReason::NullableUniqueOnly),
        }
    }

    pub fn columns(&self) -> Option<&[String]> {
        match self {
            RowKey::Columns(c) => Some(c),
            RowKey::None(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Column, ColumnType, Index, TableRef, TypeCategory, UniqueKey};

    fn col(name: &str, nullable: bool) -> Column {
        Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            nullable,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        }
    }

    fn table(name: &str, columns: Vec<Column>) -> TableSchema {
        TableSchema {
            table: TableRef::new(name),
            kind: TableKind::Table,
            columns,
            primary_key: None,
            primary_key_name: None,
            unique_keys: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            checks: vec![],
            exclusions: vec![],
            comment: None,
            triggers: vec![],
        }
    }

    fn unique(cols: &[&str]) -> UniqueKey {
        UniqueKey {
            name: None,
            columns: cols.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn unique_index(cols: &[&str], predicate: Option<&str>) -> Index {
        Index {
            name: "i".into(),
            columns: cols.iter().map(|c| format!("{c:?} DESC")).collect(),
            key: Some(cols.iter().map(|c| c.to_string()).collect()),
            unique: true,
            method: None,
            predicate: predicate.map(Into::into),
        }
    }

    fn keys(cols: &[&str]) -> RowKey {
        RowKey::Columns(cols.iter().map(|c| c.to_string()).collect())
    }

    /// The shapes in tests/fixtures/*/keys.sql, plus index cases.
    #[test]
    fn row_key_per_table_shape() {
        let mut k_pk = table("k_pk", vec![col("id", false), col("name", false)]);
        k_pk.primary_key = Some(vec!["id".into()]);

        let mut k_composite = table(
            "k_composite",
            vec![col("a", false), col("b", false), col("v", true)],
        );
        k_composite.primary_key = Some(vec!["a".into(), "b".into()]);

        let mut k_unique_notnull =
            table("k_unique_notnull", vec![col("code", false), col("v", true)]);
        k_unique_notnull.unique_keys = vec![unique(&["code"])];

        let mut k_unique_nullable =
            table("k_unique_nullable", vec![col("code", true), col("v", true)]);
        k_unique_nullable.unique_keys = vec![unique(&["code"])];

        let k_none = table("k_none", vec![col("v", true), col("n", true)]);

        let mut v_pk = table("v_pk", vec![col("id", true), col("name", true)]);
        v_pk.kind = TableKind::View;

        let mut mv = table("mv", vec![col("id", false)]);
        mv.kind = TableKind::MaterializedView;
        mv.unique_keys = vec![unique(&["id"])];

        // PK wins over a shorter unique key.
        let mut pk_and_unique = table("t", vec![col("a", false), col("b", false), col("c", false)]);
        pk_and_unique.primary_key = Some(vec!["a".into(), "b".into()]);
        pk_and_unique.unique_keys = vec![unique(&["c"])];

        // Shortest non-null unique key; nullable ones skipped.
        let mut several = table(
            "t",
            vec![
                col("a", false),
                col("b", false),
                col("c", false),
                col("n", true),
            ],
        );
        several.unique_keys = vec![unique(&["n"]), unique(&["a", "b"]), unique(&["c"])];

        let mut by_index = table("t", vec![col("code", false)]);
        by_index.indexes = vec![unique_index(&["code"], None)];

        let mut partial_index = table("t", vec![col("code", false)]);
        partial_index.indexes = vec![unique_index(&["code"], Some("deleted_at IS NULL"))];

        let mut expression_index = table("t", vec![col("email", false)]);
        expression_index.indexes = vec![unique_index(&["lower(email)"], None)];

        let mut non_unique_index = table("t", vec![col("code", false)]);
        non_unique_index.indexes = vec![Index {
            unique: false,
            ..unique_index(&["code"], None)
        }];

        let mut empty_pk = table("t", vec![col("a", false)]);
        empty_pk.primary_key = Some(vec![]);

        let cases = [
            (k_pk, keys(&["id"])),
            (k_composite, keys(&["a", "b"])),
            (k_unique_notnull, keys(&["code"])),
            (
                k_unique_nullable,
                RowKey::None(ReadOnlyReason::NullableUniqueOnly),
            ),
            (k_none, RowKey::None(ReadOnlyReason::NoKey)),
            (v_pk, RowKey::None(ReadOnlyReason::View)),
            (mv, RowKey::None(ReadOnlyReason::MaterializedView)),
            (pk_and_unique, keys(&["a", "b"])),
            (several, keys(&["c"])),
            (by_index, keys(&["code"])),
            (partial_index, RowKey::None(ReadOnlyReason::NoKey)),
            (expression_index, RowKey::None(ReadOnlyReason::NoKey)),
            (non_unique_index, RowKey::None(ReadOnlyReason::NoKey)),
            (empty_pk, RowKey::None(ReadOnlyReason::NoKey)),
        ];
        for (i, (schema, expected)) in cases.iter().enumerate() {
            assert_eq!(
                &RowKey::for_table(schema),
                expected,
                "case {i}: {}",
                schema.table.name
            );
        }
    }

    #[test]
    fn columns_accessor() {
        assert_eq!(keys(&["id"]).columns(), Some(&["id".to_string()][..]));
        assert_eq!(RowKey::None(ReadOnlyReason::View).columns(), None);
    }

    fn from(table: &str, column: &str) -> Origin {
        Some((TableRef::new(table), column.into()))
    }

    /// M3-01: which query results are editable, and through which key.
    #[test]
    fn result_keys() {
        let mut t = table(
            "t",
            vec![col("id", false), col("name", true), col("n", true)],
        );
        t.primary_key = Some(vec!["id".into()]);
        let ok = |origins: &[Origin], schema: &TableSchema| result_key(origins, schema);
        // All from t, the key included (anywhere, under any alias).
        let r = ok(&[from("t", "name"), from("t", "id")], &t).unwrap();
        assert_eq!(r.key, [1]);
        assert_eq!(
            r.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["name", "id"]
        );
        use ReadOnlyReason::*;
        let cases: Vec<(Vec<Origin>, ReadOnlyReason)> = vec![
            (vec![from("t", "name"), from("t", "n")], KeyNotSelected),
            (vec![from("t", "id"), None], Expression),
            (vec![from("t", "id"), from("u", "id")], Join),
            (
                vec![from("t", "id"), from("t", "name"), from("t", "name")],
                RepeatedColumn,
            ),
            (vec![], Expression),
            // Named by its origin, it's another table than `t`.
            (vec![from("u", "id")], Join),
            // A column `t` doesn't have.
            (vec![from("t", "id"), from("t", "gone")], Expression),
        ];
        for (origins, want) in cases {
            assert_eq!(ok(&origins, &t), Err(want), "{origins:?}");
        }
        // The table's own reasons.
        let keyless = table("t", vec![col("id", false)]);
        assert_eq!(ok(&[from("t", "id")], &keyless), Err(NoKey));
        let mut view = table("t", vec![col("id", false)]);
        view.kind = TableKind::View;
        assert_eq!(ok(&[from("t", "id")], &view), Err(View));
        assert_eq!(
            result_table(&[from("t", "id"), from("t", "n")]),
            Ok(&TableRef::new("t"))
        );
    }

    #[test]
    fn postgres_origins_resolve_by_number() {
        let meta = |origin| ColumnMeta {
            name: "x".into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            origin,
            nullable: None,
        };
        let resolved = [ResolvedOrigin {
            table_oid: 7,
            attnum: 2,
            table: TableRef::in_schema("public", "t"),
            column: "name".into(),
        }];
        let columns = [
            meta(Some(ColumnOrigin::PgAttribute {
                table_oid: 7,
                attnum: 2,
            })),
            meta(Some(ColumnOrigin::PgAttribute {
                table_oid: 7,
                attnum: 3,
            })),
            meta(Some(ColumnOrigin::PgAttribute {
                table_oid: 8,
                attnum: 2,
            })),
            meta(Some(ColumnOrigin::Named {
                table: TableRef::new("u"),
                column: "id".into(),
            })),
            meta(None),
        ];
        assert_eq!(
            result_origins(&columns, &resolved),
            [
                Some((TableRef::in_schema("public", "t"), "name".into())),
                None,
                None,
                from("u", "id"),
                None,
            ]
        );
    }
}
