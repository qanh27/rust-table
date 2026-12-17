//! Dev-only helpers: a fresh, uniquely named database per test, dropped
//! afterwards, and fixture loading. Server URLs come from `RT_TEST_*`
//! (see `dev/test-env.sh`); when one is unset the helper returns `None` and
//! the test skips with a message, so `cargo test` without Docker stays green.
//!
//! ```ignore
//! let Some(db) = rt_testutil::pg(17) else { return };
//! db.load_fixture("postgres/keys.sql")?;
//! ```
//!
//! These helpers talk to servers directly, for test setup only. Product code
//! never does: it goes through `rt-sql` and `rt-driver`.
//!
//! Also: [`fake::FakeSession`] and the shared [`session_suite`] every session passes.

pub mod fake;
pub mod session_suite;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};

/// Which server a [`TestDb`] lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Postgres,
    MySql,
    Sqlite,
    DuckDb,
    Mongo,
}

/// A database created for one test. Dropped (or its file removed) on drop.
#[derive(Debug)]
pub struct TestDb {
    pub kind: Kind,
    /// Database name (for SQLite, the file path).
    pub name: String,
    /// URL that connects straight to this database.
    pub url: String,
    admin_url: String,
}

/// Postgres `version` (14, 17) from `RT_TEST_PG<version>`.
pub fn pg(version: u32) -> Option<TestDb> {
    server(&format!("RT_TEST_PG{version}"), Kind::Postgres)
}

/// MySQL `"8.0"` / `"8.4"` from `RT_TEST_MYSQL80` / `RT_TEST_MYSQL84`.
pub fn mysql(version: &str) -> Option<TestDb> {
    server(
        &format!("RT_TEST_MYSQL{}", version.replace('.', "")),
        Kind::MySql,
    )
}

/// MariaDB `"11.4"` from `RT_TEST_MARIADB114`.
pub fn mariadb(version: &str) -> Option<TestDb> {
    server(
        &format!("RT_TEST_MARIADB{}", version.replace('.', "")),
        Kind::MySql,
    )
}

/// MongoDB `"7"` / `"8"` (one-node replica sets: transactions work) or
/// `"8solo"` (standalone, with a password) from `RT_TEST_MONGO<version>`.
/// The database is made by the first write, as MongoDB does.
pub fn mongo(version: &str) -> Option<TestDb> {
    server(
        &format!("RT_TEST_MONGO{}", version.to_uppercase()),
        Kind::Mongo,
    )
}

/// A fresh SQLite file in the temp directory. Always available.
pub fn sqlite() -> TestDb {
    let path = std::env::temp_dir().join(format!("{}.sqlite", unique_name()));
    let path = path.to_string_lossy().into_owned();
    TestDb {
        kind: Kind::Sqlite,
        url: format!("sqlite://{path}"),
        name: path,
        admin_url: String::new(),
    }
}

/// A fresh DuckDB file in the temp directory. Always available. Set up
/// through the driver's shared instance, as sessions open it.
pub fn duckdb() -> TestDb {
    let path = std::env::temp_dir().join(format!("{}.duckdb", unique_name()));
    let path = path.to_string_lossy().into_owned();
    if let Err(e) = rt_driver::shared_connection(std::path::Path::new(&path)) {
        panic!("creating {path}: {e}");
    }
    TestDb {
        kind: Kind::DuckDb,
        url: format!("duckdb://{path}"),
        name: path,
        admin_url: String::new(),
    }
}

impl TestDb {
    fn duck(&self) -> Result<rt_driver::SharedConnection> {
        Ok(rt_driver::shared_connection(std::path::Path::new(
            &self.name,
        ))?)
    }
}

/// A test server's URL from `var`. Empty is unset: a CI job without that
/// server clears what the workflow sets.
pub fn url(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|v| !v.is_empty())
}

fn server(var: &str, kind: Kind) -> Option<TestDb> {
    let Some(admin_url) = url(var) else {
        eprintln!("skipping: {var} is unset (see dev/test-env.sh)");
        return None;
    };
    match create(kind, &admin_url) {
        Ok(db) => Some(db),
        // The variable is set, so the server is expected: fail loudly.
        Err(err) => panic!("{var} is set but creating a test database failed: {err:#}"),
    }
}

