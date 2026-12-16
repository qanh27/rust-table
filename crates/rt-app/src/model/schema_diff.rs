//! The Schema Diff window's state that needs no window: what each side is,
//! the change list as shown (grouped, filtered, picked), both sides of an
//! object line by line with the differing lines marked, snapshot files and
//! the script's header.

use std::collections::BTreeSet;
use std::path::PathBuf;

use rt_core::{ConnectionId, SCHEMA_MODEL_VERSION, SchemaModel};
use rt_sql::schema_diff::{Diff, Group};
use serde::Deserialize;

/// One side of the comparison.
#[derive(Debug, Clone, PartialEq)]
pub enum Side {
    /// An open connection's database, and on Postgres its schema.
    Connection {
        id: ConnectionId,
        name: String,
        database: String,
        schema: Option<String>,
    },
    /// A snapshot file, read whole.
    Snapshot(PathBuf),
}

impl Side {
    /// "Production · shop.public", or a snapshot's file name.
    pub fn label(&self) -> String {
        match self {
            Side::Connection {
                name,
                database,
                schema,
                ..
            } => match schema {
                Some(s) => format!("{name} · {database}.{s}"),
                None => format!("{name} · {database}"),
            },
            Side::Snapshot(path) => format!(
                "Snapshot {}",
                path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into()
                )
            ),
        }
    }
}

/// The groups in the order the list shows them.
pub const GROUPS: [Group; 5] = [
    Group::Table,
    Group::View,
    Group::Routine,
    Group::Trigger,
    Group::Type,
];

/// A choice in the window's option bar or list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Choice {
    /// Only changes of `GROUPS[i]`; `None`: all.
    Group(Option<usize>),
    IgnoreWhitespace,
    IgnoreComments,
    PickAll,
    PickNone,
    /// Change `i` in or out of the script.
    Pick(usize),
    /// Rename candidate `i` confirmed or not.
    Rename(usize),
}

/// What the person chose: filters, ignore options, picks.
#[derive(Debug, Clone, Default)]
pub struct Picks {
    pub group: Option<usize>,
    pub text: String,
    pub ignore_whitespace: bool,
    pub ignore_comments: bool,
    /// Indexes into the diff's changes.
    pub picked: BTreeSet<usize>,
}

impl Picks {
    /// Every change picked but those that lose data.
    pub fn reset(&mut self, diff: &Diff) {
        self.picked = diff
            .changes
            .iter()
            .enumerate()
            .filter(|(_, c)| c.picked_by_default())
            .map(|(i, _)| i)
            .collect();
    }
}

/// A row of the change list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// A group's heading and its changes shown.
    Heading(Group, usize),
    /// Change `i` of the diff.
    Change(usize),
}

/// The list as shown: the changes that pass the group and text filters,
/// under their group's heading, in `GROUPS` order, by object.
pub fn rows(diff: &Diff, picks: &Picks) -> Vec<Row> {
    let text = picks.text.trim().to_lowercase();
    let mut out = Vec::new();
    for (g, group) in GROUPS.iter().enumerate() {
        if picks.group.is_some_and(|only| only != g) {
            continue;
        }
        let mut found: Vec<(&str, usize)> = diff
            .changes
            .iter()
            .enumerate()
            .filter(|(_, c)| c.step.object().0 == *group)
            .filter(|(_, c)| {
                text.is_empty()
                    || c.step.object().1.to_lowercase().contains(&text)
                    || c.step.title().to_lowercase().contains(&text)
            })
            .map(|(i, c)| (c.step.object().1, i))
            .collect();
        if found.is_empty() {
            continue;
        }
        found.sort();
        out.push(Row::Heading(*group, found.len()));
        out.extend(found.into_iter().map(|(_, i)| Row::Change(i)));
    }
    out
}

/// A line of one side's text, and whether the other side lacks it.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub differs: bool,
}

/// Longer texts are marked by line content, not in order.
const ALIGN_MAX: usize = 4_000;

/// Both sides line by line, each line that isn't in the longest run they
/// share marked.
pub fn lines(a: Option<&str>, b: Option<&str>) -> (Vec<Line>, Vec<Line>) {
    let a: Vec<&str> = a.map(|t| t.lines().collect()).unwrap_or_default();
    let b: Vec<&str> = b.map(|t| t.lines().collect()).unwrap_or_default();
    let (keep_a, keep_b) = if a.len() * b.len() <= ALIGN_MAX * ALIGN_MAX / 16 {
        common(&a, &b)
    } else {
        let set_a: BTreeSet<&str> = a.iter().copied().collect();
        let set_b: BTreeSet<&str> = b.iter().copied().collect();
        (
            a.iter().map(|l| set_b.contains(l)).collect(),
            b.iter().map(|l| set_a.contains(l)).collect(),
        )
    };
    let mark = |text: &[&str], keep: Vec<bool>| {
        text.iter()
            .zip(keep)
            .map(|(t, k)| Line {
                text: (*t).to_string(),
                differs: !k,
            })
            .collect()
    };
    (mark(&a, keep_a), mark(&b, keep_b))
}

