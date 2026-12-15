//! The ⌘K switcher and ⌘P palette's list, without GPUI: what can be picked,
//! the filter, the selection.

use rt_core::{DbObject, ObjectKind};

/// What choosing a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Database(String),
    Schema(String),
    /// An index into the catalog's objects.
    Object(usize),
    /// ⌘Y: a statement from the history, to open in a new SQL tab.
    Statement(String),
    /// ⌘P: a saved query, by its full name.
    Saved(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub pick: Pick,
    /// What the filter matches and the row shows.
    pub label: String,
    /// Right-aligned, `faint`: "public · table", "database".
    pub detail: String,
    /// The current database or schema (checked).
    pub current: bool,
}

/// The rows a filter leaves (indices into `items`), the selected one, and
/// the filter text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Picker {
    pub items: Vec<Item>,
    pub filter: String,
    pub rows: Vec<usize>,
    pub selected: usize,
    /// The items come already matched and ordered (⌘Y's search is the
    /// history's own): every item is a row, in order.
    pub matched: bool,
}

impl Picker {
    pub fn new(items: Vec<Item>) -> Picker {
        let mut p = Picker {
            items,
            ..Picker::default()
        };
        p.refilter();
        p
    }

    /// Items matched elsewhere: every one is a row, in their order.
    pub fn matched(items: Vec<Item>) -> Picker {
        let mut p = Picker {
            items,
            matched: true,
            ..Picker::default()
        };
        p.refilter();
        p
    }

    /// New items (a list that loaded later), keeping the filter.
    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.refilter();
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
        self.refilter();
    }

    /// Prefix matches first, then letters in order; otherwise the items'
    /// own order. The selection goes back to the top.
    fn refilter(&mut self) {
        if self.matched {
            self.rows = (0..self.items.len()).collect();
            self.selected = 0;
            return;
        }
        let filter = self.filter.trim().to_lowercase();
        let mut ranked: Vec<(u8, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                crate::model::workspace::sidebar::rank(&item.label, &filter).map(|r| (r, i))
            })
            .collect();
        ranked.sort_unstable();
        self.rows = ranked.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
    }

    /// ↑/↓, stopping at the ends.
    pub fn step(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + by).clamp(0, last) as usize;
    }

    pub fn chosen(&self) -> Option<&Item> {
        self.items.get(*self.rows.get(self.selected)?)
    }
}

/// ⌘K: the current database's schemas, then the other databases; the
/// current schema (or database, without schemas) first and checked.
pub fn switcher(
    databases: &[String],
    current_database: Option<&str>,
    objects: &[DbObject],
    current_schema: Option<&str>,
) -> Vec<Item> {
    let mut schemas: Vec<&str> = objects.iter().filter_map(|o| o.schema.as_deref()).collect();
    schemas.sort_unstable();
    schemas.dedup();
    let db = current_database.unwrap_or_default();
    let mut items: Vec<Item> = schemas
        .into_iter()
        .map(|s| Item {
            pick: Pick::Schema(s.to_string()),
            label: if db.is_empty() {
                s.to_string()
            } else {
                format!("{db} / {s}")
            },
            detail: "schema".into(),
            current: Some(s) == current_schema,
        })
        .collect();
    let has_schemas = !items.is_empty();
    let mut names: Vec<&str> = databases.iter().map(String::as_str).collect();
    if let Some(c) = current_database
        && !names.contains(&c)
    {
        names.push(c);
    }
    for d in names {
        // The current database is already there through its schemas.
        if has_schemas && Some(d) == current_database {
            continue;
        }
        items.push(Item {
            pick: Pick::Database(d.to_string()),
            label: d.to_string(),
            detail: "database".into(),
            current: Some(d) == current_database,
        });
    }
    // Current first, the rest in order.
    items.sort_by_key(|i| !i.current);
    items
}

/// ⌘Y: history rows as found, newest first. The statement on one line;
/// "connection · when · took · rows" (or "failed", "cancelled").
pub fn history(found: &[crate::storage::history::Found]) -> Vec<Item> {
    found
        .iter()
        .map(|f| {
            let e = &f.entry;
            let outcome = match e.outcome {
                crate::storage::history::Outcome::Ran => e
                    .rows
                    .map_or_else(|| "Done".to_string(), crate::model::text::rows_text),
                crate::storage::history::Outcome::Failed => "failed".to_string(),
                crate::storage::history::Outcome::Cancelled => "cancelled".to_string(),
            };
            Item {
                pick: Pick::Statement(e.sql.clone()),
                label: crate::model::text::one_line(&e.sql),
                detail: format!(
                    "{} · {} · {} · {outcome}",
                    e.connection_name,
                    f.when,
                    crate::model::workspace::took(e.duration)
                ),
                current: false,
            }
        })
        .collect()
}

/// ⌘P's saved queries: the name, "{folder} · saved query".
pub fn saved(queries: &[crate::storage::history::SavedQuery]) -> Vec<Item> {
    queries
        .iter()
        .map(|q| {
            let (folder, name) = q.folder_and_name();
            Item {
                pick: Pick::Saved(q.name.clone()),
                label: name.to_string(),
                detail: match folder {
                    Some(f) => format!("{f} · saved query"),
                    None => "saved query".into(),
                },
                current: false,
            }
        })
        .collect()
}

