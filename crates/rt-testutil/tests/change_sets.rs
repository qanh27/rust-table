//! Random table + random change set → `change_set_sql` → run in one
//! transaction on a real engine → the table must equal an independent
//! in-memory model of the edits. Every UPDATE and DELETE must change
//! exactly one row. With "only if unchanged", a row changed by someone else
//! after it was loaded makes the commit fail and roll back.
//!
//! Cases come from a seeded generator, so a failure names its seed and
//! replays exactly. Case counts: `RT_CHANGESET_CASES_SQLITE` and
//! `RT_CHANGESET_CASES` (per server). CI sets 10,000 and 1,000 (`ci.yml`);
//! the defaults, 2,000 and 200, keep a local run near 25 s. Servers whose
//! `RT_TEST_*` URL is unset are skipped.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use rt_core::{ChangeSet, TableRef, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_sql::Dialect;

mod common;
use rt_sql::write::{WriteError, change_set_sql};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

/// xorshift64*: small, seeded, the same on every machine.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ty {
    Int,
    Text,
    Json,
}

/// A case's table: key columns first (INT), then the others.
#[derive(Debug)]
struct Table {
    keys: usize,
    others: Vec<Ty>,
}

impl Table {
    fn width(&self) -> usize {
        self.keys + self.others.len()
    }
    fn ty(&self, col: usize) -> Ty {
        if col < self.keys {
            Ty::Int
        } else {
            self.others[col - self.keys]
        }
    }
    fn name(&self, col: usize) -> String {
        if col < self.keys {
            format!("k{col}")
        } else {
            format!("c{}", col - self.keys)
        }
    }
    fn create(&self) -> String {
        let cols: Vec<String> = (0..self.width())
            .map(|c| {
                let ty = match self.ty(c) {
                    Ty::Int => "INT",
                    Ty::Text => "VARCHAR(20)",
                    Ty::Json => "JSON",
                };
                let null = if c < self.keys { " NOT NULL" } else { "" };
                format!("{} {ty}{null}", self.name(c))
            })
            .collect();
        let key: Vec<String> = (0..self.keys).map(|c| self.name(c)).collect();
        format!(
            "CREATE TABLE rt_cs ({}, PRIMARY KEY ({}))",
            cols.join(", "),
            key.join(", ")
        )
    }
}

/// A value for column `col` of type `ty`; never NULL in a key column.
fn value(rng: &mut Rng, ty: Ty, key: bool) -> Value {
    if !key && rng.chance(20) {
        return Value::Null;
    }
    match ty {
        Ty::Int => Value::Text((rng.below(7) as i64 - 3).to_string().into()),
        Ty::Text => {
            // "a", "b", "B" and "a " differ only in case or a trailing
            // space, which MySQL's `=` ignores: "only if unchanged" must not.
            const WORDS: &[&str] = &[
                "",
                "a",
                "b",
                "B",
                "a ",
                "it's",
                "back\\slash",
                "naïve",
                "%_",
                "x y",
            ];
            Value::Text(WORDS[rng.below(WORDS.len())].into())
        }
        Ty::Json => {
            // As MySQL prints JSON, so every engine reads back the same text.
            const DOCS: &[&str] = &[
                "{}",
                "[]",
                "[1, 2]",
                "{\"a\": 1}",
                "{\"a\": 2}",
                "{\"b\": \"x y\"}",
            ];
            Value::Text(DOCS[rng.below(DOCS.len())].into())
        }
    }
}

/// A literal for the setup INSERTs, quoted as the app quotes.
fn literal(d: &Dialect, v: &Value) -> String {
    match v {
        Value::Text(t) => rt_sql::quote_literal(d, t),
        _ => "NULL".into(),
    }
}

/// What a case does to its change set, and what the model expects.
#[derive(Debug, Clone)]
enum Op {
    Edit {
        row: usize,
        col: usize,
        value: Value,
    },
    Delete {
        row: usize,
    },
    Undelete {
        row: usize,
    },
    Revert {
        row: usize,
    },
    Insert {
        cells: Vec<(usize, Value)>,
    },
    EditNew {
        nth: usize,
        col: usize,
        value: Option<Value>,
    },
    DeleteNew {
        nth: usize,
    },
}

