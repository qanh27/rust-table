//! The object sidebar's list (M1-18; `DESIGN.md`, Sidebar), without GPUI:
//! sections per object kind, the filter (prefix first, then fuzzy), and
//! keyboard steps over the rows.

use rt_core::{DbObject, ObjectKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Tables,
    Views,
    Functions,
    Triggers,
}

impl Section {
    pub fn of(kind: ObjectKind) -> Section {
        match kind {
            ObjectKind::Table => Section::Tables,
            ObjectKind::View | ObjectKind::MaterializedView => Section::Views,
            ObjectKind::Function | ObjectKind::Procedure => Section::Functions,
            ObjectKind::Trigger => Section::Triggers,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Section::Tables => "TABLES",
            Section::Views => "VIEWS",
            Section::Functions => "FUNCTIONS",
            Section::Triggers => "TRIGGERS",
        }
    }
}

/// One line of the list: a section's label, or an object (its index in the
/// loaded objects).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Header { section: Section, count: usize },
    Object(usize),
}

/// How well `name` matches `filter` (lowercase): 0 a prefix, 1 its letters
/// in order; `None` no match. An empty filter matches everything as a prefix.
pub(crate) fn rank(name: &str, filter: &str) -> Option<u8> {
    if filter.is_empty() {
        return Some(0);
    }
    let name = name.to_lowercase();
    if name.starts_with(filter) {
        return Some(0);
    }
    let mut letters = name.chars();
    filter.chars().all(|f| letters.any(|n| n == f)).then_some(1)
}

/// The rows for `schema` (all objects when `None`) under `filter`: sections
/// in order, empty ones left out; in each, prefix matches then fuzzy ones,
/// each alphabetical.
pub fn rows(objects: &[DbObject], schema: Option<&str>, filter: &str) -> Vec<Row> {
    let filter = filter.trim().to_lowercase();
    let mut matched: Vec<(Section, u8, &str, usize)> = objects
        .iter()
        .enumerate()
        .filter(|(_, o)| schema.is_none() || o.schema.as_deref() == schema)
        .filter_map(|(i, o)| {
            rank(&o.name, &filter).map(|r| (Section::of(o.kind), r, o.name.as_str(), i))
        })
        .collect();
    matched.sort_by_cached_key(|m| (m.0, m.1, m.2.to_lowercase()));
    let mut out = Vec::with_capacity(matched.len() + 4);
    let mut k = 0;
    while k < matched.len() {
        let section = matched[k].0;
        let count = matched[k..].iter().take_while(|m| m.0 == section).count();
        out.push(Row::Header { section, count });
        out.extend(matched[k..k + count].iter().map(|m| Row::Object(m.3)));
        k += count;
    }
    out
}

/// `preferred` (the engine's `default_schema`: Postgres's `public`) if the
/// database has it, else the first schema; `None` where objects have no
/// schema.
pub fn default_schema(objects: &[DbObject], preferred: Option<&str>) -> Option<String> {
    let mut schemas: Vec<&str> = objects.iter().filter_map(|o| o.schema.as_deref()).collect();
    if let Some(p) = preferred.filter(|p| schemas.contains(p)) {
        return Some(p.to_string());
    }
    schemas.sort_unstable();
    schemas.first().map(|s| s.to_string())
}

/// ↑/↓: the object `by` rows from `selected` (skipping labels, stopping at
/// the ends); with nothing selected, the first object.
pub fn step(rows: &[Row], selected: Option<usize>, by: isize) -> Option<usize> {
    let objects: Vec<usize> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Object(i) => Some(*i),
            Row::Header { .. } => None,
        })
        .collect();
    step_in(&objects, selected, by)
}