fn unique_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!(
        "rt_test_{}_{}_{nanos}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Runs `f` to completion on a runtime of its own, on its own thread, so the
/// helpers work from sync tests and from inside `#[tokio::test]` alike.
fn block_on<T: Send>(f: impl std::future::Future<Output = Result<T>> + Send) -> Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                rt.block_on(f)
            })
            .join()
            .map_err(|_| anyhow::anyhow!("a test helper panicked"))?
    })
}

/// Replace the path (database) part of a server URL.
fn with_database(url: &str, db: &str) -> Result<String> {
    let scheme_end = url.find("://").context("URL has no scheme")? + 3;
    let base = match url[scheme_end..].find('/') {
        Some(slash) => &url[..scheme_end + slash],
        None => url,
    };
    Ok(format!("{base}/{db}"))
}

fn create(kind: Kind, admin_url: &str) -> Result<TestDb> {
    let name = unique_name();
    if kind == Kind::Mongo {
        // Made by its first write; the URL keeps its options.
        let (base, query) = admin_url.split_once('?').unwrap_or((admin_url, ""));
        let url = with_database(base, &name)?;
        return Ok(TestDb {
            kind,
            url: if query.is_empty() {
                url
            } else {
                format!("{url}?{query}")
            },
            name,
            admin_url: admin_url.to_string(),
        });
    }
    // `name` is generated from digits and underscores only, so it needs no quoting.
    exec_admin(kind, admin_url, &format!("CREATE DATABASE {name}"))?;
    Ok(TestDb {
        kind,
        url: with_database(admin_url, &name)?,
        name,
        admin_url: admin_url.to_string(),
    })
}

fn exec_admin(kind: Kind, admin_url: &str, sql: &str) -> Result<()> {
    block_on(async {
        match kind {
            Kind::Postgres => {
                let (client, conn) =
                    tokio_postgres::connect(admin_url, tokio_postgres::NoTls).await?;
                let handle = tokio::spawn(conn);
                client.batch_execute(sql).await?;
                drop(client);
                handle.await??;
            }
            Kind::MySql => {
                use mysql_async::prelude::Queryable;
                let mut conn = mysql_async::Conn::from_url(admin_url).await?;
                conn.query_drop(sql).await?;
                conn.disconnect().await?;
            }
            Kind::Sqlite | Kind::DuckDb => bail!("a file database has no server"),
            Kind::Mongo => bail!("MongoDB takes commands: use TestDb::command"),
        }
        Ok(())
    })
}

/// Runs `command` on `database` of the server at `url`.
fn mongo_command(
    url: &str,
    database: &str,
    command: mongodb::bson::Document,
) -> Result<mongodb::bson::Document> {
    block_on(async {
        let client = mongodb::Client::with_uri_str(url).await?;
        let reply = client.database(database).run_command(command).await?;
        client.shutdown().await;
        Ok(reply)
    })
}

