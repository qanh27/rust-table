//! The performance targets, on each engine the test environment names
//! (`source dev/test-env.sh`), through the real service and drivers:
//!
//! - the app's first page of a 10M-row × 10-column table, and of a
//!   10k-row × 300-column one: structure, then the page, opened cold and
//!   then again warm (< 300 ms locally, < 1 s over a LAN);
//! - a 1M-row query: first rows (< 300 ms), all of it streamed, and the
//!   memory while it streams;
//! - paused at the 10,000-row cap, memory flat over 2 s;
//! - a 100k × 50 result, held as the app holds it: under 500 MB,
//!   counted from the rows themselves (`held_mb`), not RSS: RSS moves with what
//!   the allocator kept from earlier checks;
//! - the database overview's relations read (keys, indexes, view sources)
//!   of 5,000 tables with 10,000 foreign keys and 300 views, in a database
//!   of their own (< 500 ms on Postgres and SQLite, < 2 s on MySQL and
//!   MariaDB); the objects read before it is the sidebar's, printed only;
//! - `rt-sql`: page queries, change sets and the splitter.
//!
//! - schema diff on the same 5,000 tables: one side read whole (< 2 s on
//!   Postgres and SQLite, < 10 s on MySQL and MariaDB), and compared
//!   (< 1 s);
//!
//! `RT_PERF_ONLY=overview` runs only the overview's and schema diff's
//! checks.
//!
//! `cargo run -p rt-service --example perf --release`. Prints one line per
//! check and exits 1 if a target is missed or a number is more than 20%
//! worse than `dev/perf-baseline.tsv` (and past a small absolute slack,
//! against noise). `RT_PERF_UPDATE=1` writes the numbers as the new
//! baseline. Each engine runs in its own process (the bench runs itself
//! with the engine's name), so one's memory doesn't blur the next.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rt_core::{
    CatalogData, CatalogRequest, ConnectionConfig, DbError, Secret, ServerInfo, TableRef, Value,
};
use rt_service::{EventKind, EventRx, Job, JobId, SecretFor, SecretSource, SessionService};
use rt_testutil::TestDb;

struct Password(Option<Secret>);

impl SecretSource for Password {
    fn secret(&self, _: &ConnectionConfig, _: SecretFor) -> Result<Option<Secret>, DbError> {
        Ok(self.0.clone())
    }
}

const DIGITS: &str = "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 \
     UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 \
     UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) ";