/// The entry `by` places from `current` in `order`, stopping at the ends;
/// the first when `current` isn't there (the sidebar, the connection list).
pub fn step_in<T: Copy + PartialEq>(order: &[T], current: Option<T>, by: isize) -> Option<T> {
    let i = match current.and_then(|c| order.iter().position(|&x| x == c)) {
        Some(i) => i
            .saturating_add_signed(by)
            .min(order.len().saturating_sub(1)),
        None => 0,
    };
    order.get(i).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(schema: Option<&str>, name: &str, kind: ObjectKind) -> DbObject {
        DbObject {
            schema: schema.map(str::to_string),
            name: name.into(),
            kind,
            table: None,
            estimated_rows: None,
        }
    }

    fn names(objects: &[DbObject], rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Header { section, count } => format!("{}:{count}", section.label()),
                Row::Object(i) => objects[*i].name.clone(),
            })
            .collect()
    }

    #[test]
    fn sections_and_filter() {
        let p = Some("public");
        let objects = vec![
            obj(p, "orders_archive_lines", ObjectKind::Table),
            obj(p, "Orders", ObjectKind::Table),
            obj(p, "order_lines", ObjectKind::Table),
            obj(p, "customers", ObjectKind::Table),
            obj(p, "orders_by_depot_lines", ObjectKind::MaterializedView),
            obj(p, "touch_updated_at", ObjectKind::Function),
            obj(p, "set_total", ObjectKind::Procedure),
            obj(p, "orders_touch", ObjectKind::Trigger),
            obj(Some("audit"), "order_log", ObjectKind::Table),
        ];
        assert_eq!(
            names(&objects, &rows(&objects, p, "")),
            [
                "TABLES:4",
                "customers",
                "order_lines",
                "Orders",
                "orders_archive_lines",
                "VIEWS:1",
                "orders_by_depot_lines",
                "FUNCTIONS:2",
                "set_total",
                "touch_updated_at",
                "TRIGGERS:1",
                "orders_touch",
            ]
        );
        // Prefix matches first, then fuzzy; case ignored; empty sections gone.
        assert_eq!(
            names(&objects, &rows(&objects, p, " ORDL ")),
            [
                "TABLES:2",
                "order_lines",
                "orders_archive_lines",
                "VIEWS:1",
                "orders_by_depot_lines",
            ]
        );
        assert_eq!(
            names(&objects, &rows(&objects, p, "orders")),
            [
                "TABLES:3",
                "Orders",
                "orders_archive_lines",
                "order_lines",
                "VIEWS:1",
                "orders_by_depot_lines",
                "TRIGGERS:1",
                "orders_touch",
            ]
        );
        assert!(rows(&objects, p, "zzq").is_empty());
        assert_eq!(
            names(&objects, &rows(&objects, Some("audit"), "")),
            ["TABLES:1", "order_log"]
        );
        assert_eq!(rows(&objects, None, "").len(), objects.len() + 4);
    }

    #[test]
    fn default_schema_and_steps() {
        const PG: Option<&str> = Some("public");
        let a = obj(Some("audit"), "x", ObjectKind::Table);
        let p = obj(Some("public"), "y", ObjectKind::Table);
        let z = obj(Some("zeta"), "z", ObjectKind::Table);
        assert_eq!(default_schema(&[a.clone(), p], PG), Some("public".into()));
        assert_eq!(default_schema(&[z, a], PG), Some("audit".into()));
        assert_eq!(
            default_schema(&[obj(None, "t", ObjectKind::Table)], PG),
            None
        );

        let rows = [
            Row::Header {
                section: Section::Tables,
                count: 2,
            },
            Row::Object(4),
            Row::Object(2),
            Row::Header {
                section: Section::Views,
                count: 1,
            },
            Row::Object(7),
        ];
        assert_eq!(step(&rows, None, 1), Some(4));
        assert_eq!(step(&rows, Some(2), 1), Some(7), "skips the label");
        assert_eq!(step(&rows, Some(7), 1), Some(7), "stops at the end");
        assert_eq!(step(&rows, Some(4), -1), Some(4), "and at the start");
        assert_eq!(
            step(&rows, Some(99), -1),
            Some(4),
            "a stale selection starts over"
        );
        assert_eq!(step(&[], None, 1), None);
    }

    /// Done when: a 5,000-table schema filters instantly.
    #[test]
    fn five_thousand_tables_filter_fast() {
        let objects: Vec<DbObject> = (0..5_000)
            .map(|i| {
                obj(
                    Some("public"),
                    &format!("table_{i:05}_events"),
                    ObjectKind::Table,
                )
            })
            .collect();
        let started = std::time::Instant::now();
        for filter in ["", "t", "table_04", "t4e", "zzz"] {
            rows(&objects, Some("public"), filter);
        }
        // Five filters, unoptimised test build: well under a frame each.
        let per = started.elapsed() / 5;
        assert!(
            per < std::time::Duration::from_millis(30),
            "{per:?} per filter"
        );
        // The ten prefix matches come before the fuzzy ones.
        let r = rows(&objects, Some("public"), "table_049");
        let first: Vec<&str> = r[1..11]
            .iter()
            .map(|row| match row {
                Row::Object(i) => objects[*i].name.as_str(),
                Row::Header { .. } => "",
            })
            .collect();
        assert!(
            first.iter().all(|n| n.starts_with("table_049")),
            "{first:?}"
        );
        assert!(r.len() > 11);
    }
}
