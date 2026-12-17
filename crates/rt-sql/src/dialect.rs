//! What differs between engines, as data. [`Dialect::for_server`] holds the one
//! engine `match` in rt-sql; everything else reads a `Dialect`.

use rt_core::{ColumnType, Product, ServerInfo, TypeCategory, Value};

use crate::engines;

#[derive(Debug, Clone, Copy)]
pub struct Dialect {
    pub server: ServerInfo,
    /// `"` (Postgres, SQLite) or `` ` `` (MySQL, MariaDB).
    pub ident_quote: char,
    pub literals: LiteralStyle,
    pub placeholder: Placeholder,
    pub returning: Returning,
    pub database_switch: DatabaseSwitch,
    /// The statement that opens a read-only transaction; `None` where the engine
    /// has none (SQLite: safe mode opens the file read-only instead).
    pub begin_read_only: Option<&'static str>,
    /// Makes every later transaction of the session read-only, so the
    /// server refuses a write the classifier let through (safe mode Read
    /// only's second layer); `None` for SQLite, opened read-only.
    pub read_only_session: Option<&'static str>,
    /// Puts the session back in the modes `lexical` reads SQL in, run at
    /// open after the startup SQL: MySQL without
    /// `ANSI_QUOTES` and `NO_BACKSLASH_ESCAPES`, Postgres with
    /// `standard_conforming_strings` on. Otherwise a server or startup
    /// default could make the splitter and classifier read a statement
    /// differently from the server.
    pub lexical_session: Option<&'static str>,
    /// What ⌘⌥E puts before a statement to show its plan, never running
    /// it, in a form `plan::parse` reads: Postgres's JSON, MySQL 8.0.16+'s
    /// `EXPLAIN FORMAT=TREE`, `EXPLAIN FORMAT=JSON` on older MySQL and
    /// MariaDB, SQLite's `EXPLAIN QUERY PLAN`.
    pub explain: &'static str,
    /// The same for a statement that isn't a read: MySQL's TREE format
    /// can't show an UPDATE or DELETE (8.4: "not executable by iterator
    /// executor"), so JSON there.
    pub explain_write: &'static str,
    /// What runs a read to time each step of its plan: Postgres's
    /// `EXPLAIN (ANALYZE, …)`, MySQL 8.0.18+'s `EXPLAIN ANALYZE`,
    /// MariaDB's `ANALYZE FORMAT=JSON`; `None` where there is none
    /// (SQLite, older MySQL).
    pub explain_analyze: Option<&'static str>,
    /// What reads a table's statistics again, before its name: `ANALYZE`,
    /// MySQL's `ANALYZE TABLE`. A plan hint suggests it.
    pub analyze_table: &'static str,
    /// The setting that gives a sort more memory before it spills to disk,
    /// where there is one to name.
    pub sort_memory: Option<&'static str>,
    /// How a bool cell's editor writes false and true: Postgres
    /// takes `false`/`true`; MySQL and SQLite store 0 and 1.
    pub bool_text: [&'static str; 2],
    /// Binary values come back as `\x…` hex text (Postgres prints `bytea`
    /// so); the others send bytes, or text when they read as UTF-8 (MySQL).
    pub binary_as_hex: bool,
    /// `UPDATE … SET c = DEFAULT` works (Postgres, MySQL, MariaDB); SQLite
    /// has no DEFAULT there, so only a new row can take one.
    pub update_default: bool,
    /// What follows `INSERT INTO t` for a row of only defaults: ` DEFAULT
    /// VALUES` (Postgres, SQLite), ` () VALUES ()` (MySQL, MariaDB).
    pub all_defaults: &'static str,
    /// What empties a table, before its name: `TRUNCATE TABLE`;
    /// SQLite has no TRUNCATE, so `DELETE FROM`.
    pub truncate: &'static str,
    /// The first and last lines of an INSERT export, as
    /// `mysqldump` writes them: MySQL's strict mode would refuse values its
    /// own tables hold (a zero date), and an explicit 0 must stay 0 in an
    /// AUTO_INCREMENT column; the session's mode is put back after.
    pub dump_frame: Option<(&'static str, &'static str)>,
    /// The id the session's last INSERT generated, as an expression, for
    /// reading back a row where there is no `RETURNING`.
    pub last_insert_id: Option<&'static str>,
    pub lexical: Lexical,
    /// A function call can write (Postgres, MySQL), so `classify` reads a
    /// `SELECT` calling one it doesn't know as a write. SQLite's can't.
    pub functions_may_write: bool,
    /// SQL reads and writes this machine's files and loads extensions
    /// (DuckDB): what reaches outside the database (`COPY … TO`,
    /// `INSTALL`, access settings) is asked about in every safe mode.
    pub local_files: bool,
    /// The type any value casts to as text (`CAST(c AS text)`): filters
    /// match columns as text, and an approximate number is compared so.
    pub text_type: &'static str,
    /// Case-insensitive matching (filters): `CAST(c AS text) ILIKE`.
    pub ci_like: &'static str,
    /// After a failed statement the transaction stays failed until it ends,
    /// and COMMIT then rolls it back without an error (Postgres): the
    /// SQLSTATE every statement gets meanwhile. `None`: a failed statement
    /// leaves the transaction as it was (MySQL, SQLite).
    pub failed_transaction: Option<&'static str>,
    /// A column keeps whatever storage class was written to it where its
    /// declared type gives no affinity (SQLite: none or `ANY`; a BLOB
    /// column holding text): a key part there compares as text, the form
    /// the app loaded, since bound text never equals a stored integer.
    pub loose_affinity: bool,
    pub(crate) type_category: fn(&str) -> TypeCategory,
    /// (n, the column's type, whether the value is bytes rather than text).
    pub(crate) write_param: fn(usize, &ColumnType, bool) -> String,
    /// As `write_param`, for the right of `column = …` against a loaded
    /// value: MySQL's BIT arrives as bytes, which `=` would read as a
    /// number's text.
    pub(crate) compare_param: fn(usize, &ColumnType, bool) -> String,
    /// `column`'s text equals `param`'s exactly: no collation folding, no
    /// padding. "Only if unchanged" compares text columns with it, since
    /// `=` on MySQL's usual collations ignores case and trailing spaces.
    pub(crate) same_text: fn(column: &str, ty: &ColumnType, param: &str) -> String,
    /// A column as a `RETURNING` list names it, so the driver can read it
    /// back.
    pub(crate) returned: fn(column: &str) -> String,
    /// After an import wrote its own ids: statements that move each of
    /// `columns`' sequences past them (Postgres, where an explicit id
    /// leaves the sequence behind; empty where the server keeps up).
    pub(crate) sequence_catch_up:
        fn(&Dialect, &rt_core::TableRef, &[rt_core::Column]) -> Vec<String>,
    pub(crate) catalog: &'static crate::catalog::Catalog,
    pub(crate) alter: &'static crate::schema_diff::Alter,
}

/// How the engine reads SQL text: what the tokenizer and splitter need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lexical {
    /// Quote pairs that delimit identifiers: `"…"`, `` `…` ``, `[…]`.
    pub ident_quotes: &'static [(char, char)],
    /// `"…"` is a string, not an identifier (MySQL without `ANSI_QUOTES`).
    pub double_quote_strings: bool,
    /// `\` escapes the next character in every string (MySQL).
    pub backslash_escapes: bool,
    /// `E'…'` strings with backslash escapes (Postgres).
    pub e_strings: bool,
    /// `$tag$…$tag$` strings (Postgres).
    pub dollar_quotes: bool,
    /// `/* /* */ */` nests (Postgres).
    pub nested_comments: bool,
    /// `#` starts a line comment (MySQL).
    pub hash_comments: bool,
    /// `--` starts a comment only when followed by whitespace (MySQL).
    pub dash_comment_needs_space: bool,
    /// The client `DELIMITER xx` command changes the statement terminator (MySQL).
    pub delimiter_command: bool,
    /// `/*! … */` is run by the server, not ignored (MySQL; mysqldump relies on it).
    pub executable_comments: bool,
    /// A line starting with `\` between statements is a client command
    /// (psql `\restrict`, `\connect`), not sent to the server (Postgres).
    pub backslash_commands: bool,
}