/// 10^`places` numbers from 0, as `x`, from the digits cross-joined.
fn numbers(places: usize) -> (String, String) {
    let names = ["a", "b", "c", "e", "f", "g", "h"];
    let x = names[..places]
        .iter()
        .enumerate()
        .map(|(i, n)| {
            format!(
                "{}{n}.n",
                if i == 0 {
                    String::new()
                } else {
                    format!("{} * ", 10u64.pow(i as u32))
                }
            )
        })
        .collect::<Vec<_>>()
        .join(" + ");
    let from = names[..places]
        .iter()
        .map(|n| format!("d {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    (x, from)
}

/// 1,000,000 rows of one number.
fn million() -> String {
    let (x, from) = numbers(6);
    format!("{DIGITS}SELECT {x} AS x FROM {from}")
}

/// Text from a number, in the engine's SQL.
fn text(mysql: bool, prefix: &str, x: &str) -> String {
    if mysql {
        format!("CONCAT('{prefix}', {x})")
    } else {
        format!("'{prefix}' || ({x})")
    }
}

/// 100,000 rows × 50 columns of short text ("value-12345-7").
fn wide(mysql: bool) -> String {
    let (x, from) = numbers(5);
    let columns: Vec<String> = (0..50)
        .map(|i| format!("{} AS c{i}", text(mysql, &format!("value-{i}-"), &x)))
        .collect();
    format!("{DIGITS}SELECT {} FROM {from}", columns.join(", "))
}

/// A table `name` of 10^`places` rows: `id` (its key) and `columns` more,
/// alternately numbers and short text.
fn create_table(name: &str, places: usize, columns: usize, mysql: bool) -> Vec<String> {
    let (x, from) = numbers(places);
    let defs: Vec<String> = (1..=columns)
        .map(|i| {
            if i % 2 == 0 {
                format!("c{i} text")
            } else {
                format!("c{i} integer")
            }
        })
        .collect();
    let values: Vec<String> = (1..=columns)
        .map(|i| {
            if i % 2 == 0 {
                text(mysql, &format!("row-{i}-"), &x)
            } else {
                format!("({x}) * {i} % 1000")
            }
        })
        .collect();
    let insert = if mysql {
        format!(
            "INSERT INTO {name} {DIGITS}SELECT {x} + 1, {} FROM {from}",
            values.join(", ")
        )
    } else {
        format!(
            "{DIGITS}INSERT INTO {name} SELECT {x} + 1, {} FROM {from}",
            values.join(", ")
        )
    };
    vec![
        format!(
            "CREATE TABLE {name} (id integer PRIMARY KEY, {})",
            defs.join(", ")
        ),
        insert,
    ]
}

/// The process's resident memory, in MB (`ps`).
/// What `rows` hold on the heap, in MB: the vectors' capacity and each
/// value's shared text or bytes (with `Arc`'s two counters). Exact and
/// steady, where RSS moves with what the allocator kept from earlier
/// checks; the allocator's rounding is left out.
fn held_mb(rows: &Vec<Vec<Value>>) -> f64 {
    use std::mem::size_of;
    let counts = 2 * size_of::<usize>();
    let mut bytes = rows.capacity() * size_of::<Vec<Value>>();
    for row in rows {
        bytes += row.capacity() * size_of::<Value>();
        for v in row {
            bytes += match v {
                Value::Null => 0,
                Value::Text(t) => counts + t.len(),
                Value::Bytes(b) => counts + b.len(),
                Value::Truncated { prefix, .. } => counts + prefix.len(),
                Value::Bson(b) => counts + size_of_val(&b.0),
                Value::Missing => 0,
            };
        }
    }
    bytes as f64 / (1024.0 * 1024.0)
}

fn rss_mb() -> f64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    let kb: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    kb / 1024.0
}

async fn next_of(events: &EventRx, job: JobId) -> EventKind {
    loop {
        let e = tokio::time::timeout(Duration::from_secs(600), events.recv())
            .await
            .expect("an event within 600 s")
            .unwrap();
        if e.job == job {
            return e.kind;
        }
    }
}

/// Waits for the job's end; its rows are dropped, its catalog kept.
async fn finish(events: &EventRx, job: JobId, engine: &str) -> (u64, Option<CatalogData>) {
    let (mut rows, mut catalog) = (0, None);
    loop {
        match next_of(events, job).await {
            EventKind::Rows(r) => rows += r.len() as u64,
            EventKind::Catalog(c) => catalog = Some(c),
            EventKind::Finished => return (rows, catalog),
            EventKind::Failed(e) => panic!("{engine}: {e:?}"),
            _ => {}
        }
    }
}

fn query(sql: String) -> Job {
    Job::Query {
        sql,
        params: Vec::new(),
    }
}

const BASELINE: &str = "dev/perf-baseline.tsv";

/// The checks' results, and the baseline they are held to.
struct Report {
    missed: bool,
    baseline: BTreeMap<(String, String), f64>,
    measured: Vec<(String, String, f64, &'static str)>,
}

impl Report {
    fn path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(BASELINE)
    }

    fn new() -> Self {
        let baseline = std::fs::read_to_string(Self::path())
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut f = l.split('\t');
                let (engine, what, value) = (f.next()?, f.next()?, f.next()?);
                Some(((engine.into(), what.into()), value.parse().ok()?))
            })
            .collect();
        Report {
            missed: false,
            baseline,
            measured: Vec::new(),
        }
    }

    /// `value` (lower is better) against its `target` and the baseline;
    /// `slack` is the absolute change below which the baseline is noise.
    fn check(
        &mut self,
        engine: &str,
        what: &str,
        value: f64,
        unit: &'static str,
        target: Option<f64>,
        slack: f64,
    ) {
        let missed = target.is_some_and(|t| value >= t);
        let before = self
            .baseline
            .get(&(engine.to_string(), what.to_string()))
            .copied();
        let regressed = before.is_some_and(|b| value > b * 1.2 && value - b > slack);
        self.missed |= missed || regressed;
        let mark = match (missed, regressed) {
            (true, _) => "MISSED",
            (_, true) => "REGRESSED",
            _ => "ok",
        };
        let was = before.map_or(String::new(), |b| format!("(was {b:.1})"));
        println!("{engine:<9} {what:<38} {value:>10.1} {unit:<6} {was:<14} {mark}");
        self.measured
            .push((engine.into(), what.into(), value, unit));
    }

    /// With `RT_PERF_UPDATE=1`: this run's numbers replace the engine's
    /// lines in the baseline.
    fn save(&self) {
        if std::env::var_os("RT_PERF_UPDATE").is_none() || self.measured.is_empty() {
            return;
        }
        let mut lines: BTreeMap<(String, String), String> = std::fs::read_to_string(Self::path())
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .filter_map(|l| {
                let mut f = l.split('\t');
                Some(((f.next()?.into(), f.next()?.into()), l.to_string()))
            })
            .collect();
        for (engine, what, value, unit) in &self.measured {
            lines.insert(
                (engine.clone(), what.clone()),
                format!("{engine}\t{what}\t{value:.1}\t{unit}"),
            );
        }
        let mut out = String::from(
            "# rust-table perf baseline (crates/rt-service/examples/perf.rs): engine, check, value, unit. Lower is better.\n",
        );
        for l in lines.values() {
            out.push_str(l);
            out.push('\n');
        }
        std::fs::write(Self::path(), out).unwrap();
    }
}

