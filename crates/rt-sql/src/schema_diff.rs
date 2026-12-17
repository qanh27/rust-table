//! Schema diff: the changes that make one schema (the target) match
//! another (the source), each one a person can leave out, and the script
//! that makes the ones they keep. The script is only ever text: the app
//! opens it in a SQL tab and the usual review runs it.
//!
//! Names match exactly. Constraints and indexes match by what they do (their
//! columns, expression, references), not by name, since two copies of a
//! schema often name them differently. Owners and grants aren't read, so
//! they're never compared. Column order isn't compared either: only MySQL
//! can move a column.

use std::collections::{BTreeMap, BTreeSet};

use rt_core::{
    Check, Column, DbError, Definition, EnumType, ForeignKey, Index, ObjectKind, SchemaModel,
    TableRef, TableSchema, UniqueKey,
};

use crate::dialect::Dialect;
use crate::quote::{quote_ident, quote_literal, quote_table};

/// What the comparison leaves out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// Whitespace in view, routine and trigger text, and in check
    /// expressions and SQLite's table text.
    pub ignore_whitespace: bool,
    /// Table and column comments.
    pub ignore_comments: bool,
    /// Renamed columns the person confirmed: a dropped and an added column
    /// that are one column renamed.
    pub renames: BTreeSet<Rename>,
}

/// A column of `table` that is `from` in the target and `to` in the source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rename {
    pub table: String,
    pub from: String,
    pub to: String,
}

/// What a change risks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    None,
    /// It may take long, or lock the table while it runs: why.
    Slow(&'static str),
    /// It loses data: what.
    LosesData(&'static str),
}

/// One difference, and what making it does.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub step: Step,
    pub danger: Danger,
    /// What else to know: it may fail, or can't be done in full.
    pub note: Option<&'static str>,
}

impl Change {
    /// Picked unless it loses data.
    pub fn picked_by_default(&self) -> bool {
        !matches!(self.danger, Danger::LosesData(_))
    }
}

/// A change to make, with what it needs to be written.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// `sql`: the source's own `CREATE`, where the engine keeps one.
    CreateTable {
        table: TableSchema,
        sql: Option<String>,
    },
    DropTable(TableSchema),
    /// SQLite can't alter columns, keys or checks: the table is made again
    /// from the source's `CREATE`, its rows copied, and the old one dropped.
    RebuildTable {
        from: TableSchema,
        to: TableSchema,
        sql: String,
    },
    AddColumn {
        table: TableSchema,
        column: Column,
    },
    DropColumn {
        table: TableRef,
        column: Column,
    },
    RenameColumn {
        table: TableSchema,
        from: Column,
        to: Column,
    },
    AlterColumn {
        table: TableSchema,
        from: Column,
        to: Column,
    },
    SetPrimaryKey {
        table: TableRef,
        /// The target's key and its name.
        from: Option<(Option<String>, Vec<String>)>,
        to: Option<(Option<String>, Vec<String>)>,
    },
    AddUnique {
        table: TableRef,
        key: UniqueKey,
    },
    DropUnique {
        table: TableRef,
        key: UniqueKey,
    },
    AddForeignKey {
        table: TableRef,
        key: ForeignKey,
    },
    DropForeignKey {
        table: TableRef,
        key: ForeignKey,
    },
    /// A CHECK, or a Postgres EXCLUDE (`exclusion`: its whole clause).
    AddCheck {
        table: TableRef,
        check: Check,
        exclusion: bool,
    },
    DropCheck {
        table: TableRef,
        check: Check,
        exclusion: bool,
    },
    AddIndex {
        table: TableSchema,
        index: Index,
    },
    DropIndex {
        table: TableRef,
        index: Index,
    },
    TableComment {
        table: TableRef,
        from: Option<String>,
        to: Option<String>,
    },
    CreateDefinition(Definition),
    DropDefinition(Definition),
    ReplaceDefinition {
        from: Definition,
        to: Definition,
    },
    CreateEnum(EnumType),
    DropEnum(EnumType),
    /// The labels the source has that the target lacks are added; ones
    /// it lacks stay (Postgres can't remove a label).
    ChangeEnum {
        from: EnumType,
        to: EnumType,
    },
}

/// What the object list groups a change under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Table,
    View,
    Routine,
    Trigger,
    Type,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Table => "Tables",
            Group::View => "Views",
            Group::Routine => "Functions and procedures",
            Group::Trigger => "Triggers",
            Group::Type => "Types",
        }
    }
}

fn definition_group(kind: ObjectKind) -> Group {
    match kind {
        ObjectKind::View | ObjectKind::MaterializedView | ObjectKind::Table => Group::View,
        ObjectKind::Function | ObjectKind::Procedure => Group::Routine,
        ObjectKind::Trigger => Group::Trigger,
    }
}

fn kind_word(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::MaterializedView => "materialized view",
        ObjectKind::Function => "function",
        ObjectKind::Procedure => "procedure",
        ObjectKind::Trigger => "trigger",
    }
}

impl Step {
    /// The group and the object it is on: a table's name, a view's.
    pub fn object(&self) -> (Group, &str) {
        fn table(t: &TableRef) -> (Group, &str) {
            (Group::Table, t.name.as_str())
        }
        match self {
            Step::CreateTable { table: t, .. } | Step::DropTable(t) => table(&t.table),
            Step::RebuildTable { to, .. } => table(&to.table),
            Step::AddColumn { table: t, .. }
            | Step::RenameColumn { table: t, .. }
            | Step::AlterColumn { table: t, .. }
            | Step::AddIndex { table: t, .. } => table(&t.table),
            Step::DropColumn { table: t, .. }
            | Step::SetPrimaryKey { table: t, .. }
            | Step::AddUnique { table: t, .. }
            | Step::DropUnique { table: t, .. }
            | Step::AddForeignKey { table: t, .. }
            | Step::DropForeignKey { table: t, .. }
            | Step::AddCheck { table: t, .. }
            | Step::DropCheck { table: t, .. }
            | Step::DropIndex { table: t, .. }
            | Step::TableComment { table: t, .. } => table(t),
            Step::CreateDefinition(d) | Step::DropDefinition(d) => {
                (definition_group(d.kind), d.name.as_str())
            }
            Step::ReplaceDefinition { to, .. } => (definition_group(to.kind), to.name.as_str()),
            Step::CreateEnum(e) | Step::DropEnum(e) => (Group::Type, e.name.as_str()),
            Step::ChangeEnum { to, .. } => (Group::Type, to.name.as_str()),
        }
    }

