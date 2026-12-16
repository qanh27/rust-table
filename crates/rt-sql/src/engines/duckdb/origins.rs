//! Where a query result's columns come from. DuckDB's API doesn't say, but
//! `json_serialize_sql` gives its own parse of the statement: a select of
//! one table's plain columns (or of `*`) names each column's table and
//! column. Anything else is left without origins, so read-only, as a
//! computed column is on any engine.

use rt_core::{ColumnOrigin, TableRef};
use serde_json::Value as Json;

/// The statement's parse, as JSON: bind the statement's text as `$1`.
pub const ORIGINS: &str = "SELECT json_serialize_sql($1)";

/// Each of `columns`' origin (the result's names, in order), from
/// [`ORIGINS`]' text. All `None` unless the statement is one plain
/// `SELECT` of one table's columns: no grouping, `DISTINCT`, CTE or set
/// operation, every item a column (or `*` alone).
pub fn parse_origins(json: &str, columns: &[String]) -> Vec<Option<ColumnOrigin>> {
    origins(json, columns).unwrap_or_else(|| vec![None; columns.len()])
}

fn origins(json: &str, columns: &[String]) -> Option<Vec<Option<ColumnOrigin>>> {
    let root: Json = serde_json::from_str(json).ok()?;
    if root.get("error")?.as_bool()? {
        return None;
    }
    let [statement] = root.get("statements")?.as_array()?.as_slice() else {
        return None;
    };
    let node = statement.get("node")?;
    let plain = node.get("type")?.as_str()? == "SELECT_NODE"
        && node.pointer("/cte_map/map")?.as_array()?.is_empty()
        && node.get("group_expressions")?.as_array()?.is_empty()
        && node.get("group_sets")?.as_array()?.is_empty()
        && node.get("aggregate_handling")?.as_str()? == "STANDARD_HANDLING"
        && node.get("having")?.is_null()
        && node.get("qualify")?.is_null()
        && node.get("modifiers")?.as_array()?.iter().all(|m| {
            matches!(
                m.get("type").and_then(Json::as_str),
                Some("ORDER_MODIFIER" | "LIMIT_MODIFIER")
            )
        });
    if !plain {
        return None;
    }
    let from = node.get("from_table")?;
    if from.get("type")?.as_str()? != "BASE_TABLE"
        || !from.get("column_name_alias")?.as_array()?.is_empty()
        || !from.get("sample")?.is_null()
        || !from.get("at_clause").is_none_or(Json::is_null)
    {
        return None;
    }
    let text = |key: &str| {
        from.get(key)
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let table = TableRef {
        database: text("catalog_name"),
        schema: text("schema_name"),
        name: text("table_name")?,
    };
    // How a column may be qualified: by the table's alias, else its name.
    let alias = text("alias");
    let qualifier = alias.as_deref().unwrap_or(&table.name);
    let origin = |column: &str| {
        Some(ColumnOrigin::Named {
            table: table.clone(),
            column: column.to_string(),
        })
    };
    let items = node.get("select_list")?.as_array()?;
    if let [star] = items.as_slice()
        && star.get("class")?.as_str()? == "STAR"
    {
        let bare = [
            "exclude_list",
            "replace_list",
            "rename_list",
            "qualified_exclude_list",
        ]
        .iter()
        .all(|k| {
            star.get(k)
                .and_then(Json::as_array)
                .is_none_or(Vec::is_empty)
        }) && !star.get("columns")?.as_bool()?
            && star.get("expr")?.is_null();
        let relation = star.get("relation_name")?.as_str()?;
        if !bare || !(relation.is_empty() || relation == qualifier) {
            return None;
        }
        return Some(columns.iter().map(|c| origin(c)).collect());
    }
    if items.len() != columns.len() {
        return None;
    }
    Some(
        items
            .iter()
            .map(|item| {
                if item.get("class")?.as_str()? != "COLUMN_REF" {
                    return None;
                }
                match item.get("column_names")?.as_array()?.as_slice() {
                    [c] => origin(c.as_str()?),
                    [q, c] if q.as_str()? == qualifier => origin(c.as_str()?),
                    _ => None,
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(schema: Option<&str>, name: &str) -> TableRef {
        TableRef {
            database: None,
            schema: schema.map(str::to_string),
            name: name.into(),
        }
    }

    fn named(t: &TableRef, c: &str) -> Option<ColumnOrigin> {
        Some(ColumnOrigin::Named {
            table: t.clone(),
            column: c.into(),
        })
    }

    fn select(list: &str, from: &str, extra: &str) -> String {
        format!(
            r#"{{"error":false,"statements":[{{"node":{{"type":"SELECT_NODE","modifiers":[{extra}],
            "cte_map":{{"map":[]}},"select_list":[{list}],"from_table":{from},
            "where_clause":null,"group_expressions":[],"group_sets":[],
            "aggregate_handling":"STANDARD_HANDLING","having":null,"sample":null,"qualify":null}},
            "named_param_map":[]}}]}}"#
        )
    }

    const RK_T: &str = r#"{"type":"BASE_TABLE","alias":"t","sample":null,"schema_name":"main",
        "table_name":"rk_t","column_name_alias":[],"catalog_name":"","at_clause":null}"#;

    fn col(names: &str) -> String {
        format!(
            r#"{{"class":"COLUMN_REF","type":"COLUMN_REF","alias":"x","column_names":[{names}]}}"#
        )
    }

    #[test]
    fn plain_columns_name_their_table() {
        let t = table(Some("main"), "rk_t");
        let json = select(&[col(r#""name""#), col(r#""t","id""#)].join(","), RK_T, "");
        let cols = ["name".to_string(), "x".to_string()];
        assert_eq!(
            parse_origins(&json, &cols),
            [named(&t, "name"), named(&t, "id")]
        );
        let star = r#"{"class":"STAR","relation_name":"","exclude_list":[],"replace_list":[],
            "columns":false,"expr":null,"qualified_exclude_list":[],"rename_list":[]}"#;
        assert_eq!(
            parse_origins(&select(star, RK_T, ""), &cols),
            [named(&t, "name"), named(&t, "x")]
        );
        let ordered = r#"{"type":"ORDER_MODIFIER","orders":[]}"#;
        assert_eq!(
            parse_origins(&select(&col(r#""id""#), RK_T, ordered), &cols[..1]),
            [named(&t, "id")]
        );
    }

    #[test]
    fn anything_else_has_none() {
        let cols = ["a".to_string(), "b".to_string()];
        let none = vec![None, None];
        let expr = r#"{"class":"FUNCTION","type":"FUNCTION"}"#;
        let mixed = select(&[col(r#""id""#), expr.to_string()].join(","), RK_T, "");
        assert_eq!(
            parse_origins(&mixed, &cols),
            [named(&table(Some("main"), "rk_t"), "id"), None]
        );
        let other = select(&[col(r#""u","id""#), col(r#""id""#)].join(","), RK_T, "");
        assert_eq!(
            parse_origins(&other, &cols)[0],
            None,
            "another table's alias"
        );
        let distinct = r#"{"type":"DISTINCT_MODIFIER"}"#;
        assert_eq!(
            parse_origins(
                &select(&[col(r#""a""#), col(r#""b""#)].join(","), RK_T, distinct),
                &cols
            ),
            none
        );
        let join = r#"{"type":"JOIN","alias":""}"#;
        assert_eq!(
            parse_origins(
                &select(&[col(r#""a""#), col(r#""b""#)].join(","), join, ""),
                &cols
            ),
            none
        );
        assert_eq!(parse_origins(r#"{"error":true}"#, &cols), none);
        assert_eq!(parse_origins("not json", &cols), none);
    }
}