/// One engine. The service owns a runtime, so it is made and dropped
/// outside `rt`'s.
fn bench(
    rt: &tokio::runtime::Runtime,
    engine: &str,
    db: &TestDb,
    mysql: bool,
    report: &mut Report,
) {
    // The tables are made before the clock starts, with the test helpers.
    let rows: usize = if std::env::var_os("RT_PERF_QUICK").is_some() {
        5
    } else {
        7
    };
    let mut setup = create_table("big", rows, 9, mysql);
    setup.extend(create_table("wide300", 4, 299, mysql));
    let statements: Vec<&str> = setup.iter().map(String::as_str).collect();
    let made = Instant::now();
    db.exec_statements(&statements).unwrap();
    println!(
        "{engine:<9} (tables made in {:.0} s)",
        made.elapsed().as_secs_f64()
    );
    let (cfg, secret) = db.config().unwrap();
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(Password(secret)),
    )
    .unwrap();
    rt.block_on(measure(&service, &events, cfg, db, engine, mysql, report));
}

/// The table as the app names it on each engine.
fn table(engine: &str, db: &TestDb, name: &str) -> TableRef {
    let (database, schema) = match engine {
        "Postgres" => (None, Some("public".to_string())),
        "SQLite" => (None, Some("main".to_string())),
        _ => (Some(db.name().to_string()), None),
    };
    TableRef {
        database,
        schema,
        name: name.into(),
    }
}

/// The app's first page of `t`: its structure, then 300 rows in key order.
async fn first_page(
    service: &SessionService,
    events: &EventRx,
    connection: rt_service::ConnectionHandle,
    session: rt_service::SessionId,
    server: &ServerInfo,
    t: TableRef,
    engine: &str,
) -> Duration {
    let started = Instant::now();
    let job = service.load(connection, CatalogRequest::Table(t.clone()));
    let Some(CatalogData::Table(schema)) = finish(events, job, engine).await.1 else {
        panic!("{engine}: no structure for {}", t.name);
    };
    let key = schema.primary_key.clone().unwrap_or_default();
    let d = rt_sql::Dialect::for_server(server).unwrap();
    let sql = rt_sql::browse::table_query(&d, &t, &Default::default(), &[], &key, 300, 0);
    let job = service.submit(
        session,
        Job::Query {
            sql: sql.text,
            params: sql.params,
        },
    );
    let (rows, _) = finish(events, job, engine).await;
    assert_eq!(rows, 300, "{engine}: {}", t.name);
    started.elapsed()
}

