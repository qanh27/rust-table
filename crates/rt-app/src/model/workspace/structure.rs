//! The Structure view's sections: a table's
//! schema as read-only grids, one per section.

use rt_core::{Access, Identity, TableSchema, Value};

use crate::components::data_grid::GridData;
use crate::model::grid::GridColumn;

/// One section: its group label and its rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub data: GridData,
}

/// COLUMNS, INDEXES, FOREIGN KEYS, CONSTRAINTS and TRIGGERS of `s`.
pub fn sections(s: &TableSchema) -> Vec<Section> {
    let in_key = |column: &str| {
        let mut keys = Vec::new();
        if s.primary_key.iter().flatten().any(|c| c == column) {
            keys.push("PRIMARY");
        }
        if s.unique_keys
            .iter()
            .any(|k| k.columns.iter().any(|c| c == column))
        {
            keys.push("UNIQUE");
        }
        if s.foreign_keys
            .iter()
            .any(|k| k.columns.iter().any(|c| c == column))
        {
            keys.push("FOREIGN");
        }
        keys.join(", ")
    };
    let columns = s
        .columns
        .iter()
        .map(|c| {
            let default = match (c.identity, c.generated) {
                (Some(Identity::Always), _) => Some("always identity".to_string()),
                (Some(Identity::ByDefault), _) => Some("identity".to_string()),
                (None, true) => Some(format!("generated: {}", c.default.as_deref().unwrap_or(""))),
                (None, false) => c.default.clone(),
            };
            vec![
                text(&c.name),
                text(&c.ty.engine_name),
                text(if c.nullable { "NULL" } else { "NOT NULL" }),
                opt(default.as_deref()),
                text(&in_key(&c.name)),
                opt(c.comment.as_deref()),
            ]
        })
        .collect();
    let indexes = s
        .indexes
        .iter()
        .map(|i| {
            vec![
                text(&i.name),
                text(&i.columns.join(", ")),
                text(if i.unique { "UNIQUE" } else { "" }),
                opt(i.method.as_deref()),
                opt(i.predicate.as_deref()),
            ]
        })
        .collect();
    let foreign_keys = s
        .foreign_keys
        .iter()
        .map(|k| {
            vec![
                opt(k.name.as_deref()),
                text(&k.columns.join(", ")),
                text(&format!(
                    "{} ({})",
                    k.references.name,
                    k.referenced_columns.join(", ")
                )),
                opt(k.on_update.as_deref()),
                opt(k.on_delete.as_deref()),
            ]
        })
        .collect();
    let mut constraints: Vec<Vec<Value>> = Vec::new();
    if let Some(pk) = &s.primary_key {
        constraints.push(vec![
            opt(s.primary_key_name.as_deref()),
            text("PRIMARY KEY"),
            text(&pk.join(", ")),
        ]);
    }
    for k in &s.unique_keys {
        constraints.push(vec![
            opt(k.name.as_deref()),
            text("UNIQUE"),
            text(&k.columns.join(", ")),
        ]);
    }
    for c in &s.checks {
        constraints.push(vec![
            opt(c.name.as_deref()),
            text("CHECK"),
            text(&c.expression),
        ]);
    }
    let triggers = s
        .triggers
        .iter()
        .map(|t| vec![text(&t.name), text(&t.timing), text(&t.events.join(" OR "))])
        .collect();
    vec![
        section(
            "COLUMNS",
            &["name", "type", "nullable", "default", "key", "comment"],
            columns,
        ),
        section(
            "INDEXES",
            &["name", "columns", "unique", "method", "condition"],
            indexes,
        ),
        section(
            "FOREIGN KEYS",
            &["name", "columns", "references", "on update", "on delete"],
            foreign_keys,
        ),
        section("CONSTRAINTS", &["name", "type", "definition"], constraints),
        section("TRIGGERS", &["name", "timing", "event"], triggers),
    ]
}

/// YOUR ACCESS (each privilege, allowed or not, and how) and the row
/// policies that apply to the user.
pub fn access_sections(a: &Access) -> Vec<Section> {
    let rights = a
        .rights
        .iter()
        .map(|r| {
            vec![
                text(r.privilege.name()),
                text(if r.allowed() { "yes" } else { "no" }),
                opt(r.how.as_deref()),
                opt(r.columns.as_ref().map(|c| c.join(", ")).as_deref()),
            ]
        })
        .collect();
    let mut out = vec![section(
        "YOUR ACCESS",
        &["privilege", "allowed", "how", "only on columns"],
        rights,
    )];
    if !a.policies.is_empty() {
        let policies = a
            .policies
            .iter()
            .map(|p| {
                vec![
                    text(&p.name),
                    text(&p.command),
                    text(if p.permissive {
                        "permissive"
                    } else {
                        "restrictive"
                    }),
                    text(&p.roles.join(", ")),
                    opt(p.using.as_deref()),
                    opt(p.check.as_deref()),
                ]
            })
            .collect();
        out.push(section(
            "ROW POLICIES",
            &["name", "command", "kind", "roles", "using", "with check"],
            policies,
        ));
    }
    out
}