/// How string literals are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralStyle {
    /// Only `'` is special (doubled). SQLite.
    Standard,
    /// Postgres: `'…'`, or `E'…'` with `\\` when the text has a backslash, so
    /// the result doesn't depend on `standard_conforming_strings`.
    Postgres,
    /// MySQL/MariaDB: `'…'`, or `_utf8mb4 X'…'` when the text has a backslash
    /// or NUL, so the result doesn't depend on `NO_BACKSLASH_ESCAPES`.
    MySql,
    /// DuckDB: `'…'`, NULs joined in with `chr(0)`; bytes as
    /// `'\xDE\xAD'::BLOB`.
    DuckDb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placeholder {
    /// `$1`, `$2`, … (Postgres)
    Numbered,
    /// `?` (MySQL, SQLite)
    Question,
}

/// Which statements accept `RETURNING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Returning {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
}

impl Returning {
    pub const ALL: Returning = Returning {
        insert: true,
        update: true,
        delete: true,
    };
    pub const NONE: Returning = Returning {
        insert: false,
        update: false,
        delete: false,
    };
}

/// How to look at another database on the same connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseSwitch {
    /// Postgres: a new session (databases don't share a connection).
    Reconnect,
    /// MySQL: `USE db` on the session.
    UseStatement,
    /// SQLite: attached databases are schemas of the one connection.
    Attached,
}