/// ⌘P: every table, view and function, by name.
pub fn palette(objects: &[DbObject]) -> Vec<Item> {
    let mut items: Vec<Item> = objects
        .iter()
        .enumerate()
        .filter(|(_, o)| o.kind != ObjectKind::Trigger)
        .map(|(i, o)| {
            let kind = match o.kind {
                ObjectKind::Table => "table",
                ObjectKind::View => "view",
                ObjectKind::MaterializedView => "materialized view",
                ObjectKind::Function => "function",
                ObjectKind::Procedure => "procedure",
                ObjectKind::Trigger => "trigger",
            };
            Item {
                pick: Pick::Object(i),
                label: o.name.clone(),
                detail: match &o.schema {
                    Some(s) => format!("{s} · {kind}"),
                    None => kind.to_string(),
                },
                current: false,
            }
        })
        .collect();
    items.sort_by_cached_key(|i| i.label.to_lowercase());
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A history row's outcome: its rows, "Done" for what counted none
    /// (DDL), "failed", "cancelled".
    #[test]
    fn history_rows_read_as_messages_do() {
        use crate::storage::history::{Entry, Found, Outcome};
        let found = |rows, outcome| Found {
            entry: Entry {
                connection: rt_core::ConnectionId::new(),
                connection_name: "scratch".into(),
                sql: "CREATE TABLE t (a int)".into(),
                started: std::time::SystemTime::now(),
                duration: std::time::Duration::from_millis(3),
                rows,
                outcome,
            },
            when: "14:32".into(),
        };
        let items = history(&[
            found(None, Outcome::Ran),
            found(Some(0), Outcome::Ran),
            found(Some(1), Outcome::Ran),
            found(None, Outcome::Failed),
            found(None, Outcome::Cancelled),
        ]);
        let ends: Vec<&str> = items
            .iter()
            .map(|i| i.detail.rsplit(" · ").next().unwrap_or_default())
            .collect();
        assert_eq!(ends, ["Done", "0 rows", "1 row", "failed", "cancelled"]);
    }

    fn obj(schema: Option<&str>, name: &str, kind: ObjectKind) -> DbObject {
        DbObject {
            schema: schema.map(str::to_string),
            name: name.into(),
            kind,
            table: None,
            estimated_rows: None,
        }
    }

    fn labels(p: &Picker) -> Vec<&str> {
        p.rows.iter().map(|&i| p.items[i].label.as_str()).collect()
    }

    #[test]
    fn switcher_lists_schemas_then_databases() {
        let objects = [
            obj(Some("public"), "a", ObjectKind::Table),
            obj(Some("audit"), "b", ObjectKind::Table),
            obj(Some("public"), "c", ObjectKind::View),
        ];
        let dbs = [
            "fleet".to_string(),
            "fleet_archive".into(),
            "postgres".into(),
        ];
        let items = switcher(&dbs, Some("fleet"), &objects, Some("public"));
        let shown: Vec<(&str, bool)> = items
            .iter()
            .map(|i| (i.label.as_str(), i.current))
            .collect();
        assert_eq!(
            shown,
            [
                ("fleet / public", true),
                ("fleet / audit", false),
                ("fleet_archive", false),
                ("postgres", false),
            ]
        );
        assert_eq!(items[1].pick, Pick::Schema("audit".into()));
        assert_eq!(items[2].pick, Pick::Database("fleet_archive".into()));

        // No schemas (MySQL, SQLite): databases, the current one checked,
        // even before the list has loaded.
        let none = [obj(None, "t", ObjectKind::Table)];
        let items = switcher(&["a".into(), "b".into()], Some("b"), &none, None);
        let shown: Vec<(&str, bool)> = items
            .iter()
            .map(|i| (i.label.as_str(), i.current))
            .collect();
        assert_eq!(shown, [("b", true), ("a", false)]);
        let items = switcher(&[], Some("main"), &none, None);
        assert_eq!(items[0].pick, Pick::Database("main".into()));
    }

    #[test]
    fn palette_filters_and_steps() {
        let objects = [
            obj(Some("public"), "orders_archive_lines", ObjectKind::Table),
            obj(Some("public"), "order_lines", ObjectKind::Table),
            obj(Some("public"), "orders_touch", ObjectKind::Trigger),
            obj(
                Some("public"),
                "orders_by_depot_lines",
                ObjectKind::MaterializedView,
            ),
            obj(Some("audit"), "close_route", ObjectKind::Procedure),
        ];
        let mut p = Picker::new(palette(&objects));
        assert_eq!(
            labels(&p),
            [
                "close_route",
                "order_lines",
                "orders_archive_lines",
                "orders_by_depot_lines"
            ],
            "no triggers; by name"
        );
        assert_eq!(p.items[0].detail, "audit · procedure");
        p.set_filter("ORDL");
        assert_eq!(
            labels(&p),
            [
                "order_lines",
                "orders_archive_lines",
                "orders_by_depot_lines"
            ]
        );
        p.step(1);
        p.step(5);
        assert_eq!(
            p.chosen().map(|i| &i.pick),
            Some(&Pick::Object(3)),
            "stops at the end"
        );
        p.step(-9);
        assert_eq!(p.chosen().map(|i| &i.pick), Some(&Pick::Object(1)));
        p.set_filter("lines");
        assert_eq!(p.selected, 0, "a new filter selects the top");
        assert_eq!(
            labels(&p)[0],
            "order_lines",
            "letters in order: o-r-d-e-r-_-l-i-n-e-s"
        );
        p.set_filter("zzq");
        assert!(p.rows.is_empty());
        p.step(1);
        assert_eq!(p.chosen(), None);
    }

    #[test]
    fn five_thousand_objects_filter_fast() {
        let objects: Vec<DbObject> = (0..5_000)
            .map(|i| {
                obj(
                    Some("public"),
                    &format!("table_{i:05}_events"),
                    ObjectKind::Table,
                )
            })
            .collect();
        let mut p = Picker::new(palette(&objects));
        let started = std::time::Instant::now();
        for f in ["t", "table_04", "t4e", "zzz"] {
            p.set_filter(f);
        }
        let per = started.elapsed() / 4;
        assert!(per < std::time::Duration::from_millis(30), "{per:?}");
    }
}
