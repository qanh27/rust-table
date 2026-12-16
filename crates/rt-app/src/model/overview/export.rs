//! The map as text other tools draw: Mermaid's `erDiagram` and DBML. Both
//! list each table with its keys in use, then each declared or inferred
//! key as a relationship; views are left out (neither format has them).

use super::graph::{EdgeKind, Graph, NodeKind};

/// A name Mermaid takes bare: letters, digits, `_` and `-`; anything else
/// becomes `_`.
fn mermaid_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A DBML name, quoted when it isn't a plain word.
fn dbml_name(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

pub fn mermaid(g: &Graph) -> String {
    let mut out = String::from("erDiagram\n");
    for n in g.nodes.iter().filter(|n| n.kind == NodeKind::Table) {
        out += &format!("  {} {{\n", mermaid_name(&n.label()));
        for k in &n.keys {
            let mark = match (k.primary, k.foreign) {
                (true, true) => " PK, FK",
                (true, false) => " PK",
                (false, true) => " FK",
                _ => "",
            };
            out += &format!("    key {}{mark}\n", mermaid_name(&k.name));
        }
        out += "  }\n";
    }
    for e in g.edges.iter().filter(|e| e.kind != EdgeKind::View) {
        // Parent side: exactly one; child side: zero or one, or many.
        let child = if e.one_to_one { "|o" } else { "}o" };
        let parent = if e.optional { "o|" } else { "||" };
        let link = if e.kind == EdgeKind::Inferred {
            ".."
        } else {
            "--"
        };
        out += &format!(
            "  {} {child}{link}{parent} {} : \"{}\"\n",
            mermaid_name(&g.nodes[e.from].label()),
            mermaid_name(&g.nodes[e.to].label()),
            e.columns.join(", ").replace('"', "'")
        );
    }
    out
}

pub fn dbml(g: &Graph) -> String {
    let mut out = String::new();
    for n in g.nodes.iter().filter(|n| n.kind == NodeKind::Table) {
        let name = match &n.schema {
            Some(s) => format!("{}.{}", dbml_name(s), dbml_name(&n.name)),
            None => dbml_name(&n.name),
        };
        out += &format!("Table {name} {{\n");
        for k in &n.keys {
            out += &format!(
                "  {} key{}\n",
                dbml_name(&k.name),
                if k.primary { " [pk]" } else { "" }
            );
        }
        out += "}\n\n";
    }
    let column = |node: usize, columns: &[String]| {
        let n = &g.nodes[node];
        let table = match &n.schema {
            Some(s) => format!("{}.{}", dbml_name(s), dbml_name(&n.name)),
            None => dbml_name(&n.name),
        };
        match columns {
            [one] => format!("{table}.{}", dbml_name(one)),
            many => format!(
                "{table}.({})",
                many.iter()
                    .map(|c| dbml_name(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    };
    for e in g.edges.iter().filter(|e| e.kind != EdgeKind::View) {
        let kind = if e.one_to_one { "-" } else { ">" };
        let mut settings = Vec::new();
        if let Some(a) = &e.on_delete {
            settings.push(format!("delete: {}", a.to_ascii_lowercase()));
        }
        if let Some(a) = &e.on_update {
            settings.push(format!("update: {}", a.to_ascii_lowercase()));
        }
        let note = if e.kind == EdgeKind::Inferred {
            " // inferred from the column name"
        } else {
            ""
        };
        out += &format!(
            "Ref: {} {kind} {}{}{note}\n",
            column(e.from, &e.columns),
            column(e.to, &e.referenced),
            if settings.is_empty() {
                String::new()
            } else {
                format!(" [{}]", settings.join(", "))
            }
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::graph::tests::shop;
    use super::*;

    #[test]
    fn mermaid_and_dbml() {
        let g = shop();
        let m = mermaid(&g);
        assert!(m.starts_with("erDiagram\n"));
        assert!(
            m.contains("  orders }o--|| customers : \"customer_id\"\n"),
            "{m}"
        );
        assert!(m.contains("    key id PK\n"));
        assert!(!m.contains("order_totals"), "views are left out");
        let d = dbml(&g);
        assert!(d.contains("Table customers {\n  id key [pk]\n}\n"), "{d}");
        assert!(
            d.contains("Ref: orders.customer_id > customers.id [delete: cascade]\n"),
            "{d}"
        );
        assert_eq!(dbml_name("with space"), "\"with space\"");
        assert_eq!(mermaid_name("a.b c"), "a_b_c");
    }
}