impl Dialect {
    /// The one engine switch in rt-sql: version and flavour differences (MySQL
    /// vs MariaDB `RETURNING`) are decided here and in the engine folders.
    ///
    /// The server's SQL; `None` for a server of another family (MongoDB),
    /// which has no SQL.
    pub fn for_server(server: &ServerInfo) -> Option<Dialect> {
        Some(match server.product {
            Product::Postgres => engines::postgres::dialect(server),
            Product::MySql | Product::MariaDb => engines::mysql::dialect(server),
            Product::Sqlite => engines::sqlite::dialect(server),
            Product::DuckDb => engines::duckdb::dialect(server),
            Product::MongoDb => return None,
        })
    }

    /// [`Self::for_server`] where SQL is the only way on: a server without
    /// it is an error that names it.
    pub fn sql(server: &ServerInfo) -> Result<Dialect, rt_core::DbError> {
        Dialect::for_server(server).ok_or_else(|| {
            rt_core::DbError::other(format!("{} doesn't run SQL", server.product.name()))
        })
    }

    /// The category of a type name as this engine spells it.
    /// Whether the engine has users, roles and grants (not SQLite).
    pub fn has_users(&self) -> bool {
        self.catalog.users.is_some()
    }

    pub fn type_category(&self, engine_name: &str) -> TypeCategory {
        (self.type_category)(engine_name)
    }

    /// The parameter expression that writes `value` (bound as parameter `n`,
    /// counting from 1) into a column of type `ty`, e.g.
    /// `$3::text::numeric(12,2)` (Postgres) or `?`.
    pub fn write_param(&self, n: usize, ty: &ColumnType, value: &Value) -> String {
        (self.write_param)(n, ty, matches!(value, Value::Bytes(_)))
    }

    /// The parameter expression a column of type `ty` is compared with, for
    /// `value` as it was loaded (a key, "only if unchanged").
    pub fn compare_param(&self, n: usize, ty: &ColumnType, value: &Value) -> String {
        (self.compare_param)(n, ty, matches!(value, Value::Bytes(_)))
    }

    /// How many bytes a binary column's `value` holds; `None` for
    /// NULL.
    pub fn binary_len(&self, value: &Value) -> Option<u64> {
        match value {
            Value::Null | Value::Missing => None,
            Value::Bson(b) => Some(b.shell().len() as u64),
            Value::Bytes(b) => Some(b.len() as u64),
            Value::Truncated { total_len, .. } => Some(u64::from(*total_len)),
            Value::Text(t) => Some(match t.strip_prefix("\\x") {
                Some(hex) if self.binary_as_hex => hex.len() as u64 / 2,
                _ => t.len() as u64,
            }),
        }
    }

    /// See the `bool_text` field.
    pub fn bool_text(&self, value: bool) -> &'static str {
        self.bool_text[usize::from(value)]
    }

    /// See the `returned` field; `column` is already quoted.
    pub fn returned(&self, column: &str) -> String {
        (self.returned)(column)
    }

    /// See the `same_text` field; `column` is already quoted.
    pub fn same_text(&self, column: &str, ty: &ColumnType, param: &str) -> String {
        (self.same_text)(column, ty, param)
    }

    /// A plain parameter marker, for values bound with their own type.
    pub fn param(&self, n: usize) -> String {
        match self.placeholder {
            Placeholder::Numbered => format!("${n}"),
            Placeholder::Question => "?".to_string(),
        }
    }
}
