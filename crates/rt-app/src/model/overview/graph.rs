//! The overview's graph: tables and views as nodes, foreign keys, view
//! sources and inferred links as edges. Built once per catalog answer;
//! the layout, the map and the review sheet's notes all read it.

use std::collections::{HashMap, HashSet, VecDeque};

use rt_core::{DbObject, IdColumn, ObjectKind, Relations, TableKeys, TableRef};

/// A node's name within the database: its schema (Postgres) and name.
pub type Name = (Option<String>, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Table,
    View,
}

/// A key column a card lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyColumn {
    pub name: String,
    /// In the primary key.
    pub primary: bool,
    /// In a foreign key of this table.
    pub foreign: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub schema: Option<String>,
    pub name: String,
    pub kind: NodeKind,
    pub rows: Option<u64>,
    /// The keys in use: the primary key, then every column in a foreign
    /// key either way, in that order without repeats.
    pub keys: Vec<KeyColumn>,
}

impl Node {
    /// `schema.name`, or the name alone where there are no schemas.
    pub fn label(&self) -> String {
        match &self.schema {
            Some(s) => format!("{s}.{}", self.name),
            None => self.name.clone(),
        }
    }

    pub fn key(&self) -> Name {
        (self.schema.clone(), self.name.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// A declared foreign key.
    Foreign,
    /// A view reads the table.
    View,
    /// A column named like `customer_id` whose type matches `customers`'
    /// key: off unless asked for, never mixed up with a declared key.
    Inferred,
}

/// From the referencing table (or the view) to the referenced table (or
/// the table the view reads).
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub referenced: Vec<String>,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
    /// The columns are also a key of `from`: at most one row each side.
    pub one_to_one: bool,
    /// Some column allows NULL: a row may have no parent.
    pub optional: bool,
    /// Some index of `from` starts with the columns.
    pub indexed: bool,
}

impl Edge {
    pub fn cascades(&self) -> bool {
        self.on_delete.as_deref() == Some("CASCADE")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    by_name: HashMap<Name, usize>,
}

impl Graph {
    /// The tables and views of `objects` (in their order), linked by
    /// `relations`. A key or view source naming an object not listed (in
    /// another database, or a CTE read from a view's SQL) is left out.
    pub fn build(objects: &[DbObject], relations: &Relations) -> Graph {
        let mut g = Graph::default();
        for o in objects {
            let kind = match o.kind {
                ObjectKind::Table => NodeKind::Table,
                ObjectKind::View | ObjectKind::MaterializedView => NodeKind::View,
                _ => continue,
            };
            let key = (o.schema.clone(), o.name.clone());
            if g.by_name.contains_key(&key) {
                continue;
            }
            g.by_name.insert(key, g.nodes.len());
            g.nodes.push(Node {
                schema: o.schema.clone(),
                name: o.name.clone(),
                kind,
                rows: o.estimated_rows,
                keys: Vec::new(),
            });
        }
        let keys: HashMap<Name, &TableKeys> = relations
            .tables
            .iter()
            .map(|t| (name_of(&t.table), t))
            .collect();
        for t in &relations.tables {
            let Some(from) = g.find(&name_of(&t.table)) else {
                continue;
            };
            for f in &t.foreign_keys {
                let Some(to) = g.find(&name_of(&f.references)) else {
                    continue;
                };
                g.edges.push(Edge {
                    from,
                    to,
                    kind: EdgeKind::Foreign,
                    name: f.name.clone(),
                    columns: f.columns.clone(),
                    referenced: f.referenced_columns.clone(),
                    on_delete: f.on_delete.clone(),
                    on_update: f.on_update.clone(),
                    one_to_one: t.is_unique(&f.columns),
                    optional: f.columns.iter().any(|c| t.nullable.contains(c)),
                    indexed: t.is_indexed(&f.columns),
                });
            }
        }
        for v in &relations.views {
            let Some(from) = g.find(&name_of(&v.view)) else {
                continue;
            };
            for t in &v.tables {
                // Unqualified in the view's SQL: the view's own schema.
                let name = match name_of(t) {
                    (None, n) if v.view.schema.is_some() => (v.view.schema.clone(), n),
                    other => other,
                };
                if let Some(to) = g.find(&name).filter(|&to| to != from) {
                    g.edges.push(Edge {
                        from,
                        to,
                        kind: EdgeKind::View,
                        name: None,
                        columns: Vec::new(),
                        referenced: Vec::new(),
                        on_delete: None,
                        on_update: None,
                        one_to_one: false,
                        optional: false,
                        indexed: true,
                    });
                }
            }
        }
        g.fill_keys(&keys);
        g
    }