    /// The change in a few words: "Add column status", "Drop view totals".
    pub fn title(&self) -> String {
        match self {
            Step::CreateTable { table, .. } => format!("Create table {}", table.table.name),
            Step::DropTable(t) => format!("Drop table {}", t.table.name),
            Step::RebuildTable { to, .. } => format!("Rebuild table {}", to.table.name),
            Step::AddColumn { column, .. } => format!("Add column {}", column.name),
            Step::DropColumn { column, .. } => format!("Drop column {}", column.name),
            Step::RenameColumn { from, to, .. } => {
                format!("Rename column {} to {}", from.name, to.name)
            }
            Step::AlterColumn { from, to, .. } => {
                let mut what = Vec::new();
                if from.ty.engine_name != to.ty.engine_name {
                    what.push(format!(
                        "type {} → {}",
                        from.ty.engine_name, to.ty.engine_name
                    ));
                }
                if from.nullable != to.nullable {
                    what.push(
                        if to.nullable {
                            "NULL allowed"
                        } else {
                            "NOT NULL"
                        }
                        .to_string(),
                    );
                }
                if from.default != to.default || from.generated != to.generated {
                    what.push("default".into());
                }
                if from.identity != to.identity {
                    what.push("identity".into());
                }
                if from.comment != to.comment {
                    what.push("comment".into());
                }
                format!("Change column {}: {}", to.name, what.join(", "))
            }
            Step::SetPrimaryKey {
                to: Some((_, cols)),
                ..
            } => {
                format!("Set primary key ({})", cols.join(", "))
            }
            Step::SetPrimaryKey { to: None, .. } => "Drop primary key".into(),
            Step::AddUnique { key, .. } => format!("Add unique ({})", key.columns.join(", ")),
            Step::DropUnique { key, .. } => format!("Drop unique ({})", key.columns.join(", ")),
            Step::AddForeignKey { key, .. } => format!(
                "Add foreign key ({}) → {}",
                key.columns.join(", "),
                key.references.name
            ),
            Step::DropForeignKey { key, .. } => format!(
                "Drop foreign key ({}) → {}",
                key.columns.join(", "),
                key.references.name
            ),
            Step::AddCheck {
                check, exclusion, ..
            } => format!(
                "Add {} {}",
                if *exclusion { "exclusion" } else { "check" },
                check.name.as_deref().unwrap_or(&check.expression)
            ),
            Step::DropCheck {
                check, exclusion, ..
            } => format!(
                "Drop {} {}",
                if *exclusion { "exclusion" } else { "check" },
                check.name.as_deref().unwrap_or(&check.expression)
            ),
            Step::AddIndex { index, .. } => format!("Add index {}", index.name),
            Step::DropIndex { index, .. } => format!("Drop index {}", index.name),
            Step::TableComment { .. } => "Change the table's comment".into(),
            Step::CreateDefinition(d) => format!("Create {} {}", kind_word(d.kind), d.name),
            Step::DropDefinition(d) => format!("Drop {} {}", kind_word(d.kind), d.name),
            Step::ReplaceDefinition { to, .. } => {
                format!("Change {} {}", kind_word(to.kind), to.name)
            }
            Step::CreateEnum(e) => format!("Create type {}", e.name),
            Step::DropEnum(e) => format!("Drop type {}", e.name),
            Step::ChangeEnum { to, .. } => format!("Change type {}", to.name),
        }
    }
}

/// The comparison's answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diff {
    pub changes: Vec<Change>,
    /// Dropped and added columns that could be one column renamed; each is
    /// a rename only once it is in `Options::renames`.
    pub renames: Vec<Rename>,
    /// Objects not compared, and why: "the server keeps view v's text from
    /// this user".
    pub notes: Vec<String>,
}