async fn measure(
    service: &SessionService,
    events: &EventRx,
    cfg: ConnectionConfig,
    db: &TestDb,
    engine: &str,
    mysql: bool,
    report: &mut Report,
) {
    let events = events.clone();
    let c = service.connect(cfg);
    let mut server = None;
    loop {
        match next_of(&events, c.job).await {
            EventKind::Connected(s) => server = Some(s),
            EventKind::Finished => break,
            EventKind::Failed(e) => panic!("{engine}: {e:?}"),
            _ => {}
        }
    }
    let server = server.expect("the server's facts");
    let s = service.open_session(c.connection);
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;

    // The app's first pages.
    for (name, what) in [
        ("big", "10M rows: first page"),
        ("wide300", "300 columns: first page"),
    ] {
        // The first open is the one people wait for: the server's caches
        // are cold. Opened again they are warm, and that gets its own line.
        let open = || {
            first_page(
                service,
                &events,
                c.connection,
                s,
                &server,
                table(engine, db, name),
                engine,
            )
        };
        let cold = open().await;
        let warm = open().await.min(open().await);
        report.check(engine, what, ms(cold), "ms", Some(1000.0), 30.0);
        let again = format!("{} reopened", what.trim_end_matches(": first page"));
        report.check(engine, &again, ms(warm), "ms", Some(1000.0), 30.0);
    }

    // First rows of a 1M-row query, then paused at the cap.
    let started = Instant::now();
    let job = service.submit_capped(s, query(million()), 10_000);
    let mut first = None;
    loop {
        match next_of(&events, job).await {
            EventKind::Rows(_) if first.is_none() => first = Some(started.elapsed()),
            EventKind::Paused { .. } => break,
            EventKind::Failed(e) => panic!("{engine}: {e:?}"),
            _ => {}
        }
    }
    report.check(
        engine,
        "1M rows: first rows",
        ms(first.unwrap()),
        "ms",
        Some(300.0),
        30.0,
    );
    let at_pause = rss_mb();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let grew = rss_mb() - at_pause;
    report.check(
        engine,
        "paused at 10,000: memory over 2 s",
        grew.max(0.0),
        "MB",
        Some(5.0),
        5.0,
    );
    service.cancel(job);
    while !matches!(
        next_of(&events, job).await,
        EventKind::Finished | EventKind::Failed(_)
    ) {}

    // All of a 1M-row query, its rows dropped as they come.
    let before = rss_mb();
    let started = Instant::now();
    let job = service.submit(s, query(million()));
    let mut streamed = 0u64;
    let mut peak = before;
    loop {
        match next_of(&events, job).await {
            EventKind::Rows(r) => {
                streamed += r.len() as u64;
                if streamed % 100_000 < r.len() as u64 {
                    peak = peak.max(rss_mb());
                }
            }
            EventKind::Finished => break,
            EventKind::Failed(e) => panic!("{engine}: {e:?}"),
            _ => {}
        }
    }
    assert_eq!(streamed, 1_000_000, "{engine}");
    report.check(
        engine,
        "1M rows: all streamed",
        ms(started.elapsed()),
        "ms",
        None,
        200.0,
    );
    report.check(
        engine,
        "1M rows: memory while streaming",
        peak - before,
        "MB",
        None,
        20.0,
    );

    // 100k × 50, every row kept as the app's grid keeps it.
    let job = service.submit(s, query(wide(mysql)));
    let mut rows: Vec<Vec<Value>> = Vec::new();
    loop {
        match next_of(&events, job).await {
            EventKind::Rows(r) => rows.extend(r),
            EventKind::Finished => break,
            EventKind::Failed(e) => panic!("{engine}: {e:?}"),
            _ => {}
        }
    }
    let added = held_mb(&rows);
    assert_eq!((rows.len(), rows[0].len()), (100_000, 50), "{engine}");
    report.check(
        engine,
        "100k × 50: heap held",
        added,
        "MB",
        Some(500.0),
        30.0,
    );
    drop(rows);
}