/// The independent model: each loaded row's pending values and whether
/// it is deleted; the new rows' cells.
struct Model {
    loaded: Vec<Vec<Value>>,
    pending: Vec<Vec<Value>>,
    deleted: Vec<bool>,
    /// (change set id, cells) of new rows still pending.
    new_rows: Vec<(u64, BTreeMap<usize, Value>)>,
}

impl Model {
    /// The table after a successful commit, sorted by key.
    fn after(&self, width: usize) -> Vec<Vec<Value>> {
        let mut rows: Vec<Vec<Value>> = self
            .pending
            .iter()
            .zip(&self.deleted)
            .filter(|(_, d)| !**d)
            .map(|(r, _)| r.clone())
            .collect();
        for (_, cells) in &self.new_rows {
            rows.push(
                (0..width)
                    .map(|c| cells.get(&c).cloned().unwrap_or(Value::Null))
                    .collect(),
            );
        }
        sort(&mut rows);
        rows
    }
}

fn sort(rows: &mut [Vec<Value>]) {
    rows.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
}

struct Case {
    table: Table,
    loaded: Vec<Vec<Value>>,
    ops: Vec<Op>,
    only_if_unchanged: bool,
    /// Someone else's change after loading: (row, column, value).
    concurrent: Option<(usize, usize, Value)>,
}

fn case(seed: u64) -> Case {
    let mut rng = Rng::new(seed);
    let keys = 1 + usize::from(rng.chance(30));
    let others = (0..1 + rng.below(3))
        .map(|_| match rng.below(5) {
            0 | 1 => Ty::Int,
            2 | 3 => Ty::Text,
            _ => Ty::Json,
        })
        .collect();
    let table = Table { keys, others };
    // Unique keys: row i is (i) or (i / 2, i % 2).
    let n = rng.below(7);
    let loaded: Vec<Vec<Value>> = (0..n)
        .map(|i| {
            (0..table.width())
                .map(|c| match (c < keys, keys) {
                    (true, 1) => Value::Text((i + 1).to_string().into()),
                    (true, _) => Value::Text(if c == 0 { i / 2 } else { i % 2 }.to_string().into()),
                    (false, _) => value(&mut rng, table.ty(c), false),
                })
                .collect()
        })
        .collect();
    let mut ops = Vec::new();
    let mut inserted = 0;
    for _ in 0..rng.below(9) {
        let pick = rng.below(10);
        let op = match pick {
            0..=3 if n > 0 => {
                let (row, col) = (rng.below(n), rng.below(table.width()));
                // A key edit takes a value no other row has: 100 + row.
                let value = if col < keys {
                    Value::Text((100 + row * 2 + col).to_string().into())
                } else {
                    value(&mut rng, table.ty(col), false)
                };
                Op::Edit { row, col, value }
            }
            4 if n > 0 => Op::Delete { row: rng.below(n) },
            5 if n > 0 => Op::Undelete { row: rng.below(n) },
            6 if n > 0 => Op::Revert { row: rng.below(n) },
            7 | 8 => {
                // New rows' keys: 200 + n, unique.
                let mut cells: Vec<(usize, Value)> = (0..keys)
                    .map(|c| (c, Value::Text((200 + inserted * 2 + c).to_string().into())))
                    .collect();
                for c in keys..table.width() {
                    if rng.chance(60) {
                        cells.push((c, value(&mut rng, table.ty(c), false)));
                    }
                }
                inserted += 1;
                Op::Insert { cells }
            }
            9 if inserted > 0 && rng.chance(50) => Op::DeleteNew {
                nth: rng.below(inserted),
            },
            _ if inserted > 0 && table.width() > keys => {
                let col = keys + rng.below(table.width() - keys);
                let value = if rng.chance(20) {
                    None
                } else {
                    Some(value(&mut rng, table.ty(col), false))
                };
                Op::EditNew {
                    nth: rng.below(inserted),
                    col,
                    value,
                }
            }
            _ => continue,
        };
        ops.push(op);
    }
    let only_if_unchanged = rng.chance(75);
    let concurrent = (n > 0 && table.width() > keys && rng.chance(15)).then(|| {
        let col = keys + rng.below(table.width() - keys);
        (rng.below(n), col, value(&mut rng, table.ty(col), false))
    });
    Case {
        table,
        loaded,
        ops,
        only_if_unchanged,
        concurrent,
    }
}

