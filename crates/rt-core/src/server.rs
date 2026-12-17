//! Engines and the server detected at connect.

use serde::{Deserialize, Serialize};

/// What the user picks for a connection. Later: SqlServer, ClickHouse,
/// Redis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Postgres,
    MySql,
    Sqlite,
    DuckDb,
    #[serde(rename = "mongodb")]
    MongoDb,
}

/// How an engine is spoken to, and so what the app shows for it: the UI
/// reads the family, never the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// Tables and SQL.
    Sql,
    /// Collections of documents (MongoDB).
    Document,
}

/// Static facts about an engine, known before connecting (list, form, URLs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineInfo {
    /// As people write it: "PostgreSQL".
    pub name: &'static str,
    /// URL schemes it answers to; the first is the one written.
    pub schemes: &'static [&'static str],
    /// `None` for file engines.
    pub default_port: Option<u16>,
    /// The URL query key naming a Unix socket: libpq's `host` (a directory),
    /// MySQL's `socket` (the file).
    pub socket_query: &'static str,
    /// The database listed when the profile names none (SQLite: `main`).
    pub default_database: Option<&'static str>,
    /// Databases the server keeps for itself: never listed by default.
    pub system_databases: &'static [&'static str],
    /// A connection reads only the database it connected to (Postgres):
    /// listing another means connecting again.
    pub one_database_per_connection: bool,
    /// A database holds schemas (Postgres), so the title block names the
    /// tab's after it. MySQL's schema is its database; SQLite's are the
    /// files attached to it, already the database shown.
    pub schemas_in_database: bool,
    /// The schema the sidebar opens on when the database has it.
    pub default_schema: Option<&'static str>,
    /// The names a file of this engine goes by (file engines): how an
    /// empty or unreadable file is told apart, and the app's file types.
    pub file_extensions: &'static [&'static str],
    /// A database can live in memory, with no file (`MEMORY`).
    pub in_memory: bool,
    /// SQL can read and write files on this Mac and load extensions
    /// (DuckDB): the connection can turn that off.
    pub reads_files: bool,
    pub family: Family,
}

impl Engine {
    pub const ALL: [Engine; 5] = [
        Engine::Postgres,
        Engine::MySql,
        Engine::Sqlite,
        Engine::DuckDb,
        Engine::MongoDb,
    ];

    /// The one place for per-engine static facts;
    /// engine behaviour stays in `Dialect::for_server` and `rt_driver::connect`.
    pub fn info(self) -> EngineInfo {
        match self {
            Engine::Postgres => EngineInfo {
                name: "PostgreSQL",
                schemes: &["postgres", "postgresql"],
                default_port: Some(5432),
                socket_query: "host",
                default_database: None,
                system_databases: &["template0", "template1"],
                one_database_per_connection: true,
                schemas_in_database: true,
                default_schema: Some("public"),
                file_extensions: &[],
                in_memory: false,
                reads_files: false,
                family: Family::Sql,
            },
            Engine::MySql => EngineInfo {
                name: "MySQL",
                schemes: &["mysql", "mariadb"],
                default_port: Some(3306),
                socket_query: "socket",
                default_database: None,
                system_databases: &["information_schema", "mysql", "performance_schema", "sys"],
                one_database_per_connection: false,
                schemas_in_database: false,
                default_schema: None,
                file_extensions: &[],
                in_memory: false,
                reads_files: false,
                family: Family::Sql,
            },
            Engine::Sqlite => EngineInfo {
                name: "SQLite",
                schemes: &["sqlite", "sqlite3"],
                default_port: None,
                socket_query: "",
                default_database: Some("main"),
                system_databases: &[],
                one_database_per_connection: false,
                schemas_in_database: false,
                default_schema: None,
                file_extensions: &["sqlite", "sqlite3", "db", "db3", "s3db"],
                in_memory: false,
                reads_files: false,
                family: Family::Sql,
            },
            Engine::DuckDb => EngineInfo {
                name: "DuckDB",
                schemes: &["duckdb"],
                default_port: None,
                socket_query: "",
                // The file's own name (`current_database()`), read at connect.
                default_database: None,
                system_databases: &["system", "temp"],
                one_database_per_connection: false,
                schemas_in_database: true,
                default_schema: Some("main"),
                file_extensions: &["duckdb", "ddb", "db"],
                in_memory: true,
                reads_files: true,
                family: Family::Sql,
            },
            Engine::MongoDb => EngineInfo {
                name: "MongoDB",
                schemes: &["mongodb", "mongodb+srv"],
                default_port: Some(27017),
                socket_query: "",
                // The URL's database, else the server's own default.
                default_database: Some("test"),
                system_databases: &["admin", "config", "local"],
                one_database_per_connection: false,
                schemas_in_database: false,
                default_schema: None,
                file_extensions: &[],
                in_memory: false,
                reads_files: false,
                family: Family::Document,
            },
        }
    }