/// Which lines of each are in a longest common subsequence.
fn common(a: &[&str], b: &[&str]) -> (Vec<bool>, Vec<bool>) {
    let (n, m) = (a.len(), b.len());
    let mut t = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[at(i, j)] = if a[i] == b[j] {
                t[at(i + 1, j + 1)] + 1
            } else {
                t[at(i + 1, j)].max(t[at(i, j + 1)])
            };
        }
    }
    let (mut keep_a, mut keep_b) = (vec![false; n], vec![false; m]);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            keep_a[i] = true;
            keep_b[j] = true;
            i += 1;
            j += 1;
        } else if t[at(i + 1, j)] >= t[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    (keep_a, keep_b)
}

/// A model as a snapshot file's text.
pub fn snapshot_text(m: &SchemaModel) -> Result<String, String> {
    let mut m = m.clone();
    m.version = SCHEMA_MODEL_VERSION;
    serde_json::to_string_pretty(&m).map_err(|e| e.to_string())
}

/// A snapshot file's model; refused when a newer build wrote it.
pub fn read_snapshot(text: &str) -> Result<SchemaModel, String> {
    let m: SchemaModel = serde_json::from_str(text)
        .map_err(|e| format!("This isn't a schema snapshot file: {e}"))?;
    if m.version > SCHEMA_MODEL_VERSION {
        return Err(format!(
            "The snapshot was saved by a newer rust-table (format {}; this one reads up to {SCHEMA_MODEL_VERSION}).",
            m.version
        ));
    }
    if m.server_info().is_none() {
        return Err(format!(
            "The snapshot is of an unknown engine, {}.",
            m.engine
        ));
    }
    Ok(m)
}

/// The script's first lines: which way it goes, from what, and when.
pub fn header(source: &str, target: &str, models: [&SchemaModel; 2], now: &str) -> Vec<String> {
    let [a, b] = models;
    vec![
        format!("Schema diff, made {now}."),
        format!("Makes {target} ({}) match", b.server),
        format!("      {source} ({}).", a.server),
        "Review before running: nothing has been run.".into(),
    ]
}

/// A snapshot file's suggested name: "shop-public-2026-12-16.json".
pub fn snapshot_name(m: &SchemaModel, day: &str) -> String {
    let mut name: String = match &m.schema {
        Some(s) => format!("{}-{s}", m.database),
        None => m.database.clone(),
    };
    // A SQLite database is its file's path: its file name only.
    if let Some(last) = std::path::Path::new(&name).file_stem() {
        name = last.to_string_lossy().into_owned();
    }
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{safe}-{day}.json")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use rt_core::{Definition, ObjectKind};
    use rt_sql::schema_diff::{Change, Danger, Step};

    use super::*;

    fn change(step: Step, danger: Danger) -> Change {
        Change {
            step,
            danger,
            note: None,
        }
    }

    fn view(name: &str) -> Definition {
        Definition {
            kind: ObjectKind::View,
            name: name.into(),
            table: None,
            sql: Some("SELECT 1".into()),
        }
    }

    #[test]
    fn the_list_groups_filters_and_picks_safe_changes() {
        let diff = Diff {
            changes: vec![
                change(Step::CreateDefinition(view("totals")), Danger::None),
                change(
                    Step::DropDefinition(view("old")),
                    Danger::LosesData("drops it"),
                ),
                change(Step::CreateDefinition(view("best")), Danger::None),
            ],
            ..Diff::default()
        };
        let mut picks = Picks::default();
        picks.reset(&diff);
        assert_eq!(picks.picked, BTreeSet::from([0, 2]));
        assert_eq!(
            rows(&diff, &picks),
            [
                Row::Heading(Group::View, 3),
                Row::Change(2),
                Row::Change(1),
                Row::Change(0)
            ]
        );
        picks.text = "TOT".into();
        assert_eq!(
            rows(&diff, &picks),
            [Row::Heading(Group::View, 1), Row::Change(0)]
        );
        picks.text.clear();
        picks.group = Some(0);
        assert!(rows(&diff, &picks).is_empty());
    }

    #[test]
    fn lines_not_shared_are_marked() {
        let (a, b) = lines(Some("a\nb\nc"), Some("a\nx\nc\nd"));
        let marks = |l: &[Line]| l.iter().map(|l| l.differs).collect::<Vec<_>>();
        assert_eq!(marks(&a), [false, true, false]);
        assert_eq!(marks(&b), [false, true, false, true]);
        let (a, b) = lines(None, Some("new"));
        assert!(a.is_empty());
        assert_eq!(marks(&b), [true]);
    }

    #[test]
    fn snapshots_round_trip_and_refuse_newer_ones() {
        let m = SchemaModel {
            engine: "PostgreSQL".into(),
            server: "PostgreSQL 17.2.0".into(),
            database: "shop".into(),
            schema: Some("public".into()),
            definitions: vec![view("v")],
            ..SchemaModel::default()
        };
        let text = snapshot_text(&m).unwrap();
        let back = read_snapshot(&text).unwrap();
        assert_eq!(back.definitions, m.definitions);
        assert_eq!(back.version, SCHEMA_MODEL_VERSION);
        let newer = text.replacen(
            &format!("\"version\": {SCHEMA_MODEL_VERSION}"),
            "\"version\": 999",
            1,
        );
        assert!(read_snapshot(&newer).unwrap_err().contains("newer"));
        assert!(read_snapshot("{}").is_err());
        assert_eq!(
            snapshot_name(&m, "2026-12-16"),
            "shop-public-2026-12-16.json"
        );
        let file = SchemaModel {
            database: "/tmp/my shop.sqlite".into(),
            ..m
        };
        assert_eq!(snapshot_name(&file, "d"), "my-shop-d.json");
    }
}