    /// Adds inferred links: a column `<name>_id` or `<name>Id` (`name` as
    /// a table, singular or plural) whose type matches that table's
    /// one-column primary key, where no declared key covers the column.
    pub fn infer(&mut self, columns: &[IdColumn], relations: &Relations) {
        let keys: HashMap<Name, &TableKeys> = relations
            .tables
            .iter()
            .map(|t| (name_of(&t.table), t))
            .collect();
        let types: HashMap<(Name, &str), &str> = columns
            .iter()
            .map(|c| ((name_of(&c.table), c.column.as_str()), c.ty.as_str()))
            .collect();
        let declared: HashSet<(usize, &str)> = self
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Foreign)
            .flat_map(|e| e.columns.iter().map(move |c| (e.from, c.as_str())))
            .collect();
        let mut found = Vec::new();
        for c in columns {
            let Some(from) = self.find(&name_of(&c.table)) else {
                continue;
            };
            if declared.contains(&(from, c.column.as_str())) {
                continue;
            }
            let Some(stem) = id_stem(&c.column) else {
                continue;
            };
            let schema = self.nodes[from].schema.clone();
            let Some(to) = candidates(&stem)
                .into_iter()
                .find_map(|n| self.find_folded(&schema, &n))
                .filter(|&to| to != from && self.nodes[to].kind == NodeKind::Table)
            else {
                continue;
            };
            let target = self.nodes[to].key();
            let Some(pk) = keys
                .get(&target)
                .and_then(|k| k.primary_key.as_ref())
                .filter(|pk| pk.len() == 1)
            else {
                continue;
            };
            let same_type = types
                .get(&(target.clone(), pk[0].as_str()))
                .is_some_and(|t| *t == c.ty);
            if !same_type {
                continue;
            }
            let from_keys = keys.get(&self.nodes[from].key());
            found.push(Edge {
                from,
                to,
                kind: EdgeKind::Inferred,
                name: None,
                columns: vec![c.column.clone()],
                referenced: pk.clone(),
                on_delete: None,
                on_update: None,
                one_to_one: from_keys.is_some_and(|k| k.is_unique(std::slice::from_ref(&c.column))),
                optional: true,
                indexed: from_keys.is_some_and(|k| k.is_indexed(std::slice::from_ref(&c.column))),
            });
        }
        self.edges.extend(found);
        self.fill_keys(&keys);
    }

    /// Each node's keys in use, from its primary key and the edges.
    fn fill_keys(&mut self, keys: &HashMap<Name, &TableKeys>) {
        for (i, n) in self.nodes.iter_mut().enumerate() {
            let mut list: Vec<KeyColumn> = Vec::new();
            let mut add = |name: &str, primary: bool, foreign: bool| match list
                .iter_mut()
                .find(|k| k.name == name)
            {
                Some(k) => {
                    k.primary |= primary;
                    k.foreign |= foreign;
                }
                None => list.push(KeyColumn {
                    name: name.to_string(),
                    primary,
                    foreign,
                }),
            };
            if let Some(pk) = keys.get(&n.key()).and_then(|k| k.primary_key.as_ref()) {
                for c in pk {
                    add(c, true, false);
                }
            }
            for e in &self.edges {
                if e.from == i && e.kind != EdgeKind::View {
                    for c in &e.columns {
                        add(c, false, true);
                    }
                }
                if e.to == i && e.kind != EdgeKind::View {
                    for c in &e.referenced {
                        add(c, false, false);
                    }
                }
            }
            n.keys = list;
        }
    }

    pub fn find(&self, name: &Name) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// By name in `schema`, ignoring case (inferred links).
    fn find_folded(&self, schema: &Option<String>, name: &str) -> Option<usize> {
        self.find(&(schema.clone(), name.to_string())).or_else(|| {
            self.nodes
                .iter()
                .position(|n| &n.schema == schema && n.name.eq_ignore_ascii_case(name))
        })
    }

    /// Edges touching `node`, either way.
    pub fn edges_of(&self, node: usize) -> impl Iterator<Item = (usize, &Edge)> {
        self.edges
            .iter()
            .enumerate()
            .filter(move |(_, e)| e.from == node || e.to == node)
    }

    /// How many edges point at each node (views' included).
    pub fn in_degrees(&self) -> Vec<usize> {
        let mut d = vec![0; self.nodes.len()];
        for e in &self.edges {
            d[e.to] += 1;
        }
        d
    }

