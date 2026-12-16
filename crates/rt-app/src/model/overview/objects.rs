//! The overview's Objects tab: every view, trigger, function and procedure
//! of the database, grouped with counts and filtered on the client from
//! the sidebar's cached objects; and the search through their texts.

use std::collections::HashMap;

use rt_core::{DbObject, ObjectKind, ObjectRef};

/// A section of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Views,
    Triggers,
    Functions,
    Procedures,
}

impl Section {
    pub fn of(kind: ObjectKind) -> Option<Section> {
        match kind {
            ObjectKind::View | ObjectKind::MaterializedView => Some(Section::Views),
            ObjectKind::Trigger => Some(Section::Triggers),
            ObjectKind::Function => Some(Section::Functions),
            ObjectKind::Procedure => Some(Section::Procedures),
            ObjectKind::Table => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Section::Views => "Views",
            Section::Triggers => "Triggers",
            Section::Functions => "Functions",
            Section::Procedures => "Procedures",
        }
    }
}

/// One line of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Section {
        section: Section,
        count: usize,
    },
    /// An index into [`ObjectList::objects`].
    Object(usize),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectList {
    pub objects: Vec<DbObject>,
    filter: String,
    pub rows: Vec<Row>,
}

impl ObjectList {
    /// The non-table objects of `objects`, sorted by section then name.
    pub fn new(objects: &[DbObject]) -> ObjectList {
        let mut objects: Vec<DbObject> = objects
            .iter()
            .filter(|o| Section::of(o.kind).is_some())
            .cloned()
            .collect();
        objects.sort_by(|a, b| {
            (Section::of(a.kind), &a.schema, &a.name).cmp(&(
                Section::of(b.kind),
                &b.schema,
                &b.name,
            ))
        });
        let mut l = ObjectList {
            objects,
            ..ObjectList::default()
        };
        l.refilter();
        l
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
        self.refilter();
    }

    /// Sections with their count of matches, each followed by them. A
    /// trigger matches by its table's name too.
    fn refilter(&mut self) {
        let f = self.filter.trim().to_lowercase();
        let matches = |o: &DbObject| {
            f.is_empty()
                || o.name.to_lowercase().contains(&f)
                || o.table
                    .as_ref()
                    .is_some_and(|t| t.to_lowercase().contains(&f))
        };
        self.rows.clear();
        let mut at = 0;
        while at < self.objects.len() {
            let section = Section::of(self.objects[at].kind);
            let end = (at..self.objects.len())
                .find(|&i| Section::of(self.objects[i].kind) != section)
                .unwrap_or(self.objects.len());
            let found: Vec<usize> = (at..end).filter(|&i| matches(&self.objects[i])).collect();
            if let (Some(section), false) = (section, found.is_empty()) {
                self.rows.push(Row::Section {
                    section,
                    count: found.len(),
                });
                self.rows.extend(found.into_iter().map(Row::Object));
            }
            at = end;
        }
    }

    /// The first object row at or after list row `from`, going `by` (±1).
    pub fn step(&self, from: Option<usize>, by: isize) -> Option<usize> {
        let mut i = match from {
            Some(i) => i as isize + by,
            None if by > 0 => 0,
            None => self.rows.len() as isize - 1,
        };
        while i >= 0 && (i as usize) < self.rows.len() {
            if matches!(self.rows[i as usize], Row::Object(_)) {
                return Some(i as usize);
            }
            i += by;
        }
        from
    }

    /// The object of list row `row`, named for its definition.
    pub fn object_ref(&self, row: usize, database: &str) -> Option<ObjectRef> {
        let Row::Object(i) = *self.rows.get(row)? else {
            return None;
        };
        Some(reference(&self.objects[i], database))
    }

    /// Counts per section, over all objects.
    pub fn counts(&self) -> Vec<(Section, usize)> {
        let mut out: Vec<(Section, usize)> = Vec::new();
        for o in &self.objects {
            if let Some(s) = Section::of(o.kind) {
                match out.last_mut() {
                    Some((last, n)) if *last == s => *n += 1,
                    _ => out.push((s, 1)),
                }
            }
        }
        out
    }
}

pub fn reference(o: &DbObject, database: &str) -> ObjectRef {
    ObjectRef {
        database: database.to_string(),
        schema: o.schema.clone(),
        name: o.name.clone(),
        kind: o.kind,
        table: o.table.clone(),
    }
}