/// `rt-sql` alone, on each dialect's facts: how long the app's statements
/// take to build and a large script to split.
fn sql(report: &mut Report) {
    use rt_core::{Column, ColumnType, TypeCategory};
    let server = ServerInfo {
        product: rt_core::Product::Postgres,
        version: rt_core::Version {
            major: 17,
            minor: 0,
            patch: 0,
        },
    };
    let d = rt_sql::Dialect::for_server(&server).unwrap();
    let t = TableRef {
        database: None,
        schema: Some("public".into()),
        name: "orders".into(),
    };
    let time = |n: u32, f: &mut dyn FnMut()| {
        let started = Instant::now();
        for _ in 0..n {
            f();
        }
        started.elapsed().as_secs_f64() * 1000.0
    };
    let key = ["id".to_string()];
    let took = time(10_000, &mut || {
        std::hint::black_box(rt_sql::browse::table_query(
            &d,
            &t,
            &Default::default(),
            &[],
            &key,
            300,
            0,
        ));
    });
    report.check("rt-sql", "10,000 page queries", took, "ms", None, 20.0);

    let columns: Vec<Column> = (0..10)
        .map(|i| Column {
            name: format!("c{i}"),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        })
        .collect();
    let mut changes = rt_core::ChangeSet::new(vec![0]);
    for r in 0..1_000i64 {
        let row: Vec<Value> = (0..10)
            .map(|c| Value::text(&(r * 10 + c).to_string()))
            .collect();
        changes.edit(&row, 3, Value::text("edited")).unwrap();
    }
    let took = time(10, &mut || {
        std::hint::black_box(
            rt_sql::write::change_set_sql(&d, &t, &columns, &changes, true).unwrap(),
        );
    });
    report.check(
        "rt-sql",
        "1,000-row change set × 10",
        took,
        "ms",
        None,
        20.0,
    );

    let script: String = (0..20_000)
        .map(|i| {
            format!("INSERT INTO orders (id, note) VALUES ({i}, 'a; b -- c /* d */ ''e''');\n")
        })
        .collect();
    let took = time(10, &mut || {
        std::hint::black_box(rt_sql::split::split(&d, &script));
    });
    report.check(
        "rt-sql",
        "split 20,000 statements × 10",
        took,
        "ms",
        None,
        20.0,
    );
}

/// 5,000 tables (500 with `RT_PERF_QUICK`), each with a key and two
/// foreign keys to earlier tables, and a view over two tables for every
/// 16 tables (300 at full size).
fn overview_schema() -> Vec<String> {
    let n: usize = if std::env::var_os("RT_PERF_QUICK").is_some() {
        500
    } else {
        5000
    };
    let mut out = Vec::with_capacity(n + n / 16);
    for i in 0..n {
        let (a, b) = (i * 7 / 10, i / 3);
        out.push(if i == 0 {
            "CREATE TABLE t0 (id INT PRIMARY KEY, p INT, q INT)".to_string()
        } else {
            format!(
                "CREATE TABLE t{i} (id INT PRIMARY KEY, p INT, q INT, \
                 FOREIGN KEY (p) REFERENCES t{a} (id), FOREIGN KEY (q) REFERENCES t{b} (id))"
            )
        });
    }
    for v in 0..n / 16 {
        let (a, b) = (v * 16 + 1, v * 16 / 2);
        out.push(format!(
            "CREATE VIEW v{v} AS SELECT x.id, y.p FROM t{a} x JOIN t{b} y ON y.id = x.p"
        ));
    }
    out
}