/// Applies `ops` to a change set and to the model.
fn apply(case: &Case) -> (ChangeSet, Model) {
    let keys: Vec<usize> = (0..case.table.keys).collect();
    let mut c = ChangeSet::new(keys);
    let mut m = Model {
        loaded: case.loaded.clone(),
        pending: case.loaded.clone(),
        deleted: vec![false; case.loaded.len()],
        new_rows: Vec::new(),
    };
    // The nth insert's change set id; `None` once deleted.
    let mut ids: Vec<Option<u64>> = Vec::new();
    for op in &case.ops {
        match op {
            Op::Edit { row, col, value } => {
                let refused = c.edit(&m.loaded[*row], *col, value.clone()).is_err();
                assert_eq!(refused, m.deleted[*row], "a deleted row refuses edits");
                if !refused {
                    m.pending[*row][*col] = value.clone();
                }
            }
            Op::Delete { row } => {
                c.delete(&m.loaded[*row]).unwrap();
                m.deleted[*row] = true;
            }
            Op::Undelete { row } => {
                c.undelete(&m.loaded[*row]);
                m.deleted[*row] = false;
            }
            Op::Revert { row } => {
                c.revert(&m.loaded[*row]);
                m.pending[*row] = m.loaded[*row].clone();
            }
            Op::Insert { cells } => {
                let id = c.insert();
                for (col, v) in cells {
                    c.edit_new(id, *col, Some(v.clone())).unwrap();
                }
                ids.push(Some(id));
                m.new_rows.push((id, cells.iter().cloned().collect()));
            }
            Op::EditNew { nth, col, value } => {
                if let Some(id) = ids[*nth] {
                    c.edit_new(id, *col, value.clone()).unwrap();
                    let row = &mut m.new_rows.iter_mut().find(|(i, _)| *i == id).unwrap().1;
                    match value {
                        Some(v) => row.insert(*col, v.clone()),
                        None => row.remove(col),
                    };
                }
            }
            Op::DeleteNew { nth } => {
                if let Some(id) = ids[*nth].take() {
                    c.delete_new(id);
                    m.new_rows.retain(|(i, _)| *i != id);
                }
            }
        }
    }
    (c, m)
}

async fn run(s: &mut Box<dyn Session>, sql: &str, params: &[Value]) -> Result<Option<u64>, String> {
    let (r, events) = collect(s, sql, params).await;
    match r {
        Ok(ExecOutcome::Completed) => Ok(events.iter().rev().find_map(|e| match e {
            ResultEvent::Done { affected } => *affected,
            _ => None,
        })),
        other => Err(format!("{sql}: {other:?}")),
    }
}