/// YOUR ACCESS for a SQLite file: what its permissions let this app do.
pub fn file_section(readable: bool, writable: bool) -> Section {
    let yes = |b: bool| text(if b { "yes" } else { "no" });
    section(
        "YOUR ACCESS",
        &["access", "allowed", "how"],
        vec![
            vec![text("read"), yes(readable), text("the file's permissions")],
            vec![text("write"), yes(writable), text("the file's permissions")],
        ],
    )
}

fn section(title: &'static str, names: &[&str], rows: Vec<Vec<Value>>) -> Section {
    let columns = names.iter().map(|n| GridColumn::text(n)).collect();
    Section {
        title,
        data: GridData { columns, rows },
    }
}

fn text(s: &str) -> Value {
    Value::text(s)
}

fn opt(s: Option<&str>) -> Value {
    s.map_or(Value::Null, Value::text)
}

#[cfg(test)]
mod tests {
    use rt_core::{
        Check, Column, ColumnType, ForeignKey, Index, TableKind, TableRef, Trigger, TypeCategory,
        UniqueKey,
    };

    use super::*;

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

    fn texts(s: &Section) -> Vec<Vec<Option<String>>> {
        s.data
            .rows
            .iter()
            .map(|r| r.iter().map(|v| v.as_text().map(str::to_string)).collect())
            .collect()
    }

    fn t(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn every_part_of_a_table_has_its_row() {
        let mut id = col("id", "bigint", false);
        id.identity = Some(Identity::Always);
        let mut total = col("total", "numeric", true);
        total.generated = true;
        total.default = Some("price * qty".into());
        let mut code = col("code", "text", false);
        code.default = Some("'x'::text".into());
        code.comment = Some("Short code".into());
        let s = TableSchema {
            table: TableRef::new("orders"),
            kind: TableKind::Table,
            columns: vec![id, total, code, col("parent", "bigint", true)],
            primary_key: Some(vec!["id".into()]),
            primary_key_name: Some("orders_pkey".into()),
            unique_keys: vec![UniqueKey {
                name: Some("orders_code_key".into()),
                columns: vec!["code".into(), "parent".into()],
            }],
            indexes: vec![Index {
                name: "orders_live".into(),
                columns: vec!["lower(code)".into(), "id DESC".into()],
                key: None,
                unique: true,
                method: Some("btree".into()),
                predicate: Some("total > 0".into()),
            }],
            foreign_keys: vec![ForeignKey {
                name: None,
                columns: vec!["parent".into()],
                references: TableRef::new("orders"),
                referenced_columns: vec!["id".into()],
                on_update: None,
                on_delete: Some("CASCADE".into()),
            }],
            checks: vec![Check {
                name: Some("total_positive".into()),
                expression: "total >= 0".into(),
            }],
            exclusions: vec![],
            comment: None,
            triggers: vec![Trigger {
                name: "touch".into(),
                timing: "BEFORE".into(),
                events: vec!["INSERT".into(), "UPDATE".into()],
            }],
        };
        let all = sections(&s);
        let titles: Vec<_> = all.iter().map(|s| s.title).collect();
        assert_eq!(
            titles,
            [
                "COLUMNS",
                "INDEXES",
                "FOREIGN KEYS",
                "CONSTRAINTS",
                "TRIGGERS"
            ]
        );
        assert_eq!(
            texts(&all[0]),
            [
                vec![
                    t("id"),
                    t("bigint"),
                    t("NOT NULL"),
                    t("always identity"),
                    t("PRIMARY"),
                    None
                ],
                vec![
                    t("total"),
                    t("numeric"),
                    t("NULL"),
                    t("generated: price * qty"),
                    t(""),
                    None
                ],
                vec![
                    t("code"),
                    t("text"),
                    t("NOT NULL"),
                    t("'x'::text"),
                    t("UNIQUE"),
                    t("Short code")
                ],
                vec![
                    t("parent"),
                    t("bigint"),
                    t("NULL"),
                    None,
                    t("UNIQUE, FOREIGN"),
                    None
                ],
            ]
        );
        assert_eq!(
            texts(&all[1]),
            [vec![
                t("orders_live"),
                t("lower(code), id DESC"),
                t("UNIQUE"),
                t("btree"),
                t("total > 0")
            ]]
        );
        assert_eq!(
            texts(&all[2]),
            [vec![
                None,
                t("parent"),
                t("orders (id)"),
                None,
                t("CASCADE")
            ]]
        );
        assert_eq!(
            texts(&all[3]),
            [
                vec![t("orders_pkey"), t("PRIMARY KEY"), t("id")],
                vec![t("orders_code_key"), t("UNIQUE"), t("code, parent")],
                vec![t("total_positive"), t("CHECK"), t("total >= 0")],
            ]
        );
        assert_eq!(
            texts(&all[4]),
            [vec![t("touch"), t("BEFORE"), t("INSERT OR UPDATE")]]
        );
        // Every row has a cell per column.
        for s in &all {
            assert!(s.data.rows.iter().all(|r| r.len() == s.data.columns.len()));
        }
    }
}