impl TestDb {
    /// The database's name (a file path for SQLite).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name the catalog lists the database by: DuckDB's is its file's
    /// stem.
    pub fn database(&self) -> String {
        match self.kind {
            Kind::DuckDb => std::path::Path::new(&self.name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            _ => self.name.clone(),
        }
    }

    /// Run a SQL script (several statements) against this database.
    pub fn exec(&self, script: &str) -> Result<()> {
        match self.kind {
            Kind::Sqlite => {
                rusqlite::Connection::open(&self.name)?.execute_batch(script)?;
                Ok(())
            }
            Kind::DuckDb => Ok(self.duck()?.execute_batch(script)?),
            Kind::Postgres | Kind::MySql | Kind::Mongo => exec_admin(self.kind, &self.url, script),
        }
    }

    /// Runs a MongoDB command on this database.
    pub fn command(&self, command: mongodb::bson::Document) -> Result<mongodb::bson::Document> {
        mongo_command(&self.admin_url, &self.name, command)
    }

    /// Inserts `docs` into `collection` (MongoDB).
    pub fn insert(&self, collection: &str, docs: Vec<mongodb::bson::Document>) -> Result<()> {
        self.command(mongodb::bson::doc! { "insert": collection, "documents": docs })?;
        Ok(())
    }

    /// A saved-connection config for this database (TCP, no TLS) and its
    /// password, as the app would build them.
    pub fn config(&self) -> Result<(rt_core::ConnectionConfig, Option<rt_core::Secret>)> {
        use rt_core::{ConnectionConfig, ConnectionId, Endpoint, Engine, EnvTag, SecretRef};
        let (engine, endpoint, user, password, database) = match self.kind {
            Kind::Sqlite => (
                Engine::Sqlite,
                Endpoint::File(self.name.clone().into()),
                None,
                None,
                None,
            ),
            Kind::DuckDb => (
                Engine::DuckDb,
                Endpoint::File(self.name.clone().into()),
                None,
                None,
                None,
            ),
            Kind::Postgres | Kind::MySql | Kind::Mongo => {
                return config_from_url(&self.url, &self.name);
            }
        };
        Ok((
            ConnectionConfig {
                id: ConnectionId::new(),
                name: self.name.clone(),
                group: None,
                engine,
                env: EnvTag::Local,
                safe_mode: rt_core::SafeMode::Off,
                endpoint,
                user,
                database,
                secret: if password.is_some() {
                    SecretRef::Keychain
                } else {
                    SecretRef::None
                },
                tls: rt_core::TlsConfig {
                    mode: rt_core::TlsMode::Disable,
                    ..Default::default()
                },
                ssh: None,
                startup_sql: None,
                keep_audit_values: false,
                deny_file_access: false,
                mongo: Default::default(),
            },
            password,
        ))
    }

    /// A config for this database as another user (one a test created on
    /// the server), and that user's password.
    pub fn as_user(
        &self,
        user: &str,
        password: &str,
    ) -> Result<(rt_core::ConnectionConfig, Option<rt_core::Secret>)> {
        anyhow::ensure!(
            !matches!(self.kind, Kind::Sqlite | Kind::DuckDb),
            "a file database has no users"
        );
        let scheme_end = self.url.find("://").context("URL has no scheme")? + 3;
        let at = self.url.rfind('@').context("URL has no user")?;
        let url = format!(
            "{}{user}:{password}{}",
            &self.url[..scheme_end],
            &self.url[at..]
        );
        config_from_url(&url, &self.name)
    }

    /// Run each statement on one connection, in order; the error names the
    /// failing statement's index.
    pub fn exec_statements(&self, statements: &[&str]) -> Result<()> {
        match self.kind {
            Kind::Mongo => bail!("MongoDB takes commands: use TestDb::command"),
            Kind::Sqlite => {
                let conn = rusqlite::Connection::open(&self.name)?;
                for (i, s) in statements.iter().enumerate() {
                    conn.execute_batch(s)
                        .with_context(|| format!("statement {i}: {s}"))?;
                }
                Ok(())
            }
            Kind::DuckDb => {
                let conn = self.duck()?;
                for (i, s) in statements.iter().enumerate() {
                    conn.execute_batch(s)
                        .with_context(|| format!("statement {i}: {s}"))?;
                }
                Ok(())
            }
            Kind::Postgres => block_on(async {
                let (client, conn) =
                    tokio_postgres::connect(&self.url, tokio_postgres::NoTls).await?;
                let handle = tokio::spawn(conn);
                for (i, s) in statements.iter().enumerate() {
                    client
                        .batch_execute(s)
                        .await
                        .with_context(|| format!("statement {i}: {s}"))?;
                }
                drop(client);
                handle.await??;
                Ok(())
            }),
            Kind::MySql => block_on(async {
                use mysql_async::prelude::Queryable;
                let mut conn = mysql_async::Conn::from_url(self.url.as_str()).await?;
                for (i, s) in statements.iter().enumerate() {
                    conn.query_drop(*s)
                        .await
                        .with_context(|| format!("statement {i}: {s}"))?;
                }
                conn.disconnect().await?;
                Ok(())
            }),
        }
    }

    /// Run `tests/fixtures/<relative>` against this database.
    pub fn load_fixture(&self, relative: &str) -> Result<()> {
        let path = fixtures_dir().join(relative);
        let script = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        self.exec(&script)
            .with_context(|| format!("loading {relative}"))
    }

    /// First column of every row of `query`, as text (NULL as `None`). For assertions.
    pub fn column(&self, query: &str) -> Result<Vec<Option<String>>> {
        self.column_with_setup("", query)
    }

    /// Like [`Self::column`], after running `setup` (e.g. `SET sql_mode = …`) on
    /// the same connection.
    pub fn column_with_setup(&self, setup: &str, query: &str) -> Result<Vec<Option<String>>> {
        match self.kind {
            Kind::Mongo => bail!("MongoDB takes commands: use TestDb::command"),
            Kind::Sqlite => {
                let conn = rusqlite::Connection::open(&self.name)?;
                if !setup.is_empty() {
                    conn.execute_batch(setup)?;
                }
                let mut stmt = conn.prepare(query)?;
                let rows = stmt.query_map([], |row| {
                    let v: rusqlite::types::Value = row.get(0)?;
                    Ok(match v {
                        rusqlite::types::Value::Null => None,
                        rusqlite::types::Value::Integer(i) => Some(i.to_string()),
                        rusqlite::types::Value::Real(f) => Some(f.to_string()),
                        rusqlite::types::Value::Text(t) => Some(t),
                        rusqlite::types::Value::Blob(b) => Some(format!("{b:?}")),
                    })
                })?;
                Ok(rows.collect::<std::result::Result<_, _>>()?)
            }
            Kind::DuckDb => {
                let conn = self.duck()?;
                if !setup.is_empty() {
                    conn.execute_batch(setup)?;
                }
                // DuckDB's own text for each value, as its CLI prints them.
                let mut stmt =
                    conn.prepare(&format!("SELECT CAST(#1 AS VARCHAR) FROM ({query})"))?;
                let rows = stmt.query_map([], |row| row.get::<_, Option<String>>(0))?;
                Ok(rows.collect::<std::result::Result<_, _>>()?)
            }
            Kind::Postgres => block_on(async {
                let (client, conn) =
                    tokio_postgres::connect(&self.url, tokio_postgres::NoTls).await?;
                let handle = tokio::spawn(conn);
                if !setup.is_empty() {
                    client.batch_execute(setup).await?;
                }
                let mut out = Vec::new();
                // simple_query returns text, the same values the CLI prints.
                for msg in client.simple_query(query).await? {
                    if let tokio_postgres::SimpleQueryMessage::Row(row) = msg {
                        out.push(row.get(0).map(str::to_string));
                    }
                }
                drop(client);
                handle.await??;
                Ok(out)
            }),
            Kind::MySql => block_on(async {
                use mysql_async::prelude::Queryable;
                let mut conn = mysql_async::Conn::from_url(self.url.as_str()).await?;
                if !setup.is_empty() {
                    conn.query_drop(setup).await?;
                }
                let rows: Vec<mysql_async::Row> = conn.query(query).await?;
                conn.disconnect().await?;
                Ok(rows
                    .into_iter()
                    .map(|row| match row.as_ref(0) {
                        None | Some(mysql_async::Value::NULL) => None,
                        Some(mysql_async::Value::Bytes(b)) => {
                            Some(String::from_utf8_lossy(b).into_owned())
                        }
                        Some(other) => Some(other.as_sql(true)),
                    })
                    .collect())
            }),
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let result = match self.kind {
            Kind::Sqlite => std::fs::remove_file(&self.name).map_err(anyhow::Error::from),
            Kind::DuckDb => {
                let _ = std::fs::remove_file(format!("{}.wal", self.name));
                std::fs::remove_file(&self.name).map_err(anyhow::Error::from)
            }
            Kind::Postgres => exec_admin(
                self.kind,
                &self.admin_url,
                &format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name),
            ),
            Kind::MySql => exec_admin(
                self.kind,
                &self.admin_url,
                &format!("DROP DATABASE IF EXISTS {}", self.name),
            ),
            Kind::Mongo => self
                .command(mongodb::bson::doc! { "dropDatabase": 1 })
                .map(|_| ()),
        };
        if let Err(err) = result {
            eprintln!(
                "warning: could not drop test database {}: {err:#}",
                self.name
            );
        }
    }
}

/// `tests/fixtures` at the repo root.
/// A TCP, no-TLS connection config and password from
/// `scheme://user:password@host:port[/db]` (`postgres` or `mysql`).
pub fn config_from_url(
    url: &str,
    name: &str,
) -> Result<(rt_core::ConnectionConfig, Option<rt_core::Secret>)> {
    use rt_core::{ConnectionConfig, ConnectionId, EnvTag, SecretRef};
    let p = rt_core::url::parse(url)?;
    Ok((
        ConnectionConfig {
            id: ConnectionId::new(),
            name: name.to_string(),
            group: None,
            engine: p.engine,
            env: EnvTag::Local,
            safe_mode: rt_core::SafeMode::Off,
            endpoint: p.endpoint,
            user: p.user,
            database: p.database,
            secret: if p.password.is_some() {
                SecretRef::Keychain
            } else {
                SecretRef::None
            },
            tls: rt_core::TlsConfig {
                mode: p.tls_mode.unwrap_or(rt_core::TlsMode::Disable),
                ..Default::default()
            },
            ssh: None,
            startup_sql: None,
            keep_audit_values: false,
            deny_file_access: false,
            mongo: p.mongo,
        },
        p.password,
    ))
}

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_database_in_url() {
        assert_eq!(
            with_database("postgres://u:p@h:1/postgres", "x").unwrap(),
            "postgres://u:p@h:1/x"
        );
        assert_eq!(
            with_database("mysql://root:rt@127.0.0.1:33080", "x").unwrap(),
            "mysql://root:rt@127.0.0.1:33080/x"
        );
    }