    /// `node` and every node within `hops` edges of it, either way.
    pub fn neighbourhood(&self, node: usize, hops: usize) -> Vec<usize> {
        let adjacent = self.adjacency(|_| true);
        let mut seen = vec![false; self.nodes.len()];
        let mut out = vec![node];
        seen[node] = true;
        let mut frontier = vec![node];
        for _ in 0..hops {
            let mut next = Vec::new();
            for n in frontier {
                for &(m, _) in &adjacent[n] {
                    if !seen[m] {
                        seen[m] = true;
                        out.push(m);
                        next.push(m);
                    }
                }
            }
            frontier = next;
        }
        out.sort_unstable();
        out
    }

    /// The graph of `keep` (node indexes, sorted) and the edges between
    /// them, with each kept node's index in `self`.
    pub fn subset(&self, keep: &[usize]) -> (Graph, Vec<usize>) {
        let mut at = vec![usize::MAX; self.nodes.len()];
        let mut g = Graph::default();
        for &i in keep {
            at[i] = g.nodes.len();
            g.by_name.insert(self.nodes[i].key(), g.nodes.len());
            g.nodes.push(self.nodes[i].clone());
        }
        for e in &self.edges {
            if at[e.from] != usize::MAX && at[e.to] != usize::MAX {
                g.edges.push(Edge {
                    from: at[e.from],
                    to: at[e.to],
                    ..e.clone()
                });
            }
        }
        (g, keep.to_vec())
    }

    /// Each node's neighbours with the edge, either way, over the edges
    /// `keep` accepts.
    fn adjacency(&self, keep: impl Fn(&Edge) -> bool) -> Vec<Vec<(usize, usize)>> {
        let mut a = vec![Vec::new(); self.nodes.len()];
        for (i, e) in self.edges.iter().enumerate() {
            if keep(e) && e.from != e.to {
                a[e.from].push((e.to, i));
                a[e.to].push((e.from, i));
            }
        }
        a
    }

    /// The shortest chains of keys (declared and inferred, not views)
    /// from `a` to `b`, as edge indexes in order: every chain of the least
    /// length, at most `limit`. Empty when they don't connect.
    pub fn join_paths(&self, a: usize, b: usize, limit: usize) -> Vec<Vec<usize>> {
        if a == b {
            return Vec::new();
        }
        let adjacent = self.adjacency(|e| e.kind != EdgeKind::View);
        // Breadth first, keeping every parent at the least distance.
        let mut dist = vec![usize::MAX; self.nodes.len()];
        let mut parents: Vec<Vec<(usize, usize)>> = vec![Vec::new(); self.nodes.len()];
        dist[a] = 0;
        let mut queue = VecDeque::from([a]);
        while let Some(n) = queue.pop_front() {
            if n == b {
                continue;
            }
            for &(m, e) in &adjacent[n] {
                if dist[m] == usize::MAX {
                    dist[m] = dist[n] + 1;
                    queue.push_back(m);
                }
                if dist[m] == dist[n] + 1 && !parents[m].contains(&(n, e)) {
                    parents[m].push((n, e));
                }
            }
        }
        if dist[b] == usize::MAX {
            return Vec::new();
        }
        // Back from `b`, every way, up to `limit` chains.
        let mut out = Vec::new();
        let mut stack = vec![(b, Vec::new())];
        while let Some((n, chain)) = stack.pop() {
            if n == a {
                let mut chain: Vec<usize> = chain;
                chain.reverse();
                out.push(chain);
                if out.len() >= limit {
                    break;
                }
                continue;
            }
            for &(p, e) in parents[n].iter().rev() {
                let mut next = chain.clone();
                next.push(e);
                stack.push((p, next));
            }
        }
        out.sort();
        out
    }