/// One case on one session. Returns a description of the failure.
async fn check(
    s: &mut Box<dyn Session>,
    d: &Dialect,
    table: &TableRef,
    seed: u64,
) -> Result<bool, String> {
    let case = case(seed);
    let t = &case.table;
    run(s, "DROP TABLE IF EXISTS rt_cs", &[]).await?;
    run(s, &t.create(), &[]).await?;
    for r in &case.loaded {
        let values: Vec<String> = r.iter().map(|v| literal(d, v)).collect();
        run(
            s,
            &format!("INSERT INTO rt_cs VALUES ({})", values.join(", ")),
            &[],
        )
        .await?;
    }
    let columns = common::table_schema(s, d, table).await.columns;
    let (changes, model) = apply(&case);
    let statements = change_set_sql(d, table, &columns, &changes, case.only_if_unchanged)
        .map_err(|e| format!("no SQL: {e:?}"))?;
    if changes.is_empty() && !statements.is_empty() {
        return Err("SQL for no changes".into());
    }
    // Someone else's change after the rows were loaded.
    let mut before = case.loaded.clone();
    if let Some((row, col, v)) = &case.concurrent {
        let key: Vec<String> = (0..t.keys)
            .map(|c| format!("{} = {}", t.name(c), literal(d, &case.loaded[*row][c])))
            .collect();
        run(
            s,
            &format!(
                "UPDATE rt_cs SET {} = {} WHERE {}",
                t.name(*col),
                literal(d, v),
                key.join(" AND ")
            ),
            &[],
        )
        .await?;
        before[*row][*col] = v.clone();
    }
    // Would the concurrent change be caught? Only if the change set
    // touches that row, the check is on, and the value really changed.
    let caught = case.concurrent.as_ref().is_some_and(|(row, col, v)| {
        let touched = model.deleted[*row] || model.pending[*row] != model.loaded[*row];
        case.only_if_unchanged && touched && case.loaded[*row][*col] != *v
    });

    run(s, rt_sql::session::begin_transaction(), &[]).await?;
    let mut failed = None;
    for st in &statements {
        match run(s, &st.sql.text, &st.sql.params).await {
            Ok(n) if st.one_row && n != Some(1) => {
                failed = Some(format!("{} changed {n:?} rows", st.sql.text));
                break;
            }
            Ok(_) => {}
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    let end = rt_sql::session::end_transaction(failed.is_none());
    run(s, end, &[]).await?;

    let key_order: Vec<String> = (0..t.keys).map(|c| t.name(c)).collect();
    let order = format!("SELECT * FROM rt_cs ORDER BY {}", key_order.join(", "));
    let mut got = common::rows(s, &order, &[]).await;
    sort(&mut got);
    let want = if caught {
        if failed.is_none() {
            return Err("a concurrent change went unnoticed".into());
        }
        sort(&mut before);
        before
    } else {
        if let Some(f) = failed {
            return Err(format!("commit failed: {f}"));
        }
        let mut after = model.after(t.width());
        // The concurrent change, where the change set leaves that cell be.
        if let Some((row, col, v)) = &case.concurrent
            && !model.deleted[*row]
            && model.pending[*row][*col] == model.loaded[*row][*col]
        {
            let key = &model.pending[*row][..t.keys];
            if let Some(r) = after.iter_mut().find(|r| &r[..t.keys] == key) {
                r[*col] = v.clone();
            }
        }
        after
    };
    if got != want {
        return Err(format!("table differs\n  got:  {got:?}\n  want: {want:?}"));
    }
    Ok(caught)
}

fn cases(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

async fn engine(name: &str, db: TestDb, table: TableRef, n: u64) {
    // SQLite's file exists once something has run on it.
    db.exec("SELECT 1").unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = Dialect::for_server(s.server()).unwrap();
    let mut caught = 0;
    for seed in 0..n {
        match check(&mut s, &d, &table, seed).await {
            Ok(c) => caught += u64::from(c),
            Err(e) => {
                let case = case(seed);
                panic!(
                    "{name} seed {seed}: {e}\n  table: {:?}\n  loaded: {:?}\n  ops: {:?}\n  only if unchanged: {}\n  concurrent: {:?}",
                    case.table, case.loaded, case.ops, case.only_if_unchanged, case.concurrent
                );
            }
        }
    }
    // The rollback path must have run: about 1 case in 20 is one.
    assert!(
        n < 100 || caught > 0,
        "{name}: no case met a concurrent change"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn change_sets_match_the_model_on_sqlite() {
    let n = cases("RT_CHANGESET_CASES_SQLITE", 2_000);
    let t = TableRef {
        database: Some("main".into()),
        schema: None,
        name: "rt_cs".into(),
    };
    engine("sqlite", rt_testutil::sqlite(), t, n).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn change_sets_match_the_model_on_duckdb() {
    let n = cases("RT_CHANGESET_CASES_DUCKDB", 500);
    let t = TableRef::in_schema("main", "rt_cs");
    engine("duckdb", rt_testutil::duckdb(), t, n).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn change_sets_match_the_model_on_servers() {
    let n = cases("RT_CHANGESET_CASES", 200);
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            engine(
                &format!("postgres {v}"),
                db,
                TableRef::in_schema("public", "rt_cs"),
                n,
            )
            .await;
        }
    }
    for (name, db) in [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb 11.4", rt_testutil::mariadb("11.4")),
    ] {
        let Some(db) = db else { continue };
        let t = TableRef {
            database: Some(db.name().to_string()),
            schema: None,
            name: "rt_cs".into(),
        };
        engine(name, db, t, n).await;
    }
}

/// A keyless table gets an error, never SQL.
#[test]
fn a_keyless_table_gets_no_sql() {
    let d = Dialect::for_server(&rt_core::ServerInfo {
        product: rt_core::Product::Sqlite,
        version: rt_core::Version::new(3, 46, 0),
    })
    .unwrap();
    let mut c = ChangeSet::new(Vec::new());
    c.edit(&[Value::Text("a".into())], 0, Value::Null).unwrap();
    let r = change_set_sql(&d, &TableRef::new("t"), &[], &c, true);
    assert_eq!(r, Err(WriteError::NoKey));
}