/// One object of `m` as SQL, to show beside the other side's: a table's
/// `CREATE` with its indexes and foreign keys, a view's or routine's text,
/// a type's `CREATE TYPE`. `None`: `m` has no such object.
pub fn object_text(d: &Dialect, m: &SchemaModel, group: Group, name: &str) -> Option<String> {
    let statements = match group {
        Group::Table => {
            let t = m.tables.iter().find(|t| t.table.name == name)?;
            let mut out = (d.alter.create_table)(d, t, m.table_sql.get(name).map(String::as_str))
                .unwrap_or_else(|e| vec![format!("-- {e}")]);
            out.extend(
                t.foreign_keys
                    .iter()
                    .map(|f| add_foreign_key(d, &t.table, f)),
            );
            out
        }
        Group::Type => {
            let e = m.enums.iter().find(|e| e.name == name)?;
            vec![format!(
                "CREATE TYPE {} AS ENUM ({})",
                quote_ident(d, &e.name),
                e.labels
                    .iter()
                    .map(|l| quote_literal(d, l))
                    .collect::<Vec<_>>()
                    .join(", ")
            )]
        }
        _ => {
            let def = m
                .definitions
                .iter()
                .find(|x| x.name == name && definition_group(x.kind) == group)?;
            vec![def.sql.clone().unwrap_or_else(|| {
                "-- The server doesn't show this object's text to this user.".into()
            })]
        }
    };
    Some(
        statements
            .iter()
            .map(|s| format!("{};", s.trim_end().trim_end_matches(';')))
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

/// The changes that make `target` match `source`. Both must be of the same
/// engine (MySQL and MariaDB may be compared: their differences are noted).
pub fn diff(
    d: &Dialect,
    source: &SchemaModel,
    target: &SchemaModel,
    o: &Options,
) -> Result<Diff, DbError> {
    let mysql_pair = |e: &str| e == "MySQL" || e == "MariaDB";
    if source.engine != target.engine && !(mysql_pair(&source.engine) && mysql_pair(&target.engine))
    {
        return Err(DbError::other(format!(
            "{} and {} schemas can't be compared: schema diff compares one engine with itself",
            source.engine, target.engine
        )));
    }
    let mut out = Diff::default();
    if source.engine != target.engine {
        out.notes.push(format!(
            "{} and {} spell some types and defaults differently: check those changes.",
            source.engine, target.engine
        ));
    }
    let a: BTreeMap<&str, &TableSchema> = source
        .tables
        .iter()
        .map(|t| (t.table.name.as_str(), t))
        .collect();
    let b: BTreeMap<&str, &TableSchema> = target
        .tables
        .iter()
        .map(|t| (t.table.name.as_str(), t))
        .collect();
    for (name, s) in &a {
        match b.get(name) {
            None => out.changes.push(Change {
                step: Step::CreateTable {
                    table: (*s).clone(),
                    sql: source.table_sql.get(*name).cloned(),
                },
                danger: Danger::None,
                note: None,
            }),
            Some(t) => {
                // The name as written aside: SQLite stores a renamed
                // table's as `"name"`.
                let sql = |m: &SchemaModel| {
                    m.table_sql
                        .get(*name)
                        .map(|s| text_key(&renamed_create(d, s, "t").unwrap_or_default(), o))
                };
                let text_differs = sql(source) != sql(target);
                tables(
                    d,
                    s,
                    t,
                    source.table_sql.get(*name),
                    text_differs,
                    o,
                    &mut out,
                );
            }
        }
    }
    for (name, t) in &b {
        if !a.contains_key(name) {
            out.changes.push(Change {
                step: Step::DropTable((*t).clone()),
                danger: Danger::LosesData("drops the table and its rows"),
                note: None,
            });
        }
    }
    definitions(source, target, o, &mut out);
    enums(source, target, &mut out);
    Ok(out)
}

/// Text as compared: whitespace runs made one space when ignored.
fn text_key(s: &str, o: &Options) -> String {
    if o.ignore_whitespace {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        s.to_string()
    }
}

/// Column `c` as compared: its comment left out when comments are.
fn column_key(c: &Column, o: &Options) -> Column {
    Column {
        comment: if o.ignore_comments {
            None
        } else {
            c.comment.clone()
        },
        enum_labels: Vec::new(),
        ..c.clone()
    }
}

/// Changes to a table in both: `s` is the source's, `t` the target's.
fn tables(
    d: &Dialect,
    s: &TableSchema,
    t: &TableSchema,
    sql: Option<&String>,
    text_differs: bool,
    o: &Options,
    out: &mut Diff,
) {
    let mut changes = Vec::new();
    let table = || t.table.clone();

    // Columns, by name; a confirmed rename pairs a dropped one with an added one.
    let renamed: BTreeMap<&str, &str> = o
        .renames
        .iter()
        .filter(|r| r.table == t.table.name)
        .map(|r| (r.to.as_str(), r.from.as_str()))
        .collect();
    let dropped: Vec<(usize, &Column)> = t
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| s.column(&c.name).is_none())
        .collect();
    let added: Vec<(usize, &Column)> = s
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| t.column(&c.name).is_none())
        .collect();
    for (i, to) in &added {
        if let Some((_, from)) = dropped
            .iter()
            .find(|(j, from)| j == i && from.ty.engine_name == to.ty.engine_name)
        {
            out.renames.push(Rename {
                table: t.table.name.clone(),
                from: from.name.clone(),
                to: to.name.clone(),
            });
        }
    }
    for (_, c) in &added {
        match renamed.get(c.name.as_str()).and_then(|from| t.column(from)) {
            Some(from) if s.column(&from.name).is_none() => {
                changes.push(Change {
                    step: Step::RenameColumn {
                        table: s.clone(),
                        from: from.clone(),
                        to: (*c).clone(),
                    },
                    danger: Danger::None,
                    note: None,
                });
                let was = Column {
                    name: c.name.clone(),
                    ..from.clone()
                };
                if column_key(&was, o) != column_key(c, o) {
                    changes.push(alter_column(s, &was, c));
                }
            }
            _ => changes.push(Change {
                step: Step::AddColumn {
                    table: s.clone(),
                    column: (*c).clone(),
                },
                danger: Danger::None,
                note: (!c.nullable && c.default.is_none() && !c.generated && c.identity.is_none())
                    .then_some("NOT NULL without a default: fails if the table has rows"),
            }),
        }
    }
    let renamed_from: BTreeSet<&str> = renamed
        .iter()
        .filter(|(to, _)| s.column(to).is_some())
        .map(|(_, from)| *from)
        .collect();
    for (_, c) in &dropped {
        if !renamed_from.contains(c.name.as_str()) {
            changes.push(Change {
                step: Step::DropColumn {
                    table: table(),
                    column: (*c).clone(),
                },
                danger: Danger::LosesData("drops the column and its values"),
                note: None,
            });
        }
    }
    for to in &s.columns {
        if let Some(from) = t.column(&to.name)
            && column_key(from, o) != column_key(to, o)
        {
            changes.push(alter_column(s, from, to));
        }
    }

    // The primary key, by its columns.
    if s.primary_key != t.primary_key {
        changes.push(Change {
            step: Step::SetPrimaryKey {
                table: table(),
                from: t
                    .primary_key
                    .clone()
                    .map(|k| (t.primary_key_name.clone(), k)),
                to: s
                    .primary_key
                    .clone()
                    .map(|k| (s.primary_key_name.clone(), k)),
            },
            danger: Danger::Slow("rebuilds the key's index; fails if rows repeat the new key"),
            note: None,
        });
    }

    // Unique keys, foreign keys, checks and indexes, by what they do.
    for u in &s.unique_keys {
        if !t.unique_keys.iter().any(|x| x.columns == u.columns) {
            changes.push(Change {
                step: Step::AddUnique {
                    table: table(),
                    key: u.clone(),
                },
                danger: Danger::None,
                note: Some("fails if rows repeat the key"),
            });
        }
    }
    for u in &t.unique_keys {
        if !s.unique_keys.iter().any(|x| x.columns == u.columns) {
            changes.push(Change {
                step: Step::DropUnique {
                    table: table(),
                    key: u.clone(),
                },
                danger: Danger::None,
                note: None,
            });
        }
    }
    let same_fk = |a: &ForeignKey, b: &ForeignKey| {
        ForeignKey {
            name: None,
            ..a.clone()
        } == ForeignKey {
            name: None,
            ..b.clone()
        }
    };
    for f in &s.foreign_keys {
        if !t.foreign_keys.iter().any(|x| same_fk(x, f)) {
            changes.push(Change {
                step: Step::AddForeignKey {
                    table: table(),
                    key: f.clone(),
                },
                danger: Danger::None,
                note: Some("checks every row; fails if one has no parent"),
            });
        }
    }
    for f in &t.foreign_keys {
        if !s.foreign_keys.iter().any(|x| same_fk(x, f)) {
            changes.push(Change {
                step: Step::DropForeignKey {
                    table: table(),
                    key: f.clone(),
                },
                danger: Danger::None,
                note: None,
            });
        }
    }
    for (exclusion, sc, tc) in [
        (false, &s.checks, &t.checks),
        (true, &s.exclusions, &t.exclusions),
    ] {
        let same = |a: &Check, b: &Check| text_key(&a.expression, o) == text_key(&b.expression, o);
        for c in sc {
            if !tc.iter().any(|x| same(x, c)) {
                changes.push(Change {
                    step: Step::AddCheck {
                        table: table(),
                        check: c.clone(),
                        exclusion,
                    },
                    danger: Danger::None,
                    note: Some("checks every row; fails if one doesn't pass"),
                });
            }
        }
        for c in tc {
            if !sc.iter().any(|x| same(x, c)) {
                changes.push(Change {
                    step: Step::DropCheck {
                        table: table(),
                        check: c.clone(),
                        exclusion,
                    },
                    danger: Danger::None,
                    note: None,
                });
            }
        }
    }
    let same_index = |a: &Index, b: &Index| {
        Index {
            name: String::new(),
            ..a.clone()
        } == Index {
            name: String::new(),
            ..b.clone()
        }
    };
    let mut indexes = Vec::new();
    for i in &s.indexes {
        if !t.indexes.iter().any(|x| same_index(x, i)) {
            indexes.push(Change {
                step: Step::AddIndex {
                    table: s.clone(),
                    index: i.clone(),
                },
                danger: d.alter.index_build.map_or(Danger::None, Danger::Slow),
                note: None,
            });
        }
    }
    for i in &t.indexes {
        if !s.indexes.iter().any(|x| same_index(x, i)) {
            indexes.push(Change {
                step: Step::DropIndex {
                    table: table(),
                    index: i.clone(),
                },
                danger: Danger::None,
                note: None,
            });
        }
    }
    if !o.ignore_comments && s.comment != t.comment {
        changes.push(Change {
            step: Step::TableComment {
                table: table(),
                from: t.comment.clone(),
                to: s.comment.clone(),
            },
            danger: Danger::None,
            note: None,
        });
    }

    if let Some(sql) = sql.filter(|_| d.alter.rebuilds && (!changes.is_empty() || text_differs)) {
        // One change: the table made again, with the source's indexes.
        let lost = t
            .columns
            .iter()
            .any(|c| s.column(&c.name).is_none() && !c.generated);
        out.changes.push(Change {
            step: Step::RebuildTable {
                from: t.clone(),
                to: s.clone(),
                sql: sql.clone(),
            },
            danger: if lost {
                Danger::LosesData("columns the source lacks are dropped with their values")
            } else {
                Danger::Slow("copies every row into a new table")
            },
            note: Some("this engine can't alter a table's columns or keys: it is made again"),
        });
        // Renames can't be confirmed for a table remade whole.
        out.renames.retain(|r| r.table != t.table.name);
        return;
    }
    out.changes.extend(changes);
    out.changes.extend(indexes);
}