    /// What an edge means, in words, for the side panel.
    pub fn meaning(&self, edge: usize) -> Vec<String> {
        let e = &self.edges[edge];
        let (from, to) = (&self.nodes[e.from].name, &self.nodes[e.to].name);
        match e.kind {
            EdgeKind::View => vec![format!("The view {from} reads {to}.")],
            EdgeKind::Foreign | EdgeKind::Inferred => {
                let mut out = vec![
                    format!(
                        "Each {from} row {} one {to} row ({} → {}).",
                        if e.optional {
                            "may belong to"
                        } else {
                            "belongs to"
                        },
                        e.columns.join(", "),
                        e.referenced.join(", ")
                    ),
                    if e.one_to_one {
                        format!("A {to} row has at most one {from} row.")
                    } else {
                        format!("A {to} row has any number of {from} rows.")
                    },
                ];
                match e.on_delete.as_deref() {
                    Some("CASCADE") => {
                        out.push(format!("Deleting a {to} row deletes its {from} rows too."))
                    }
                    Some("SET NULL") => out.push(format!(
                        "Deleting a {to} row sets its {from} rows' {} to NULL.",
                        e.columns.join(", ")
                    )),
                    _ if e.kind == EdgeKind::Foreign => {
                        out.push(format!("A {to} row with {from} rows can't be deleted."))
                    }
                    _ => {}
                }
                if e.kind == EdgeKind::Inferred {
                    out.push("Inferred from the column name: no key is declared.".into());
                } else if !e.indexed {
                    out.push(format!(
                        "No index starts with {}: deleting a {to} row reads all of {from}.",
                        e.columns.join(", ")
                    ));
                }
                out
            }
        }
    }
}

/// A catalog name as the graph keys it: schema and name; the database
/// part of MySQL and SQLite names is the overview's own.
pub fn name_of(t: &TableRef) -> Name {
    (t.schema.clone(), t.name.clone())
}

/// `customer_id` → `customer`, `customerId` → `customer`, `CustomerID` →
/// `Customer`; `id` alone and names not ending so give none.
fn id_stem(column: &str) -> Option<String> {
    let stem = ["_id", "_ID", "Id", "ID"]
        .iter()
        .find_map(|suffix| column.strip_suffix(suffix))?;
    (!stem.is_empty()).then(|| stem.to_string())
}

/// Table names a stem may mean: as is, and plural forms.
fn candidates(stem: &str) -> Vec<String> {
    let lower = stem.to_ascii_lowercase();
    let mut out = vec![stem.to_string(), format!("{stem}s"), format!("{stem}es")];
    if let Some(s) = lower.strip_suffix('y') {
        out.push(format!("{s}ies"));
    }
    // camelCase stems name snake_case tables.
    let snake: String = stem
        .chars()
        .enumerate()
        .flat_map(|(i, c)| {
            let lower = c.to_ascii_lowercase();
            if c.is_ascii_uppercase() && i > 0 {
                vec!['_', lower]
            } else {
                vec![lower]
            }
        })
        .collect();
    if snake != lower {
        out.push(snake.clone());
        out.push(format!("{snake}s"));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rt_core::{ForeignKey, ViewSource};

    pub fn table(name: &str) -> DbObject {
        DbObject {
            schema: None,
            name: name.into(),
            kind: ObjectKind::Table,
            table: None,
            estimated_rows: Some(10),
        }
    }

    pub fn keys(name: &str, pk: &[&str], fks: &[(&str, &str, &str)]) -> TableKeys {
        TableKeys {
            primary_key: (!pk.is_empty()).then(|| pk.iter().map(|c| c.to_string()).collect()),
            foreign_keys: fks
                .iter()
                .map(|(col, to, on_delete)| ForeignKey {
                    name: None,
                    columns: vec![col.to_string()],
                    references: TableRef::new(*to),
                    referenced_columns: vec!["id".into()],
                    on_update: None,
                    on_delete: (!on_delete.is_empty()).then(|| on_delete.to_string()),
                })
                .collect(),
            ..TableKeys::new(TableRef::new(name))
        }
    }

    /// customers ← orders ← order_lines → products; a view over orders
    /// and customers; `notes` unlinked.
    pub fn shop() -> Graph {
        let objects: Vec<DbObject> = ["customers", "notes", "order_lines", "orders", "products"]
            .iter()
            .map(|n| table(n))
            .chain([DbObject {
                kind: ObjectKind::View,
                ..table("order_totals")
            }])
            .collect();
        let relations = Relations {
            tables: vec![
                keys("customers", &["id"], &[]),
                keys(
                    "order_lines",
                    &["id"],
                    &[
                        ("order_id", "orders", "CASCADE"),
                        ("product_id", "products", ""),
                    ],
                ),
                keys(
                    "orders",
                    &["id"],
                    &[("customer_id", "customers", "CASCADE")],
                ),
                keys("products", &["id"], &[]),
            ],
            views: vec![ViewSource {
                view: TableRef::new("order_totals"),
                tables: vec![
                    TableRef::new("orders"),
                    TableRef::new("customers"),
                    TableRef::new("cte"),
                ],
            }],
        };
        Graph::build(&objects, &relations)
    }

    #[test]
    fn builds_nodes_edges_and_keys_in_use() {
        let g = shop();
        assert_eq!(g.nodes.len(), 6);
        let foreign = g
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Foreign)
            .count();
        let views = g.edges.iter().filter(|e| e.kind == EdgeKind::View).count();
        assert_eq!((foreign, views), (3, 2), "the CTE name is left out");
        let lines = g.find(&(None, "order_lines".into())).unwrap();
        let names: Vec<&str> = g.nodes[lines]
            .keys
            .iter()
            .map(|k| k.name.as_str())
            .collect();
        assert_eq!(names, ["id", "order_id", "product_id"]);
        let notes = g.find(&(None, "notes".into())).unwrap();
        assert!(g.nodes[notes].keys.is_empty());
        let e = g
            .edges
            .iter()
            .position(|e| e.columns == ["order_id"])
            .unwrap();
        assert!(!g.edges[e].optional && !g.edges[e].indexed);
        let words = g.meaning(e);
        assert_eq!(
            words[0],
            "Each order_lines row belongs to one orders row (order_id → id)."
        );
        assert!(
            words
                .iter()
                .any(|w| w.contains("deletes its order_lines rows"))
        );
        assert!(
            words
                .iter()
                .any(|w| w.starts_with("No index starts with order_id"))
        );
    }

    #[test]
    fn join_paths_are_the_shortest_chains() {
        let g = shop();
        let at = |n: &str| g.find(&(None, n.into())).unwrap();
        let paths = g.join_paths(at("customers"), at("products"), 5);
        assert_eq!(paths.len(), 1);
        let names: Vec<&str> = paths[0]
            .iter()
            .map(|&e| g.nodes[g.edges[e].from].name.as_str())
            .collect();
        assert_eq!(names, ["orders", "order_lines", "order_lines"]);
        assert!(g.join_paths(at("customers"), at("notes"), 5).is_empty());
        assert!(g.join_paths(at("orders"), at("orders"), 5).is_empty());
        // Two equal ways round a square: both.
        let objects: Vec<DbObject> = ["a", "b", "c", "d"].iter().map(|n| table(n)).collect();
        let relations = Relations {
            tables: vec![
                keys("b", &["id"], &[("a_id", "a", "")]),
                keys("c", &["id"], &[("a_id", "a", "")]),
                keys("d", &["id"], &[("b_id", "b", ""), ("c_id", "c", "")]),
            ],
            views: vec![],
        };
        let g = Graph::build(&objects, &relations);
        assert_eq!(g.join_paths(0, 3, 5).len(), 2);
        assert_eq!(g.join_paths(0, 3, 1).len(), 1);
    }

    #[test]
    fn inferred_links_match_name_and_type() {
        let objects: Vec<DbObject> = ["customers", "category", "orders"]
            .iter()
            .map(|n| table(n))
            .collect();
        let relations = Relations {
            tables: vec![
                keys("customers", &["id"], &[]),
                keys("category", &["id"], &[]),
                keys("orders", &["id"], &[]),
            ],
            views: vec![],
        };
        let column = |t: &str, c: &str, ty: &str| IdColumn {
            table: TableRef::new(t),
            column: c.into(),
            ty: ty.into(),
        };
        let columns = vec![
            column("customers", "id", "int"),
            column("category", "id", "bigint"),
            column("orders", "id", "int"),
            column("orders", "customer_id", "int"),
            column("orders", "categoryId", "int"),
            column("orders", "warehouse_id", "int"),
        ];
        let mut g = Graph::build(&objects, &relations);
        g.infer(&columns, &relations);
        let inferred: Vec<(&str, &str)> = g
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Inferred)
            .map(|e| (e.columns[0].as_str(), g.nodes[e.to].name.as_str()))
            .collect();
        // categoryId is an int, category's key a bigint: no link.
        assert_eq!(inferred, [("customer_id", "customers")]);
        assert_eq!(id_stem("CustomerID").as_deref(), Some("Customer"));
        assert_eq!(id_stem("id"), None);
        assert!(candidates("orderLine").contains(&"order_lines".to_string()));
        assert!(candidates("category").contains(&"categories".to_string()));
    }

    #[test]
    fn neighbourhood_and_subset() {
        let g = shop();
        let at = |n: &str| g.find(&(None, n.into())).unwrap();
        let near = g.neighbourhood(at("customers"), 1);
        let names: Vec<&str> = near.iter().map(|&i| g.nodes[i].name.as_str()).collect();
        assert_eq!(names, ["customers", "orders", "order_totals"]);
        let (sub, from) = g.subset(&near);
        assert_eq!(sub.nodes.len(), 3);
        assert_eq!(from, near);
        assert_eq!(sub.edges.len(), 3);
    }
}