/// The triggers whose text calls `function` (`name(`, any case), from
/// the texts read so far.
pub fn callers(function: &str, texts: &HashMap<ObjectRef, Option<String>>) -> Vec<String> {
    let call = format!("{}(", function.to_lowercase());
    let mut out: Vec<String> = texts
        .iter()
        .filter(|(o, t)| {
            o.kind == ObjectKind::Trigger
                && t.as_ref().is_some_and(|t| {
                    t.to_lowercase()
                        .replace([' ', '"', '`'], "")
                        .contains(&call)
                })
        })
        .map(|(o, _)| o.name.clone())
        .collect();
    out.sort();
    out
}

/// One match of a code search: the object, its line number (from 1) and
/// the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub object: ObjectRef,
    pub line: usize,
    pub text: String,
}

/// Every line of the texts read that contains `query` (any case), by
/// object then line; at most `limit`.
pub fn search(texts: &HashMap<ObjectRef, Option<String>>, query: &str, limit: usize) -> Vec<Found> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut objects: Vec<(&ObjectRef, &String)> = texts
        .iter()
        .filter_map(|(o, t)| t.as_ref().map(|t| (o, t)))
        .collect();
    objects.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = Vec::new();
    for (o, t) in objects {
        for (i, line) in t.lines().enumerate() {
            if line.to_lowercase().contains(&q) {
                out.push(Found {
                    object: o.clone(),
                    line: i + 1,
                    text: line.trim().to_string(),
                });
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str, kind: ObjectKind, table: Option<&str>) -> DbObject {
        DbObject {
            schema: None,
            name: name.into(),
            kind,
            table: table.map(str::to_string),
            estimated_rows: None,
        }
    }

    fn list() -> ObjectList {
        ObjectList::new(&[
            obj("orders", ObjectKind::Table, None),
            obj("touch", ObjectKind::Function, None),
            obj("orders_touch", ObjectKind::Trigger, Some("orders")),
            obj("open_orders", ObjectKind::View, None),
            obj("audit_log", ObjectKind::Trigger, Some("payments")),
            obj("rebuild", ObjectKind::Procedure, None),
        ])
    }

    #[test]
    fn sections_counts_and_filter() {
        let mut l = list();
        assert_eq!(l.objects.len(), 5, "tables are not listed");
        assert_eq!(
            l.rows[0],
            Row::Section {
                section: Section::Views,
                count: 1
            }
        );
        assert_eq!(l.rows.len(), 9);
        assert_eq!(
            l.counts(),
            [
                (Section::Views, 1),
                (Section::Triggers, 2),
                (Section::Functions, 1),
                (Section::Procedures, 1)
            ]
        );
        l.set_filter("payments");
        assert_eq!(l.rows.len(), 2, "a trigger matches by its table");
        l.set_filter("ORDERS");
        let names: Vec<&str> = l
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Object(i) => Some(l.objects[*i].name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["open_orders", "orders_touch"]);
        assert_eq!(l.step(None, 1), Some(1));
        assert_eq!(l.step(Some(1), 1), Some(3));
        assert_eq!(l.step(Some(3), 1), Some(3), "stops at the end");
        assert_eq!(
            l.object_ref(3, "db").map(|o| o.name),
            Some("orders_touch".into())
        );
        assert_eq!(l.object_ref(0, "db"), None);
    }

    #[test]
    fn callers_and_search() {
        let l = list();
        let mut texts = HashMap::new();
        for o in &l.objects {
            let text = match o.name.as_str() {
                "orders_touch" => {
                    "CREATE TRIGGER orders_touch BEFORE UPDATE ON orders\nFOR EACH ROW EXECUTE FUNCTION touch ();"
                }
                "touch" => {
                    "CREATE FUNCTION touch() RETURNS trigger AS $$\nBEGIN NEW.status := 'x'; END $$"
                }
                _ => "SELECT 1",
            };
            texts.insert(reference(o, "db"), Some(text.to_string()));
        }
        assert_eq!(callers("touch", &texts), ["orders_touch"]);
        assert!(callers("rebuild", &texts).is_empty());
        let found = search(&texts, "STATUS", 10);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].object.name.as_str(), found[0].line), ("touch", 2));
        assert_eq!(search(&texts, "select", 2).len(), 2);
        assert!(search(&texts, "  ", 10).is_empty());
    }
}
