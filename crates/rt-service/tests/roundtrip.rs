//! M4-10: round trips on every engine. Each fixture table (`types`,
//! `keys`) is exported as CSV and imported into an empty copy, and exported
//! as SQL INSERTs that are run into another empty copy; both copies must
//! hold the original's rows, compared as INSERT literals (which tell bytes
//! from text, as a CSV can't). What
//! can't come back is listed in `EXCEPTIONS`, and each is checked to fail
//! as documented (`docs/implementation/M4-import-export.md`, M4-10).

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};

use common::real::on_server_with;
use common::until_end;
use rt_core::{CatalogData, CatalogRequest, Column, TableRef};
use rt_service::formats::{CsvOptions, Format, InsertOptions};
use rt_service::import::Plan;
use rt_service::{EventKind, EventRx, Job, JobId, SessionId, SessionService};
use rt_testutil::TestDb;

type Server = fn() -> Option<TestDb>;

/// The servers, the fixture folder, and the identifier quote.
const SERVERS: [(&str, Server, &str, char); 6] = [
    ("pg14", || rt_testutil::pg(14), "postgres", '"'),
    ("pg17", || rt_testutil::pg(17), "postgres", '"'),
    ("mysql80", || rt_testutil::mysql("8.0"), "mysql", '`'),
    ("mysql84", || rt_testutil::mysql("8.4"), "mysql", '`'),
    ("mariadb114", || rt_testutil::mariadb("11.4"), "mysql", '`'),
    ("sqlite", || Some(rt_testutil::sqlite()), "sqlite", '"'),
];

/// How an exception shows.
enum Breaks {
    /// The import fails with this error.
    Fails(&'static str),
    /// The import goes in, but the column's value comes back as this.
    Changes(&'static str),
}

/// What can't come back through a CSV, by server, table and column: left
/// out of the CSV trip, and checked to break as documented. The SQL trip
/// carries every one of them.
///
/// MySQL and MariaDB `BIT`: the driver reads it as bytes and CSV writes
/// them as `0x` hex; BIT is no binary column (its category is `Other`, so
/// its editor and filters stay as they are), and the server won't take
/// that text as a BIT.
///
/// MySQL zero dates (`0000-00-00`): the fixture writes them with
/// `sql_mode = ''`; an import runs in the server's own mode, strict with
/// NO_ZERO_DATE by default on MySQL 8, which refuses them (MariaDB 11.4's
/// default takes them). The app doesn't change a server's `sql_mode`.
///
/// SQLite bytes in a column not declared binary (`ANY`): any column can
/// hold any value, and a CSV can't say which values were bytes, so they
/// come back as their `0x` text.
///
/// In column order: each is checked with the ones before it left out.
const EXCEPTIONS: [(&[&str], &str, &str, Breaks); 4] = [
    (
        &["mysql80", "mysql84", "mariadb114"],
        "types_my",
        "c_bit",
        Breaks::Fails("Data too long for column 'c_bit'"),
    ),
    (
        &["mysql80", "mysql84"],
        "types_my",
        "c_date",
        Breaks::Fails("Incorrect date value: '0000-00-00' for column 'c_date'"),
    ),
    (
        &["mysql80", "mysql84"],
        "types_my",
        "c_datetime",
        Breaks::Fails(
            "Incorrect datetime value: '0000-00-00 00:00:00.000000' for column 'c_datetime'",
        ),
    ),
    (
        &["sqlite"],
        "types_lite",
        "c_any",
        Breaks::Changes("'0xDEADBEEF'"),
    ),
];

const KEYS: [&str; 7] = [
    "k_pk",
    "k_composite",
    "k_unique_notnull",
    "k_unique_nullable",
    "k_none",
    "k_generated",
    "Mixed Case",
];

fn quoted(q: char, name: &str) -> String {
    let doubled = name.replace(q, &format!("{q}{q}"));
    format!("{q}{doubled}{q}")
}

fn table(name: &str) -> TableRef {
    TableRef {
        database: None,
        schema: None,
        name: name.into(),
    }
}

fn file(label: &str, name: &str, ext: &str) -> PathBuf {
    let name = name.replace(' ', "_");
    std::env::temp_dir().join(format!(
        "rt-roundtrip-{}-{label}-{name}.{ext}",
        std::process::id()
    ))
}

/// The job's events to its end, saying yes to any confirmation.
async fn run(service: &SessionService, events: &EventRx, job: JobId) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = common::next(events).await;
        if e.job != job {
            continue;
        }
        if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            service.confirm(job);
        }
        let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
        out.push(e.kind);
        if end {
            return out;
        }
    }
}