fn alter_column(s: &TableSchema, from: &Column, to: &Column) -> Change {
    let danger = if from.ty.engine_name == to.ty.engine_name {
        Danger::None
    } else if from.ty.category != to.ty.category
        || narrows(&from.ty.engine_name, &to.ty.engine_name)
    {
        Danger::LosesData("values that don't fit the new type are cut or refused")
    } else {
        Danger::Slow("may rewrite the table, locking it while it does")
    };
    Change {
        step: Step::AlterColumn {
            table: s.clone(),
            from: from.clone(),
            to: to.clone(),
        },
        danger,
        note: (from.nullable && !to.nullable).then_some("NOT NULL: fails if a row holds NULL"),
    }
}

/// `to` holds less than `from`: a shorter length, a smaller precision or
/// scale, a smaller integer, or bounded text from unbounded.
pub fn narrows(from: &str, to: &str) -> bool {
    let split = |t: &str| {
        let t = t.to_ascii_lowercase();
        let (base, args) = match t.split_once('(') {
            Some((b, rest)) => (
                b.trim().to_string(),
                rest.split(')')
                    .next()
                    .unwrap_or("")
                    .split(',')
                    .filter_map(|a| a.trim().parse::<u64>().ok())
                    .collect::<Vec<_>>(),
            ),
            None => (t.trim().to_string(), Vec::new()),
        };
        (base, args)
    };
    let (fb, fa) = split(from);
    let (tb, ta) = split(to);
    let rank = |b: &str| match b.trim_end_matches(" unsigned") {
        "tinyint" => Some(1),
        "smallint" | "int2" => Some(2),
        "mediumint" => Some(3),
        "int" | "integer" | "int4" => Some(4),
        "bigint" | "int8" => Some(5),
        _ => None,
    };
    if let (Some(f), Some(t)) = (rank(&fb), rank(&tb)) {
        return t < f;
    }
    let unbounded = |b: &str| matches!(b, "text" | "mediumtext" | "longtext" | "clob");
    let bounded = |b: &str| {
        matches!(
            b,
            "varchar" | "character varying" | "char" | "character" | "tinytext" | "nvarchar"
        )
    };
    if unbounded(&fb) && bounded(&tb) {
        return true;
    }
    if fb == tb || (bounded(&fb) && bounded(&tb)) {
        return fa.iter().zip(&ta).any(|(f, t)| t < f) || (fa.is_empty() && !ta.is_empty());
    }
    false
}

/// A definition as matched: its group, name and table.
fn definition_key(d: &Definition) -> (Group, &str, Option<&str>) {
    (
        definition_group(d.kind),
        d.name.as_str(),
        d.table.as_deref(),
    )
}

fn definitions(source: &SchemaModel, target: &SchemaModel, o: &Options, out: &mut Diff) {
    let key = definition_key;
    let a: BTreeMap<_, &Definition> = source.definitions.iter().map(|d| (key(d), d)).collect();
    let b: BTreeMap<_, &Definition> = target.definitions.iter().map(|d| (key(d), d)).collect();
    let hidden = |d: &Definition| {
        format!(
            "{} {}: the server keeps its text from this user, so it wasn't compared.",
            kind_word(d.kind),
            d.name
        )
    };
    for (k, s) in &a {
        match b.get(k) {
            None if s.sql.is_none() => out.notes.push(hidden(s)),
            None => out.changes.push(Change {
                step: Step::CreateDefinition((*s).clone()),
                danger: Danger::None,
                note: None,
            }),
            Some(t) => match (&s.sql, &t.sql) {
                (Some(x), Some(y)) if s.kind == t.kind && text_key(x, o) == text_key(y, o) => {}
                (Some(_), Some(_)) => out.changes.push(Change {
                    step: Step::ReplaceDefinition {
                        from: (*t).clone(),
                        to: (*s).clone(),
                    },
                    danger: if s.kind == ObjectKind::MaterializedView {
                        Danger::Slow("fills the materialized view again")
                    } else {
                        Danger::None
                    },
                    note: None,
                }),
                (None, _) => out.notes.push(hidden(s)),
                (_, None) => out.notes.push(hidden(t)),
            },
        }
    }
    for (k, t) in &b {
        if !a.contains_key(k) {
            out.changes.push(Change {
                step: Step::DropDefinition((*t).clone()),
                danger: Danger::None,
                note: None,
            });
        }
    }
}

fn enums(source: &SchemaModel, target: &SchemaModel, out: &mut Diff) {
    for s in &source.enums {
        match target.enums.iter().find(|t| t.name == s.name) {
            None => out.changes.push(Change {
                step: Step::CreateEnum(s.clone()),
                danger: Danger::None,
                note: None,
            }),
            Some(t) if t.labels != s.labels => out.changes.push(Change {
                step: Step::ChangeEnum {
                    from: t.clone(),
                    to: s.clone(),
                },
                danger: Danger::None,
                note: t
                    .labels
                    .iter()
                    .any(|l| !s.labels.contains(l))
                    .then_some("labels the source lacks stay: Postgres can't remove one"),
            }),
            Some(_) => {}
        }
    }
    for t in &target.enums {
        if !source.enums.iter().any(|s| s.name == t.name) {
            out.changes.push(Change {
                step: Step::DropEnum(t.clone()),
                danger: Danger::None,
                note: Some("fails while a column uses the type"),
            });
        }
    }
}