    pub fn from_scheme(scheme: &str) -> Option<Engine> {
        let scheme = scheme.to_ascii_lowercase();
        Engine::ALL
            .into_iter()
            .find(|e| e.info().schemes.contains(&scheme.as_str()))
    }
}

/// The product actually found at connect. MariaDB is a detected flavour of
/// [`Engine::MySql`], not a separate engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Product {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    DuckDb,
    #[serde(rename = "mongodb")]
    MongoDb,
}

impl Product {
    pub const ALL: [Product; 6] = [
        Product::Postgres,
        Product::MySql,
        Product::MariaDb,
        Product::Sqlite,
        Product::DuckDb,
        Product::MongoDb,
    ];

    pub fn engine(self) -> Engine {
        match self {
            Product::Postgres => Engine::Postgres,
            Product::MySql | Product::MariaDb => Engine::MySql,
            Product::Sqlite => Engine::Sqlite,
            Product::DuckDb => Engine::DuckDb,
            Product::MongoDb => Engine::MongoDb,
        }
    }

    /// Its name as people write it (a static fact, beside `Engine::info`).
    pub fn name(self) -> &'static str {
        match self {
            Product::Postgres => "PostgreSQL",
            Product::MySql => "MySQL",
            Product::MariaDb => "MariaDB",
            Product::Sqlite => "SQLite",
            Product::DuckDb => "DuckDB",
            Product::MongoDb => "MongoDB",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parse the leading `major[.minor[.patch]]` of a server version string,
    /// such as `"16.4 (Debian 16.4-1)"` or `"11.4.2-MariaDB-ubu2404"`.
    pub fn parse_leading(text: &str) -> Option<Self> {
        let digits: String = text
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut parts = digits
            .split('.')
            .filter(|p| !p.is_empty())
            .map(str::parse::<u32>);
        let major = parts.next()?.ok()?;
        let minor = parts.next().and_then(Result::ok).unwrap_or(0);
        let patch = parts.next().and_then(Result::ok).unwrap_or(0);
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub product: Product,
    pub version: Version,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_version_strings() {
        assert_eq!(
            Version::parse_leading("16.4 (Debian 16.4-1.pgdg120+2)"),
            Some(Version::new(16, 4, 0))
        );
        assert_eq!(
            Version::parse_leading("11.4.2-MariaDB-ubu2404"),
            Some(Version::new(11, 4, 2))
        );
        assert_eq!(
            Version::parse_leading("8.0.39"),
            Some(Version::new(8, 0, 39))
        );
        assert_eq!(
            Version::parse_leading("3.46.0"),
            Some(Version::new(3, 46, 0))
        );
        assert_eq!(Version::parse_leading("devel"), None);
    }

    #[test]
    fn mariadb_is_a_mysql_flavour() {
        assert_eq!(Product::MariaDb.engine(), Engine::MySql);
    }
}