    #[test]
    fn names_are_unique() {
        assert_ne!(unique_name(), unique_name());
    }

    fn roundtrip(db: &TestDb) {
        db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'a'), (2, NULL);")
            .unwrap();
        assert_eq!(
            db.column("SELECT v FROM t ORDER BY id").unwrap(),
            vec![Some("a".into()), None]
        );
    }

    #[test]
    fn sqlite_create_use_drop() {
        let path;
        {
            let db = sqlite();
            path = db.name.clone();
            roundtrip(&db);
            assert!(std::path::Path::new(&path).exists());
        }
        assert!(!std::path::Path::new(&path).exists());
    }

    #[test]
    fn postgres_create_use_drop() {
        for v in [14, 17] {
            if let Some(db) = pg(v) {
                roundtrip(&db);
            }
        }
    }

    #[test]
    fn mysql_create_use_drop() {
        for db in [mysql("8.0"), mysql("8.4"), mariadb("11.4")]
            .into_iter()
            .flatten()
        {
            roundtrip(&db);
        }
    }
}

/// Every fixture loads on every engine version in the matrix.
#[cfg(test)]
mod fixture_tests {
    use super::*;

    fn load_all(db: &TestDb, engine: &str) {
        for file in ["types.sql", "keys.sql"] {
            db.load_fixture(&format!("{engine}/{file}"))
                .unwrap_or_else(|e| panic!("{engine}/{file}: {e:#}"));
        }
        // The last statement of keys.sql ran, so no statement was silently skipped.
        let q = if engine == "mysql" {
            "SELECT count(*) FROM `Mixed Case`"
        } else {
            "SELECT count(*) FROM \"Mixed Case\""
        };
        assert_eq!(db.column(q).unwrap(), vec![Some("1".into())], "{engine}");
        assert_eq!(
            db.column("SELECT count(*) FROM k_generated").unwrap(),
            vec![Some("1".into())],
            "{engine}"
        );
    }

    #[test]
    fn sqlite_fixtures_load() {
        let db = sqlite();
        load_all(&db, "sqlite");
        assert_eq!(
            db.column("SELECT count(*) FROM types_lite").unwrap(),
            vec![Some("5".into())]
        );
    }

    #[test]
    fn postgres_fixtures_load() {
        for db in [pg(14), pg(17)].into_iter().flatten() {
            load_all(&db, "postgres");
            assert_eq!(
                db.column("SELECT count(*) FROM types_pg").unwrap(),
                vec![Some("4".into())]
            );
        }
    }

    #[test]
    fn mysql_fixtures_load() {
        for db in [mysql("8.0"), mysql("8.4"), mariadb("11.4")]
            .into_iter()
            .flatten()
        {
            load_all(&db, "mysql");
            assert_eq!(
                db.column("SELECT count(*) FROM types_my").unwrap(),
                vec![Some("4".into())]
            );
        }
    }
}