/// A table's `CREATE` and its indexes' (`sql`: the stored `CREATE`).
pub(crate) type CreateTable =
    fn(&Dialect, &TableSchema, Option<&str>) -> Result<Vec<String>, DbError>;

/// How one engine writes each change: `Dialect::alter`.
#[derive(Debug)]
pub(crate) struct Alter {
    /// DDL runs in a transaction (Postgres, SQLite), so the script is one.
    pub transactional: bool,
    /// Columns, keys and checks change by making the table again (SQLite,
    /// DuckDB).
    pub rebuilds: bool,
    /// Statements before and after a script that rebuilds a table: SQLite
    /// stops checking foreign keys while the old table is dropped.
    pub around_rebuild: Option<(&'static str, &'static str)>,
    /// Why building an index may hold up writes, where it does.
    pub index_build: Option<&'static str>,
    /// What the script's header says about running it.
    pub header: &'static [&'static str],
    /// A new table without its foreign keys, with its indexes and comments;
    /// `sql`: the server's own `CREATE` where the model keeps it.
    pub create_table: CreateTable,
    pub add_column: fn(&Dialect, &TableSchema, &Column) -> Vec<String>,
    /// `from` made `to` (same name), in a table like `table`.
    pub alter_column: fn(&Dialect, &TableSchema, &Column, &Column) -> Vec<String>,
    /// Drops the primary key, named `name` where the catalog said.
    pub drop_primary_key: fn(&Dialect, &TableRef, Option<&str>) -> String,
    pub drop_unique: fn(&Dialect, &TableRef, &str) -> String,
    pub drop_foreign_key: fn(&Dialect, &TableRef, &str) -> String,
    pub drop_check: fn(&Dialect, &TableRef, &str) -> String,
    pub create_index: fn(&Dialect, &TableSchema, &Index) -> String,
    pub drop_index: fn(&Dialect, &TableRef, &Index) -> String,
    pub table_comment: fn(&Dialect, &TableRef, Option<&str>) -> String,
    /// The statement that drops a definition in `schema`.
    pub drop_definition: fn(&Dialect, &Definition, Option<&str>) -> String,
    /// A changed function or procedure's text replaces it (`CREATE OR
    /// REPLACE`): it isn't dropped first.
    pub replaces_routines: bool,
}