async fn columns(
    service: &SessionService,
    events: &EventRx,
    s: SessionId,
    name: &str,
) -> Vec<Column> {
    let job = service.submit(s, Job::Catalog(CatalogRequest::Table(table(name))));
    until_end(events, job)
        .await
        .into_iter()
        .find_map(|k| match k {
            EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
            _ => None,
        })
        .expect("the table's columns")
}

/// One table's trip, or what went wrong.
#[derive(Debug, PartialEq, Eq)]
enum Trip {
    Same,
    /// The step that failed: its error, or the rows that differ.
    Failed(&'static str, String),
}

struct Ctx<'a> {
    service: &'a SessionService,
    events: &'a EventRx,
    connection: rt_service::ConnectionHandle,
    metadata: SessionId,
    db: &'a TestDb,
    label: &'a str,
    folder: &'a str,
    q: char,
}

impl Ctx<'_> {
    async fn export(&self, name: &str, path: &Path, format: Format) -> Result<(), String> {
        let sql = rt_sql::Sql {
            text: format!("SELECT * FROM {}", quoted(self.q, name)),
            params: vec![],
        };
        let job = self
            .service
            .export(self.connection, sql, path.to_path_buf(), format);
        match run(self.service, self.events, job).await.last() {
            Some(EventKind::Finished) => Ok(()),
            other => Err(format!("{other:?}")),
        }
    }

    /// An empty table `to` shaped as `from`.
    fn copy(&self, from: &str, to: &str) {
        let (f, t) = (quoted(self.q, from), quoted(self.q, to));
        let sql = match self.folder {
            "postgres" => format!("CREATE TABLE {t} (LIKE {f} INCLUDING ALL)"),
            "mysql" => format!("CREATE TABLE {t} LIKE {f}"),
            _ => {
                let ddl = self
                    .db
                    .column(&format!(
                        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '{from}'"
                    ))
                    .unwrap()[0]
                    .clone()
                    .unwrap();
                let at = ddl.find('(').unwrap();
                format!("CREATE TABLE {t} {}", &ddl[at..])
            }
        };
        self.db.exec(&format!("DROP TABLE IF EXISTS {t}")).unwrap();
        self.db.exec(&sql).unwrap();
    }

    /// `table`'s rows (but `skip`'s columns) as INSERTs into `like`, one
    /// per row, sorted: a table's rows have no order of their own. Literals
    /// keep what a CSV loses: bytes (`X'00ff'`) apart from text
    /// (`'0x00ff'`).
    async fn snapshot(&self, table_name: &str, like: &str, skip: &[String]) -> Vec<String> {
        let all = columns(self.service, self.events, self.metadata, table_name).await;
        let list: Vec<String> = all
            .iter()
            .filter(|c| !skip.contains(&c.name))
            .map(|c| quoted(self.q, &c.name))
            .collect();
        let path = file(self.label, &format!("{table_name}-snapshot"), "sql");
        let sql = rt_sql::Sql {
            text: format!(
                "SELECT {} FROM {}",
                list.join(", "),
                quoted(self.q, table_name)
            ),
            params: vec![],
        };
        let format = Format::Insert(InsertOptions {
            table: table(like),
            batch: 1,
            create_table: false,
        });
        let job = self
            .service
            .export(self.connection, sql, path.clone(), format);
        let kinds = run(self.service, self.events, job).await;
        assert_eq!(
            kinds.last(),
            Some(&EventKind::Finished),
            "{}: {table_name}",
            self.label
        );
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut rows: Vec<String> = text.split_inclusive(";\n").map(str::to_string).collect();
        rows.sort();
        rows
    }

    /// `copy` holds `original`'s rows (but `skip`'s columns).
    async fn compare(
        &self,
        original: &str,
        copy: &str,
        step: &'static str,
        skip: &[String],
    ) -> Trip {
        let a = self.snapshot(original, original, skip).await;
        let b = self.snapshot(copy, original, skip).await;
        assert!(!a.is_empty(), "{}: {original} has no rows", self.label);
        if a == b {
            return Trip::Same;
        }
        let diff: Vec<String> = a
            .iter()
            .zip(&b)
            .filter(|(x, y)| x != y)
            .map(|(x, y)| format!("{x:?} ≠ {y:?}"))
            .chain((a.len() != b.len()).then(|| format!("{} rows ≠ {}", a.len(), b.len())))
            .collect();
        Trip::Failed(step, diff.join("; "))
    }

    /// The plan importing `path` into `copy`: every column but generated
    /// ones and `skip`, from the file column at its position.
    fn plan(all: &[Column], copy: &str, path: &Path, skip: &[usize]) -> Plan {
        let (columns, sources) = all
            .iter()
            .enumerate()
            .filter(|(i, c)| !c.generated && !skip.contains(i))
            .map(|(i, c)| (c.clone(), i))
            .unzip();
        Plan {
            table: table(copy),
            columns,
            sources,
            path: path.to_path_buf(),
            csv: CsvOptions::default(),
            skip_bad: false,
            batch: None,
        }
    }

    /// CSV out, import into a copy, CSV out of the copy.
    async fn csv_trip(&self, name: &str) -> Trip {
        let original = file(self.label, name, "csv");
        if let Err(e) = self
            .export(name, &original, Format::Csv(CsvOptions::default()))
            .await
        {
            return Trip::Failed("export", e);
        }
        let copy = format!("{name}_csv");
        self.copy(name, &copy);
        let all = columns(self.service, self.events, self.metadata, &copy).await;
        let mut skip = Vec::new();
        for (servers, table, column, breaks) in &EXCEPTIONS {
            if !servers.contains(&self.label) || *table != name {
                continue;
            }
            let i = all.iter().position(|c| c.name == *column).unwrap();
            // It breaks as documented: then the rest goes without it.
            let job = self
                .service
                .import(self.connection, Self::plan(&all, &copy, &original, &skip));
            let kinds = run(self.service, self.events, job).await;
            match breaks {
                Breaks::Fails(error) => assert!(
                    matches!(kinds.last(), Some(EventKind::Failed(e)) if format!("{e:?}").contains(error)),
                    "{}: {name}.{column} was to fail with {error}: {:?}",
                    self.label,
                    kinds.last()
                ),
                Breaks::Changes(value) => {
                    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{}", self.label);
                    let names: Vec<String> = skip.iter().map(|&i| all[i].name.clone()).collect();
                    let trip = self.compare(name, &copy, "csv rows", &names).await;
                    assert!(
                        matches!(&trip, Trip::Failed(_, diff) if diff.contains(value)),
                        "{}: {name}.{column} was to come back as {value}: {trip:?}",
                        self.label
                    );
                    self.db
                        .exec(&format!("DELETE FROM {}", quoted(self.q, &copy)))
                        .unwrap();
                }
            }
            skip.push(i);
        }
        let job = self
            .service
            .import(self.connection, Self::plan(&all, &copy, &original, &skip));
        let kinds = run(self.service, self.events, job).await;
        if !matches!(kinds.last(), Some(EventKind::Finished)) {
            return Trip::Failed("import", format!("{:?}", kinds.last()));
        }
        let skip: Vec<String> = skip.iter().map(|&i| all[i].name.clone()).collect();
        self.compare(name, &copy, "csv rows", &skip).await
    }

    /// INSERTs out (into a copy's name), run them, CSV out of the copy.
    async fn sql_trip(&self, name: &str) -> Trip {
        let copy = format!("{name}_sql");
        self.copy(name, &copy);
        let script = file(self.label, name, "sql");
        let format = Format::Insert(InsertOptions {
            table: table(&copy),
            batch: 3,
            create_table: false,
        });
        if let Err(e) = self.export(name, &script, format).await {
            return Trip::Failed("export sql", e);
        }
        let text = std::fs::read_to_string(&script).unwrap();
        if let Err(e) = self.db.exec(&text) {
            return Trip::Failed("run sql", format!("{e:#}"));
        }
        std::fs::remove_file(&script).unwrap();
        self.compare(name, &copy, "sql rows", &[]).await
    }
}

#[test]
fn round_trips_on_every_engine() {
    for (label, server, folder, q) in SERVERS {
        let Some(db) = server() else { continue };
        db.load_fixture(&format!("{folder}/types.sql")).unwrap();
        db.load_fixture(&format!("{folder}/keys.sql")).unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, db| {
                let ctx = Ctx {
                    service,
                    events,
                    connection: c.connection,
                    metadata: c.metadata,
                    db,
                    label,
                    folder,
                    q,
                };
                let types = match folder {
                    "postgres" => "types_pg",
                    "mysql" => "types_my",
                    _ => "types_lite",
                };
                for name in std::iter::once(types).chain(KEYS) {
                    let csv = ctx.csv_trip(name).await;
                    let sql = ctx.sql_trip(name).await;
                    println!("ROUNDTRIP {label} {name}: csv {csv:?} | sql {sql:?}");
                    assert_eq!((&csv, &sql), (&Trip::Same, &Trip::Same), "{label} {name}");
                    let _ = std::fs::remove_file(file(label, name, "csv"));
                }
            },
        );
    }
}