/// The overview's first picture: the objects, then the relations, through
/// the service as the app reads them.
fn overview(
    rt: &tokio::runtime::Runtime,
    engine: &str,
    db: &TestDb,
    mysql: bool,
    report: &mut Report,
) {
    let made = Instant::now();
    let setup = overview_schema();
    let statements: Vec<&str> = setup.iter().map(String::as_str).collect();
    db.exec_statements(&statements).unwrap();
    println!(
        "{engine:<9} (overview schema made in {:.0} s)",
        made.elapsed().as_secs_f64()
    );
    let (cfg, secret) = db.config().unwrap();
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(Password(secret)),
    )
    .unwrap();
    let database = match engine {
        "SQLite" => "main".to_string(),
        _ => db.name().to_string(),
    };
    rt.block_on(async {
        let c = service.connect(cfg);
        loop {
            match next_of(&events, c.job).await {
                EventKind::Finished => break,
                EventKind::Failed(e) => panic!("{engine}: {e:?}"),
                _ => {}
            }
        }
        // Objects is the sidebar's, cached by the time the overview opens:
        // printed, not checked.
        let mut relations = Duration::ZERO;
        for request in [
            CatalogRequest::Objects {
                database: database.clone(),
            },
            CatalogRequest::Relations {
                database: database.clone(),
            },
        ] {
            let one = Instant::now();
            let what = format!("{request:?}");
            let job = service.load(c.connection, request);
            let (_, data) = finish(&events, job, engine).await;
            let what = what.split([' ', '(']).next().unwrap_or_default();
            println!(
                "{engine:<9}   {what}: {:.0} ms",
                one.elapsed().as_secs_f64() * 1000.0
            );
            if what == "Relations" {
                relations = one.elapsed();
            }
            if let Some(CatalogData::Relations(r)) = data {
                assert_eq!(r.tables.len() + r.views.len(), setup.len(), "{engine}");
            }
        }
        let took = relations.as_secs_f64() * 1000.0;
        let target = if mysql { 2000.0 } else { 500.0 };
        report.check(
            engine,
            "overview: relations",
            took,
            "ms",
            Some(target),
            50.0,
        );

        // Schema diff: one side read whole, then compared with itself
        // (every object compared, nothing differing).
        let one = Instant::now();
        let job = service.load(
            c.connection,
            CatalogRequest::Schema {
                database: database.clone(),
                schema: (engine == "Postgres").then(|| "public".to_string()),
            },
        );
        let (_, data) = finish(&events, job, engine).await;
        let read = one.elapsed().as_secs_f64() * 1000.0;
        let Some(CatalogData::Schema(model)) = data else {
            panic!("{engine}: no schema model");
        };
        assert_eq!(
            model.tables.len() + model.definitions.len(),
            setup.len(),
            "{engine}"
        );
        report.check(
            engine,
            "schema diff: read",
            read,
            "ms",
            Some(if mysql { 10_000.0 } else { 2000.0 }),
            200.0,
        );
        let product = match engine {
            "SQLite" => rt_core::Product::Sqlite,
            "Postgres" => rt_core::Product::Postgres,
            "MySQL" => rt_core::Product::MySql,
            _ => rt_core::Product::MariaDb,
        };
        let d = rt_sql::Dialect::for_server(&rt_core::ServerInfo {
            product,
            version: rt_core::Version::new(99, 0, 0),
        })
        .unwrap();
        let one = Instant::now();
        let found =
            rt_sql::schema_diff::diff(&d, &model, &model, &rt_sql::schema_diff::Options::default())
                .unwrap();
        assert!(found.changes.is_empty(), "{engine}");
        report.check(
            engine,
            "schema diff: compare",
            one.elapsed().as_secs_f64() * 1000.0,
            "ms",
            Some(1000.0),
            50.0,
        );
    });
}

fn main() {
    const ENGINES: [&str; 4] = ["SQLite", "Postgres", "MySQL", "MariaDB"];
    let Some(engine) = std::env::args().nth(1) else {
        let mut report = Report::new();
        sql(&mut report);
        report.save();
        let me = std::env::current_exe().unwrap();
        let mut missed = report.missed;
        for engine in ENGINES {
            let status = std::process::Command::new(&me)
                .arg(engine)
                .status()
                .unwrap();
            missed |= !status.success();
        }
        std::process::exit(i32::from(missed));
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut report = Report::new();
    let (db, mysql) = match engine.as_str() {
        "SQLite" => (Some(rt_testutil::sqlite()), false),
        "Postgres" => (rt_testutil::pg(17), false),
        "MySQL" => (rt_testutil::mysql("8.4"), true),
        "MariaDB" => (rt_testutil::mariadb("11.4"), true),
        other => panic!("not an engine: {other}"),
    };
    let Some(db) = db else {
        println!("{engine:<9} not in the test environment: skipped");
        return;
    };
    // `RT_PERF_ONLY=overview`: only the overview's check.
    if std::env::var("RT_PERF_ONLY").as_deref() != Ok("overview") {
        bench(&rt, &engine, &db, mysql, &mut report);
    }
    // The overview's schema gets a database of its own.
    let own = match engine.as_str() {
        "SQLite" => Some(rt_testutil::sqlite()),
        "Postgres" => rt_testutil::pg(17),
        "MySQL" => rt_testutil::mysql("8.4"),
        _ => rt_testutil::mariadb("11.4"),
    };
    if let Some(own) = &own {
        overview(&rt, &engine, own, mysql, &mut report);
    }
    report.save();
    // Its databases go now: `exit` runs no destructors, and a 5,000-table
    // schema left behind slows every later catalog read on that server.
    drop(own);
    drop(db);
    if report.missed {
        std::process::exit(1);
    }
}