/// The script that makes the `changes` in the target: ordered so each
/// statement finds what it needs (definitions that depend on what changes
/// dropped first and made again last, foreign keys last), in one
/// transaction where the engine has transactional DDL. `header` lines go
/// first, as comments.
pub fn script(
    d: &Dialect,
    changes: &[&Change],
    source: &SchemaModel,
    target: &SchemaModel,
    header: &[String],
) -> Result<String, DbError> {
    let a = d.alter;
    let schema = target.schema.as_deref();
    let at = |t: &TableRef| TableRef {
        database: None,
        schema: target.schema.clone(),
        name: t.name.clone(),
    };
    let tq = |t: &TableRef| quote_table(d, &at(t));
    let q = |n: &str| quote_ident(d, n);
    let in_schema = |t: &TableSchema| TableSchema {
        table: at(&t.table),
        foreign_keys: t
            .foreign_keys
            .iter()
            .map(|f| ForeignKey {
                // A reference into the source's own schema is into the target's.
                references: if f.references.schema == source.schema {
                    TableRef {
                        schema: target.schema.clone(),
                        ..f.references.clone()
                    }
                } else {
                    f.references.clone()
                },
                ..f.clone()
            })
            .collect(),
        ..t.clone()
    };

    // Phases, in the order they run.
    let mut drop_defs = Vec::new();
    let mut drop_keys = Vec::new();
    let mut types = Vec::new();
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    let mut keys = Vec::new();
    let mut create_defs: Vec<&Definition> = Vec::new();
    let mut foreign = Vec::new();
    let mut drops = Vec::new();
    let mut lost = Vec::new();
    let mut rebuilt = false;

    for c in changes {
        if let Danger::LosesData(_) = c.danger {
            lost.push(c.step.title());
        }
        match &c.step {
            Step::CreateTable { table: t, sql } => {
                let t = in_schema(t);
                let bare = TableSchema {
                    foreign_keys: Vec::new(),
                    ..t.clone()
                };
                tables.extend((a.create_table)(d, &bare, sql.as_deref())?);
                // A stored CREATE (SQLite) has its foreign keys in it.
                if sql.is_none() {
                    for f in &t.foreign_keys {
                        foreign.push(add_foreign_key(d, &t.table, f));
                    }
                }
            }
            Step::DropTable(t) => {
                if !a.rebuilds {
                    for f in &t.foreign_keys {
                        if let Some(n) = &f.name {
                            drop_keys.push((a.drop_foreign_key)(d, &at(&t.table), n));
                        }
                    }
                }
                drops.push(crate::ddl::drop(
                    d,
                    &at(&t.table),
                    rt_core::TableKind::Table,
                ));
            }
            Step::RebuildTable { from, to, sql } => {
                rebuilt = true;
                columns.extend(rebuild(d, from, &in_schema(to), sql)?);
                // Dropping the old table dropped its triggers: the ones no
                // picked change drops or replaces are made again.
                let changed: BTreeSet<&str> = changes
                    .iter()
                    .filter_map(|c| match &c.step {
                        Step::DropDefinition(x) | Step::ReplaceDefinition { from: x, .. } => {
                            Some(x.name.as_str())
                        }
                        _ => None,
                    })
                    .collect();
                columns.extend(
                    target
                        .definitions
                        .iter()
                        .filter(|x| x.kind == ObjectKind::Trigger)
                        .filter(|x| x.table.as_deref() == Some(to.table.name.as_str()))
                        .filter(|x| !changed.contains(x.name.as_str()))
                        .filter_map(|x| x.sql.clone()),
                );
            }
            Step::AddColumn { table, column } => {
                columns.extend((a.add_column)(d, &in_schema(table), column));
            }
            Step::DropColumn { table, column } => columns.push(format!(
                "ALTER TABLE {} DROP COLUMN {}",
                tq(table),
                q(&column.name)
            )),
            Step::RenameColumn { table, from, to } => columns.push(format!(
                "ALTER TABLE {} RENAME COLUMN {} TO {}",
                tq(&table.table),
                q(&from.name),
                q(&to.name)
            )),
            Step::AlterColumn { table, from, to } => {
                columns.extend((a.alter_column)(d, &in_schema(table), from, to));
            }
            Step::SetPrimaryKey { table, from, to } => {
                if from.is_some() {
                    drop_keys.push((a.drop_primary_key)(
                        d,
                        &at(table),
                        from.as_ref().and_then(|f| f.0.as_deref()),
                    ));
                }
                if let Some((name, cols)) = to {
                    keys.push(format!(
                        "ALTER TABLE {} ADD {}PRIMARY KEY ({})",
                        tq(table),
                        constraint(d, name.as_deref()),
                        list(d, cols)
                    ));
                }
            }
            Step::AddUnique { table, key } => keys.push(format!(
                "ALTER TABLE {} ADD {}UNIQUE ({})",
                tq(table),
                constraint(d, key.name.as_deref()),
                list(d, &key.columns)
            )),
            Step::DropUnique { table, key } => {
                drop_keys.push((a.drop_unique)(
                    d,
                    &at(table),
                    &named(key.name.as_deref(), "unique key")?,
                ));
            }
            Step::AddForeignKey { table, key } => {
                let t = in_schema(&TableSchema {
                    table: table.clone(),
                    foreign_keys: vec![key.clone()],
                    ..empty_table()
                });
                foreign.push(add_foreign_key(d, &t.table, &t.foreign_keys[0]));
            }
            Step::DropForeignKey { table, key } => drop_keys.push((a.drop_foreign_key)(
                d,
                &at(table),
                &named(key.name.as_deref(), "foreign key")?,
            )),
            Step::AddCheck {
                table,
                check,
                exclusion,
            } => keys.push(if *exclusion {
                format!(
                    "ALTER TABLE {} ADD {}{}",
                    tq(table),
                    constraint(d, check.name.as_deref()),
                    check.expression
                )
            } else {
                format!(
                    "ALTER TABLE {} ADD {}CHECK ({})",
                    tq(table),
                    constraint(d, check.name.as_deref()),
                    check.expression
                )
            }),
            Step::DropCheck { table, check, .. } => drop_keys.push((a.drop_check)(
                d,
                &at(table),
                &named(check.name.as_deref(), "check")?,
            )),
            Step::AddIndex { table, index } => {
                keys.push((a.create_index)(d, &in_schema(table), index))
            }
            Step::DropIndex { table, index } => {
                drop_keys.push((a.drop_index)(d, &at(table), index))
            }
            Step::TableComment { table, to, .. } => {
                keys.push((a.table_comment)(d, &at(table), to.as_deref()))
            }
            Step::CreateDefinition(def) => create_defs.push(def),
            Step::DropDefinition(def) => drop_defs.push(def),
            Step::ReplaceDefinition { from, to } => {
                let routine = matches!(to.kind, ObjectKind::Function | ObjectKind::Procedure);
                if !(routine && a.replaces_routines) {
                    drop_defs.push(from);
                }
                create_defs.push(to);
            }
            Step::CreateEnum(e) => types.push(format!(
                "CREATE TYPE {} AS ENUM ({})",
                tq(&TableRef::new(&e.name)),
                e.labels
                    .iter()
                    .map(|l| quote_literal(d, l))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Step::DropEnum(e) => drops.push(format!("DROP TYPE {}", tq(&TableRef::new(&e.name)))),
            Step::ChangeEnum { from, to } => {
                let mut have = from.labels.clone();
                for (i, l) in to.labels.iter().enumerate() {
                    if have.contains(l) {
                        continue;
                    }
                    let place = match to.labels[..i].iter().rev().find(|p| have.contains(p)) {
                        Some(p) => format!(" AFTER {}", quote_literal(d, p)),
                        None => match have.first() {
                            Some(first) => format!(" BEFORE {}", quote_literal(d, first)),
                            None => String::new(),
                        },
                    };
                    types.push(format!(
                        "ALTER TYPE {} ADD VALUE {}{place}",
                        tq(&TableRef::new(&to.name)),
                        quote_literal(d, l)
                    ));
                    have.push(l.clone());
                }
            }
        }
    }

    // Definitions dropped: triggers, then views (dependents first), then
    // routines; made again in the other order.
    let order = |defs: &mut Vec<&Definition>| {
        let views: Vec<&Definition> = defs
            .iter()
            .copied()
            .filter(|x| definition_group(x.kind) == Group::View)
            .collect();
        let sorted = by_dependency(&views);
        defs.sort_by_key(|x| match definition_group(x.kind) {
            Group::Routine => (0, 0),
            Group::View => (1, sorted.iter().position(|v| v.name == x.name).unwrap_or(0)),
            _ => (2, 0),
        });
    };
    order(&mut create_defs);
    order(&mut drop_defs);
    drop_defs.reverse();

    let mut body: Vec<String> = Vec::new();
    body.extend(drop_defs.iter().map(|x| (a.drop_definition)(d, x, schema)));
    body.extend(drop_keys);
    body.extend(types);
    body.extend(tables);
    body.extend(columns);
    body.extend(keys);
    for def in &create_defs {
        if let Some(sql) = &def.sql {
            body.push(sql.clone());
        }
    }
    body.extend(foreign);
    body.extend(drops);

    let mut out = String::new();
    for h in header {
        out.push_str(&format!("-- {h}\n"));
    }
    for h in a.header {
        out.push_str(&format!("-- {h}\n"));
    }
    if !lost.is_empty() {
        out.push_str("-- These changes lose data:\n");
        for l in &lost {
            out.push_str(&format!("--   {l}\n"));
        }
    }
    out.push('\n');
    if body.is_empty() {
        out.push_str("-- No changes picked.\n");
        return Ok(out);
    }
    let around = a.around_rebuild.filter(|_| rebuilt);
    if let Some((before, _)) = around {
        out.push_str(&format!("{before};\n\n"));
    }
    if a.transactional {
        out.push_str("BEGIN;\n\n");
    }
    for s in &body {
        out.push_str(s.trim_end());
        out.push_str(";\n\n");
    }
    if a.transactional {
        out.push_str("COMMIT;\n");
    }
    if let Some((_, after)) = around {
        out.push_str(&format!("\n{after};\n"));
    }
    Ok(out)
}

/// How SQLite and DuckDB change a table: a new one from the source's
/// `CREATE`, the shared columns' rows copied in, the old one dropped and
/// the new one renamed, then what `create_table` makes after a `CREATE`
/// (indexes; DuckDB's comments). Triggers on it are definitions of their
/// own, made again with the others. Names are in the target's schema.
fn rebuild(
    d: &Dialect,
    from: &TableSchema,
    to: &TableSchema,
    sql: &str,
) -> Result<Vec<String>, DbError> {
    let temp = TableRef {
        database: None,
        schema: to.table.schema.clone(),
        name: format!("{}__new", to.table.name),
    };
    let create = create_as(d, sql, &quote_table(d, &temp))
        .ok_or_else(|| DbError::other(format!("{}'s CREATE couldn't be read", to.table.name)))?;
    let shared: Vec<String> = to
        .columns
        .iter()
        .filter(|c| !c.generated)
        .filter(|c| from.column(&c.name).is_some_and(|f| !f.generated))
        .map(|c| quote_ident(d, &c.name))
        .collect();
    let table = quote_table(
        d,
        &TableRef {
            database: None,
            ..to.table.clone()
        },
    );
    let mut out = vec![create];
    if !shared.is_empty() {
        out.push(format!(
            "INSERT INTO {} ({cols}) SELECT {cols} FROM {table}",
            quote_table(d, &temp),
            cols = shared.join(", ")
        ));
    }
    out.push(format!("DROP TABLE {table}"));
    out.push(format!(
        "ALTER TABLE {} RENAME TO {}",
        quote_table(d, &temp),
        quote_ident(d, &to.table.name)
    ));
    out.extend(
        (d.alter.create_table)(d, to, Some(sql))?
            .into_iter()
            .skip(1),
    );
    Ok(out)
}

// Where columns, keys and checks change by a rebuild, the engine's
// statements for them are never asked for.
pub(crate) fn rebuilt(_: &Dialect, _: &TableSchema, _: &Column, _: &Column) -> Vec<String> {
    Vec::new()
}

pub(crate) fn rebuilt_key(_: &Dialect, t: &TableRef, _: Option<&str>) -> String {
    format!("-- {}: rebuilt", t.name)
}

pub(crate) fn rebuilt_named(_: &Dialect, t: &TableRef, _: &str) -> String {
    format!("-- {}: rebuilt", t.name)
}

/// `sql`, a `CREATE TABLE`, naming the table `name`.
fn renamed_create(d: &Dialect, sql: &str, name: &str) -> Option<String> {
    replace_name(d, sql, &quote_ident(d, name), false)
}

/// `sql`, a `CREATE TABLE`, naming the table `quoted`, written as it is
/// (with its schema): what it named before goes, schema and all.
pub(crate) fn create_as(d: &Dialect, sql: &str, quoted: &str) -> Option<String> {
    replace_name(d, sql, quoted, true)
}

/// `sql` with its table's name, or its whole `schema.name` (`whole`), as
/// `quoted`.
fn replace_name(d: &Dialect, sql: &str, quoted: &str, whole: bool) -> Option<String> {
    use crate::tokens::{TokenKind, tokenize};
    let tokens: Vec<_> = tokenize(d, sql)
        .into_iter()
        .filter(|t| !t.is_trivia() && t.kind != TokenKind::Whitespace)
        .collect();
    let mut i = 0;
    let word = |i: usize, w: &str| {
        tokens
            .get(i)
            .is_some_and(|t| t.kind == TokenKind::Word && t.text(sql).eq_ignore_ascii_case(w))
    };
    if !word(0, "CREATE") {
        return None;
    }
    i += 1;
    while !word(i, "TABLE") {
        i += 1;
        if i > 3 {
            return None;
        }
    }
    i += 1;
    if word(i, "IF") && word(i + 1, "NOT") && word(i + 2, "EXISTS") {
        i += 3;
    }
    let first_name = i;
    // `schema.name`: the name is the last part.
    while tokens.get(i + 1).is_some_and(|t| t.text(sql) == ".") {
        i += 2;
    }
    let last = *tokens.get(i)?;
    let from = if whole {
        tokens.get(first_name)?
    } else {
        &last
    };
    Some(format!(
        "{}{quoted}{}",
        &sql[..from.start],
        &sql[last.end..]
    ))
}

/// Views sorted so each comes after the views its text names.
fn by_dependency<'a>(views: &[&'a Definition]) -> Vec<&'a Definition> {
    let mut out: Vec<&Definition> = Vec::new();
    let mut left: Vec<&Definition> = views.to_vec();
    let names = |v: &Definition, other: &Definition| {
        v.name != other.name && v.sql.as_deref().is_some_and(|s| mentions(s, &other.name))
    };
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|v| !left.iter().any(|o| names(v, o)))
            .unwrap_or(0);
        out.push(left.remove(ready));
    }
    out
}

/// `sql` names `name` as a word (quoted or not).
fn mentions(sql: &str, name: &str) -> bool {
    sql.match_indices(name).any(|(i, _)| {
        let before = sql[..i].chars().next_back();
        let after = sql[i + name.len()..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        edge(before) && edge(after)
    })
}

fn empty_table() -> TableSchema {
    TableSchema {
        table: TableRef::new(""),
        kind: rt_core::TableKind::Table,
        columns: Vec::new(),
        primary_key: None,
        primary_key_name: None,
        unique_keys: Vec::new(),
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        exclusions: Vec::new(),
        comment: None,
        triggers: Vec::new(),
    }
}

fn named(name: Option<&str>, what: &str) -> Result<String, DbError> {
    name.map(str::to_string)
        .ok_or_else(|| DbError::other(format!("the {what} has no name to drop it by")))
}

pub(crate) fn constraint(d: &Dialect, name: Option<&str>) -> String {
    name.map(|n| format!("CONSTRAINT {} ", quote_ident(d, n)))
        .unwrap_or_default()
}

pub(crate) fn list(d: &Dialect, cols: &[String]) -> String {
    cols.iter()
        .map(|c| quote_ident(d, c))
        .collect::<Vec<_>>()
        .join(", ")
}

/// An index's parts as MySQL and SQLite list them (a column's name, with
/// any prefix length or DESC after it, or an expression in parentheses),
/// each column's name quoted.
pub(crate) fn index_columns(d: &Dialect, s: &TableSchema, i: &Index) -> String {
    i.columns
        .iter()
        .map(|part| {
            if part.starts_with('(') {
                return part.clone();
            }
            // The longest column name the part starts with.
            match s
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .filter(|n| {
                    part.starts_with(n)
                        && part[n.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| c == '(' || c == ' ')
                })
                .max_by_key(|n| n.len())
            {
                Some(n) => format!("{}{}", quote_ident(d, n), &part[n.len()..]),
                None => part.clone(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn add_foreign_key(d: &Dialect, table: &TableRef, f: &ForeignKey) -> String {
    let mut s = format!(
        "ALTER TABLE {} ADD {}FOREIGN KEY ({}) REFERENCES {} ({})",
        quote_table(d, table),
        constraint(d, f.name.as_deref()),
        list(d, &f.columns),
        quote_table(d, &f.references),
        list(d, &f.referenced_columns)
    );
    if let Some(a) = &f.on_update {
        s.push_str(&format!(" ON UPDATE {a}"));
    }
    if let Some(a) = &f.on_delete {
        s.push_str(&format!(" ON DELETE {a}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use rt_core::{ColumnType, Product, ServerInfo, TableKind, TypeCategory, Version};

    use super::*;

    fn pg() -> Dialect {
        Dialect::for_server(&ServerInfo {
            product: Product::Postgres,
            version: Version::new(17, 2, 0),
        })
        .unwrap()
    }

    fn sqlite() -> Dialect {
        Dialect::for_server(&ServerInfo {
            product: Product::Sqlite,
            version: Version::new(3, 54, 1),
        })
        .unwrap()
    }

    fn col(name: &str, ty: &str, category: TypeCategory) -> Column {
        Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: ty.into(),
                category,
            },
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        }
    }

    fn table(name: &str, columns: Vec<Column>) -> TableSchema {
        TableSchema {
            table: TableRef::in_schema("public", name),
            kind: TableKind::Table,
            columns,
            ..empty_table()
        }
    }

    fn model(tables: Vec<TableSchema>, definitions: Vec<Definition>) -> SchemaModel {
        SchemaModel {
            engine: "PostgreSQL".into(),
            schema: Some("public".into()),
            tables,
            definitions,
            ..SchemaModel::default()
        }
    }

    fn view(name: &str, sql: &str) -> Definition {
        Definition {
            kind: ObjectKind::View,
            name: name.into(),
            table: None,
            sql: Some(sql.into()),
        }
    }

    fn titles(d: &Diff) -> Vec<String> {
        d.changes.iter().map(|c| c.step.title()).collect()
    }

    #[test]
    fn a_dropped_and_added_column_in_one_place_may_be_a_rename() {
        use TypeCategory::{Numeric, Text};
        let target = model(
            vec![table(
                "t",
                vec![col("id", "integer", Numeric), col("name", "text", Text)],
            )],
            vec![],
        );
        let source = model(
            vec![table(
                "t",
                vec![
                    col("id", "integer", Numeric),
                    col("full_name", "text", Text),
                ],
            )],
            vec![],
        );
        let found = diff(&pg(), &source, &target, &Options::default()).unwrap();
        assert_eq!(titles(&found), ["Add column full_name", "Drop column name"]);
        let rename = Rename {
            table: "t".into(),
            from: "name".into(),
            to: "full_name".into(),
        };
        assert_eq!(found.renames, std::slice::from_ref(&rename));
        // Dropping loses data: not picked unless asked for.
        assert!(!found.changes[1].picked_by_default());
        let o = Options {
            renames: BTreeSet::from([rename]),
            ..Options::default()
        };
        let found = diff(&pg(), &source, &target, &o).unwrap();
        assert_eq!(titles(&found), ["Rename column name to full_name"]);
    }

    #[test]
    fn types_that_hold_less_lose_data() {
        for (from, to, loses) in [
            ("varchar(30)", "varchar(20)", true),
            ("varchar(20)", "varchar(30)", false),
            ("numeric(12,2)", "numeric(10,2)", true),
            ("numeric(10,2)", "numeric(10,1)", true),
            ("bigint", "integer", true),
            ("int", "bigint", false),
            ("text", "character varying(50)", true),
            ("character varying(50)", "text", false),
            ("varchar", "varchar(10)", true),
        ] {
            assert_eq!(narrows(from, to), loses, "{from} → {to}");
        }
        let c = alter_column(
            &table("t", vec![]),
            &col("n", "text", TypeCategory::Text),
            &col("n", "integer", TypeCategory::Numeric),
        );
        assert!(matches!(c.danger, Danger::LosesData(_)), "{c:?}");
    }

    #[test]
    fn whitespace_and_comments_can_be_left_out() {
        let mut a = model(vec![], vec![view("v", "SELECT  1\n  AS x")]);
        let b = model(vec![], vec![view("v", "SELECT 1 AS x")]);
        assert_eq!(
            titles(&diff(&pg(), &a, &b, &Options::default()).unwrap()),
            ["Change view v"]
        );
        let o = Options {
            ignore_whitespace: true,
            ..Options::default()
        };
        assert!(diff(&pg(), &a, &b, &o).unwrap().changes.is_empty());

        let mut c = col("n", "text", TypeCategory::Text);
        c.comment = Some("note".into());
        a.tables = vec![table("t", vec![c.clone()])];
        let mut b = model(
            vec![table("t", vec![col("n", "text", TypeCategory::Text)])],
            vec![],
        );
        b.definitions = a.definitions.clone();
        assert_eq!(
            titles(&diff(&pg(), &a, &b, &Options::default()).unwrap()),
            ["Change column n: comment"]
        );
        let o = Options {
            ignore_comments: true,
            ..Options::default()
        };
        assert!(diff(&pg(), &a, &b, &o).unwrap().changes.is_empty());
    }

    #[test]
    fn engines_must_match() {
        let a = model(vec![], vec![]);
        let b = SchemaModel {
            engine: "MySQL".into(),
            ..model(vec![], vec![])
        };
        assert!(diff(&pg(), &a, &b, &Options::default()).is_err());
        let c = SchemaModel {
            engine: "MariaDB".into(),
            ..model(vec![], vec![])
        };
        let found = diff(&pg(), &b, &c, &Options::default()).unwrap();
        assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
    }

    #[test]
    fn views_are_made_after_the_views_they_read() {
        let a = view("a", "SELECT * FROM b JOIN c USING (id)");
        let b = view("b", "SELECT * FROM c");
        let c = view("c", "SELECT 1 AS id");
        let sorted: Vec<&str> = by_dependency(&[&a, &b, &c])
            .iter()
            .map(|v| v.name.as_str())
            .collect();
        assert_eq!(sorted, ["c", "b", "a"]);
        assert!(mentions("FROM \"orders\" o", "orders"));
        assert!(!mentions("FROM orders_old", "orders"));
    }

    #[test]
    fn a_rebuild_names_the_new_table() {
        let d = sqlite();
        assert_eq!(
            renamed_create(&d, "CREATE TABLE \"a b\" (x)", "t__new").as_deref(),
            Some("CREATE TABLE \"t__new\" (x)")
        );
        assert_eq!(
            renamed_create(&d, "create temp table if not exists main.t(x)", "n").as_deref(),
            Some("create temp table if not exists main.\"n\"(x)")
        );
        assert_eq!(renamed_create(&d, "CREATE VIEW v AS SELECT 1", "n"), None);
    }

    #[test]
    fn nothing_picked_says_so() {
        let m = model(vec![], vec![]);
        let text = script(&pg(), &[], &m, &m, &["A → B".into()]).unwrap();
        assert_eq!(
            text,
            "-- A → B\n-- One transaction: if a statement fails, nothing changes.\n\n-- No changes picked.\n"
        );
    }
}
