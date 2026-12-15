//! MySQL and MariaDB session (Spike D2, docs/driver-notes.md): the text
//! protocol (`query_iter`), rows read on demand, so a reader that stops
//! pauses the server ("Sending to client"). Cancel is `KILL QUERY` from a
//! short-lived second connection with the same options.
//!
//! Statements with bound parameters use a prepared statement, whose rows come
//! back binary-encoded and are printed as text (see [`cell`]; decision in
//! docs/planning/02-tech-stack.md, 2026-12-07). TLS lands with M1-08.

use std::net::SocketAddr;

use mysql_async::consts::{ColumnFlags, ColumnType as Wire};
use mysql_async::prelude::Queryable;
use mysql_async::{Column, Conn, Opts, OptsBuilder, Params, QueryResult};
use rt_core::{
    ColumnMeta, ColumnOrigin, ColumnType, ConnectionConfig, DbError, Endpoint, Product, Secret,
    ServerInfo, TableRef, TlsMode, Value, Version,
};
use rt_sql::Dialect;

use crate::errors::from_sqlstate;
use crate::session::{Cancel, CancelHandle, ExecOutcome, ResultTx, Sender, Session};
use crate::tls;

pub(crate) struct MySqlSession {
    server: ServerInfo,
    conn: Conn,
    opts: Opts,
    dialect: Dialect,
    /// The server's word on the transaction after the last statement
    /// (2026-12-09): `autocommit = 0`, DDL's implicit commit and a
    /// deadlock's rollback included, which no classifier can follow.
    in_transaction: bool,
}

pub(crate) async fn connect(
    cfg: &ConnectionConfig,
    secret: Option<&Secret>,
    via: Option<SocketAddr>,
) -> Result<Box<dyn Session>, DbError> {
    let mut opts = OptsBuilder::default()
        // Count matched rows, not changed ones: an UPDATE that sets a value it
        // already has must still report 1 (the exactly-one-row check).
        .client_found_rows(true)
        .user(cfg.user.clone())
        .pass(secret.map(|s| s.expose().to_string()))
        .db_name(cfg.database.clone());
    opts = match (via, &cfg.endpoint) {
        (Some(local), _) => opts
            .ip_or_hostname(local.ip().to_string())
            .tcp_port(local.port())
            .prefer_socket(false),
        (None, Endpoint::Tcp { host, port }) => opts
            .ip_or_hostname(host.clone())
            .tcp_port(*port)
            // Otherwise a local server is reached through its socket instead.
            .prefer_socket(false),
        (None, Endpoint::Socket(path)) => opts.socket(Some(path.to_string_lossy().into_owned())),
        (None, Endpoint::File(_)) => {
            return Err(DbError::Connect(
                "a MySQL connection needs a host or a socket file".into(),
            ));
        }
    };
    let host = tls::cert_host(cfg);
    let builder = opts;
    let mut opts = Opts::from(
        builder
            .clone()
            .ssl_opts(tls::mysql_ssl_opts(&cfg.tls, &host)?),
    );
    let mut conn = match Conn::new(opts.clone()).await {
        // PREFERRED: plain when the server doesn't offer TLS.
        Err(mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer))
            if cfg.tls.mode == TlsMode::Prefer =>
        {
            opts = Opts::from(builder);
            Conn::new(opts.clone()).await
        }
        // VERIFY_CA, past a `mysql_async` bug: see `tls::name_valid_for_retry`.
        Err(e) if tls::verify(&cfg.tls) == Some(tls::Verify::Chain) => {
            match tls::name_valid_for_retry(&e) {
                Some(name) => {
                    opts = Opts::from(builder.ssl_opts(tls::mysql_ssl_opts(&cfg.tls, &name)?));
                    Conn::new(opts.clone()).await
                }
                None => Err(e),
            }
        }
        other => other,
    }
    .map_err(|e| connect_error(e, &host))?;
    let version: Option<String> = conn
        .query_first(rt_sql::engines::mysql::SERVER_VERSION)
        .await
        .map_err(|e| error(&e))?;
    // `server_version()` gives MariaDB's real version too; only the text says which.
    let product = if version.is_some_and(|v| v.contains("MariaDB")) {
        Product::MariaDb
    } else {
        Product::MySql
    };
    let (major, minor, patch) = conn.server_version();
    let server = ServerInfo {
        product,
        version: Version::new(major.into(), minor.into(), patch.into()),
    };
    Ok(Box::new(MySqlSession {
        dialect: Dialect::for_server(&server),
        server,
        conn,
        opts,
        in_transaction: false,
    }))
}

fn connect_error(e: mysql_async::Error, host: &str) -> DbError {
    if let Some(reason) = tls::failure(&e, host) {
        return reason;
    }
    crate::errors::as_connect(error(&e))
}

/// A syntax error with the position MySQL leaves out (M2-07).
fn located(err: DbError, sql: &str) -> DbError {
    match err {
        DbError::Syntax {
            message,
            code,
            position: None,
        } => DbError::Syntax {
            position: syntax_position(sql, &message),
            message,
            code,
        },
        other => other,
    }
}

/// MySQL and MariaDB report no position, only "… near '<the statement from
/// the error on>' at line N". That text, found in `sql` from line N on,
/// gives the 1-based character position Postgres reports; empty, the end.
fn syntax_position(sql: &str, message: &str) -> Option<u32> {
    const NEAR: &str = " near '";
    const AT: &str = "' at line ";
    let rest = &message[message.find(NEAR)? + NEAR.len()..];
    let end = rest.rfind(AT)?;
    let near = &rest[..end];
    let line: usize = rest[end + AT.len()..].trim().parse().ok()?;
    let line_start: usize = sql
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let byte = if near.is_empty() {
        sql.trim_end().len()
    } else {
        line_start + sql.get(line_start..)?.find(near)?
    };
    u32::try_from(sql.get(..byte)?.chars().count() + 1).ok()
}

/// Server errors by SQLSTATE, refined by MySQL's error number where the
/// state is too broad (42000 covers syntax, access and unknown names).
/// Driver and I/O errors mean the connection is gone.
fn error(e: &mysql_async::Error) -> DbError {
    match e {
        mysql_async::Error::Server(s) => {
            let message = s.message.clone();
            match s.code {
                1064 | 1149 => DbError::Syntax {
                    message,
                    code: Some(s.code.to_string()),
                    position: None,
                },
                1044 | 1142 | 1143 | 1227 => DbError::Permission,
                1045 => DbError::Auth,
                1317 | 3024 | 1969 => DbError::Cancelled,
                1792 => DbError::ReadOnly(message),
                2006 | 2013 | 1053 | 1927 => DbError::ConnectionLost,
                // Duplicate key, foreign key, NOT NULL, CHECK (MySQL 3819, MariaDB 4025).
                1062 | 1586 | 1451 | 1452 | 1216 | 1217 | 1048 | 3819 | 4025 => {
                    DbError::Constraint {
                        message,
                        constraint: None,
                    }
                }
                // Other errors share SQLSTATE 23000 (1052 "ambiguous column").
                _ if s.state.starts_with("23") => DbError::Other {
                    position: None,
                    code: Some(format!("{} ({})", s.code, s.state)),
                    message,
                },
                _ => match from_sqlstate(&s.state, &message) {
                    DbError::Other { message, .. } => DbError::Other {
                        position: None,
                        code: Some(format!("{} ({})", s.code, s.state)),
                        message,
                    },
                    other => other,
                },
            }
        }
        mysql_async::Error::Io(_) | mysql_async::Error::Driver(_) => DbError::ConnectionLost,
        other => DbError::other(other.to_string()),
    }
}

impl MySqlSession {
    /// Reads `SERVER_STATUS_IN_TRANS` from the last OK packet. An error
    /// clears that packet, so then the server is asked again with a ping;
    /// if even that fails, the last known state stands.
    async fn note_transaction(&mut self) {
        if self.conn.last_ok_packet().is_none()
            && self.conn.query_drop(rt_sql::session::ping()).await.is_err()
        {
            return;
        }
        if let Some(ok) = self.conn.last_ok_packet() {
            self.in_transaction = ok
                .status_flags()
                .contains(mysql_async::consts::StatusFlags::SERVER_STATUS_IN_TRANS);
        }
    }

    async fn run_text(&mut self, sql: &str, out: &ResultTx) -> Result<ExecOutcome, DbError> {
        let kill = (self.opts.clone(), self.conn.id());
        let result = self
            .conn
            .query_iter(sql)
            .await
            .map_err(|e| located(error(&e), sql))?;
        let counts = rt_sql::session::counts_rows(&self.dialect, sql);
        stream(result, &self.dialect, counts, kill, out).await
    }

    /// A prepared statement: every value is sent as bytes (the server
    /// converts), and rows come back binary-encoded (see [`cell`]).
    async fn run_bound(
        &mut self,
        sql: &str,
        params: &[Value],
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let mut values = Vec::with_capacity(params.len());
        for p in params {
            values.push(match p {
                Value::Null => mysql_async::Value::NULL,
                Value::Text(t) => mysql_async::Value::Bytes(t.as_bytes().to_vec()),
                Value::Bytes(b) => mysql_async::Value::Bytes(b.to_vec()),
                Value::Truncated { .. } => {
                    return Err(crate::errors::truncated_param());
                }
            });
        }
        let kill = (self.opts.clone(), self.conn.id());
        let result = self
            .conn
            .exec_iter(sql, Params::Positional(values))
            .await
            .map_err(|e| located(error(&e), sql))?;
        let counts = rt_sql::session::counts_rows(&self.dialect, sql);
        stream(result, &self.dialect, counts, kill, out).await
    }
}

/// Streams every result set of `result`: columns, rows in batches, `Done`.
/// `counts`: whether an affected count is rows (`session::counts_rows`).
/// `kill` is the session's options and connection id, to stop the server
/// when the reader goes away.
async fn stream<P: mysql_async::prelude::Protocol>(
    mut result: QueryResult<'_, '_, P>,
    dialect: &Dialect,
    counts: bool,
    kill: (Opts, u32),
    out: &ResultTx,
) -> Result<ExecOutcome, DbError> {
    loop {
        let wire: Vec<Column> = result.columns_ref().to_vec();
        let columns = columns(dialect, &wire);
        let returns_rows = !columns.is_empty();
        // Read before the set is consumed: reading on moves to the next set.
        let affected = (!returns_rows && counts).then(|| result.affected_rows());
        let mut to = Sender::new(out);
        let mut sent = Ok(());
        if returns_rows {
            sent = to.columns(columns).await;
            while sent.is_ok() {
                let Some(row) = result.next().await.map_err(|e| error(&e))? else {
                    break;
                };
                let cells = wire
                    .iter()
                    .enumerate()
                    .map(|(i, c)| cell(row.as_ref(i), c))
                    .collect();
                sent = to.row(cells).await;
            }
        }
        if sent.is_ok() {
            sent = to.done(affected).await;
        }
        if sent.is_err() {
            // Dropping a half-read result reads it all; stop the server
            // first, then the rest is an error packet (1317).
            let _ = kill_query(&kill.0, kill.1).await;
            let _ = result.drop_result().await;
            return Ok(ExecOutcome::Abandoned);
        }
        if result.is_empty() {
            return Ok(ExecOutcome::Completed);
        }
        if !returns_rows {
            // A set without rows: this moves on to the next one.
            result.next().await.map_err(|e| error(&e))?;
        }
    }
}

/// One value: the text protocol sends bytes (text, or raw for binary
/// columns); the binary protocol sends typed values, printed as the text
/// protocol would print them for `column`.
fn cell(v: Option<&mysql_async::Value>, column: &Column) -> Value {
    use mysql_async::Value as My;
    let text = match v {
        None | Some(My::NULL) => return Value::Null,
        Some(My::Bytes(b)) => {
            // BIT is always binary. Other `binary`-charset data (VARBINARY, BLOB)
            // is shown as text when it reads as text: UTF-8 with no control
            // characters but tab and line breaks (DESIGN.md, Grid → Values).
            let binary = column.character_set() == 63;
            let text = std::str::from_utf8(b).ok().filter(|t| {
                !binary
                    || !t
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
            });
            return match text {
                Some(t) if column.column_type() != Wire::MYSQL_TYPE_BIT => Value::text(t),
                _ => Value::Bytes(b.as_slice().into()),
            };
        }
        // ZEROFILL (YEAR is one) pads to the display width: `0000`, `00042`.
        Some(My::Int(n)) => zerofill(n.to_string(), column),
        Some(My::UInt(n)) => zerofill(n.to_string(), column),
        // FLOAT prints 6 significant digits; DOUBLE the shortest exact form.
        Some(My::Float(f)) => float(&format!("{:.5e}", f64::from(*f))),
        Some(My::Double(f)) => float(&format!("{f:e}")),
        Some(My::Date(y, mo, d, h, mi, s, us)) => {
            let date = format!("{y:04}-{mo:02}-{d:02}");
            match column.column_type() {
                Wire::MYSQL_TYPE_DATE | Wire::MYSQL_TYPE_NEWDATE => date,
                _ => format!(
                    "{date} {h:02}:{mi:02}:{s:02}{}",
                    fraction(*us, column.decimals())
                ),
            }
        }
        Some(My::Time(neg, days, h, mi, s, us)) => {
            let hours = u64::from(*days) * 24 + u64::from(*h);
            format!(
                "{}{hours:02}:{mi:02}:{s:02}{}",
                if *neg { "-" } else { "" },
                fraction(*us, column.decimals())
            )
        }
    };
    Value::text(&text)
}

fn zerofill(digits: String, column: &Column) -> String {
    let width = usize::try_from(column.column_length()).unwrap_or(0);
    if column.flags().contains(ColumnFlags::ZEROFILL_FLAG) && digits.len() < width {
        format!("{digits:0>width$}")
    } else {
        digits
    }
}

/// A float as the server prints it, from Rust's `{:e}` form (`-1.2345e-16`):
/// fixed notation while the decimal point is within 14 places left or 15
/// right of the first digit, exponent notation (`1e15`) beyond (measured on
/// MySQL 8.4, 2026-12-07; see docs/driver-notes.md).
fn float(e_form: &str) -> String {
    let Some((mantissa, exp)) = e_form.split_once('e') else {
        return e_form.to_string();
    };
    let Ok(exp) = exp.parse::<i32>() else {
        return e_form.to_string();
    };
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        return format!("{sign}0");
    }
    let point = exp + 1;
    let len = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    if !(-14..=15).contains(&point) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        return format!("{sign}{first}{rest}e{exp}");
    }
    let body = if point <= 0 {
        format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
    } else if point >= len {
        format!("{digits}{}", "0".repeat((point - len) as usize))
    } else {
        let (int, frac) = digits.split_at(point as usize);
        format!("{int}.{frac}")
    };
    format!("{sign}{body}")
}

/// `.ffffff` cut to the column's `digits` (0 to 6), as the server prints it.
fn fraction(micros: u32, digits: u8) -> String {
    let digits = usize::from(digits.min(6));
    if digits == 0 {
        return String::new();
    }
    let six = format!("{micros:06}");
    format!(".{}", &six[..digits])
}

/// Column metadata from the wire; origin from `org_table`/`org_name`
/// (empty for computed columns).
fn columns(dialect: &Dialect, wire: &[Column]) -> Vec<ColumnMeta> {
    wire.iter()
        .map(|c| {
            let engine_name = wire_name(c);
            let table = c.org_table_str();
            let column = c.org_name_str();
            ColumnMeta {
                name: c.name_str().into_owned(),
                ty: ColumnType {
                    category: dialect.type_category(&engine_name),
                    engine_name,
                },
                origin: (!table.is_empty() && !column.is_empty()).then(|| ColumnOrigin::Named {
                    table: TableRef {
                        database: Some(c.schema_str().into_owned()),
                        schema: None,
                        name: table.into_owned(),
                    },
                    column: column.into_owned(),
                }),
                nullable: None,
            }
        })
        .collect()
}

/// The type name the wire allows: coarser than the catalog's `COLUMN_TYPE`
/// (no lengths, MariaDB's JSON is a blob), refined by the schema cache.
fn wire_name(c: &Column) -> String {
    let flags = c.flags();
    // Character set 63 is `binary`: BLOB and VARBINARY rather than TEXT and VARCHAR.
    let binary = c.character_set() == 63;
    let unsigned = if flags.contains(ColumnFlags::UNSIGNED_FLAG) {
        " unsigned"
    } else {
        ""
    };
    let name = match c.column_type() {
        Wire::MYSQL_TYPE_TINY if c.column_length() == 1 => "tinyint(1)",
        Wire::MYSQL_TYPE_TINY => "tinyint",
        Wire::MYSQL_TYPE_SHORT => "smallint",
        Wire::MYSQL_TYPE_INT24 => "mediumint",
        Wire::MYSQL_TYPE_LONG => "int",
        Wire::MYSQL_TYPE_LONGLONG => "bigint",
        Wire::MYSQL_TYPE_DECIMAL | Wire::MYSQL_TYPE_NEWDECIMAL => "decimal",
        Wire::MYSQL_TYPE_FLOAT => "float",
        Wire::MYSQL_TYPE_DOUBLE => "double",
        Wire::MYSQL_TYPE_YEAR => "year",
        Wire::MYSQL_TYPE_DATE | Wire::MYSQL_TYPE_NEWDATE => "date",
        Wire::MYSQL_TYPE_TIME | Wire::MYSQL_TYPE_TIME2 => "time",
        Wire::MYSQL_TYPE_DATETIME | Wire::MYSQL_TYPE_DATETIME2 => "datetime",
        Wire::MYSQL_TYPE_TIMESTAMP | Wire::MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        Wire::MYSQL_TYPE_JSON => "json",
        Wire::MYSQL_TYPE_BIT => "bit",
        Wire::MYSQL_TYPE_GEOMETRY => "geometry",
        Wire::MYSQL_TYPE_NULL => "null",
        Wire::MYSQL_TYPE_ENUM => "enum",
        Wire::MYSQL_TYPE_SET => "set",
        Wire::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => "enum",
        Wire::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => "set",
        Wire::MYSQL_TYPE_STRING if binary => "binary",
        Wire::MYSQL_TYPE_STRING => "char",
        Wire::MYSQL_TYPE_VARCHAR | Wire::MYSQL_TYPE_VAR_STRING if binary => "varbinary",
        Wire::MYSQL_TYPE_VARCHAR | Wire::MYSQL_TYPE_VAR_STRING => "varchar",
        Wire::MYSQL_TYPE_TINY_BLOB
        | Wire::MYSQL_TYPE_MEDIUM_BLOB
        | Wire::MYSQL_TYPE_LONG_BLOB
        | Wire::MYSQL_TYPE_BLOB
            if binary =>
        {
            "blob"
        }
        Wire::MYSQL_TYPE_TINY_BLOB
        | Wire::MYSQL_TYPE_MEDIUM_BLOB
        | Wire::MYSQL_TYPE_LONG_BLOB
        | Wire::MYSQL_TYPE_BLOB => "text",
        _ => "",
    };
    match name {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "decimal" | "float"
        | "double" => format!("{name}{unsigned}"),
        _ => name.to_string(),
    }
}

/// `KILL QUERY` from a new connection with the session's options.
async fn kill_query(opts: &Opts, id: u32) -> Result<(), DbError> {
    let mut killer = Conn::new(opts.clone()).await.map_err(|e| error(&e))?;
    let killed = killer
        .query_drop(rt_sql::engines::mysql::kill_query(id))
        .await
        .map_err(|e| error(&e));
    let _ = killer.disconnect().await;
    killed
}

struct MySqlCancel {
    opts: Opts,
    id: u32,
}

#[async_trait::async_trait]
impl Cancel for MySqlCancel {
    async fn cancel(&self) -> Result<(), DbError> {
        kill_query(&self.opts, self.id).await
    }
}

#[async_trait::async_trait]
impl Session for MySqlSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        sql: &str,
        params: &[Value],
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let result = if params.is_empty() {
            self.run_text(sql, out).await
        } else {
            self.run_bound(sql, params, out).await
        };
        if !matches!(result, Err(DbError::ConnectionLost)) {
            self.note_transaction().await;
        }
        result
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(MySqlCancel {
            opts: self.opts.clone(),
            id: self.conn.id(),
        })
    }

    /// From the server's status flags (`Conn::status()` is crate-private,
    /// but `last_ok_packet()` carries them).
    fn in_transaction(&self) -> Option<bool> {
        Some(self.in_transaction)
    }
}

#[cfg(test)]
mod tests {
    use super::{float, fraction, syntax_position};

    /// MySQL 8.4's wording; MariaDB's is the same.
    #[test]
    fn syntax_positions_from_the_near_text() {
        let m = |near: &str, line: u32| {
            format!(
                "You have an error in your SQL syntax; check the manual that corresponds to \
                 your MySQL server version for the right syntax to use near '{near}' at line {line}"
            )
        };
        let cases: &[(&str, String, Option<u32>)] = &[
            ("SELECT * FORM k", m("FORM k", 1), Some(10)),
            // Line 2: the same text earlier on line 1 is skipped.
            ("SELECT 'x' AS x\n, x x x", m("x x", 2), Some(19)),
            // Characters, not bytes.
            ("SELECT 'é' FORM k", m("FORM k", 1), Some(12)),
            // At the end: just past the last character.
            ("SELECT 1 +  ", m("", 1), Some(11)),
            // Quotes in the near text.
            ("SELECT * FORM 'a'", m("FORM 'a'", 1), Some(10)),
            ("SELECT 1", "something else".into(), None),
            ("SELECT 1", m("nope", 1), None),
        ];
        for (sql, message, want) in cases {
            assert_eq!(syntax_position(sql, message), *want, "{sql:?}");
        }
    }

    /// Server output measured on MySQL 8.4 (`mysql --batch --raw`).
    #[test]
    fn doubles_print_as_the_server_does() {
        for (value, server) in [
            (1e14, "100000000000000"),
            (1e15, "1e15"),
            (1.5e15, "1.5e15"),
            (1.23456789012345e19, "1.23456789012345e19"),
            (1.7976931348623157e308, "1.7976931348623157e308"),
            (-1e15, "-1e15"),
            (1.5e-4, "0.00015"),
            (1e-10, "0.0000000001"),
            (1.2345e-15, "0.0000000000000012345"),
            (1.2345e-16, "1.2345e-16"),
            (1.234567890123e-9, "0.000000001234567890123"),
            (1e-18, "1e-18"),
            (-1e-19, "-1e-19"),
            (1.0 / 3.0, "0.3333333333333333"),
            (2.25, "2.25"),
            (0.0, "0"),
        ] {
            assert_eq!(float(&format!("{value:e}")), server, "{value:e}");
        }
    }

    #[test]
    fn floats_print_six_significant_digits() {
        for (value, server) in [
            (1_234_567.0_f32, "1234570"),
            (16_777_216.0, "16777200"),
            (9_999_999.0, "10000000"),
            (999_999.0, "999999"),
            (1e14, "100000000000000"),
            (1e15, "1e15"),
            (1.5e20, "1.5e20"),
            (-3.40282e38, "-3.40282e38"),
            (1.0 / 3.0, "0.333333"),
            (1.5e-10, "0.00000000015"),
            (1.23456, "1.23456"),
            (0.1, "0.1"),
        ] {
            assert_eq!(
                float(&format!("{:.5e}", f64::from(value))),
                server,
                "{value:e}"
            );
        }
    }

    #[test]
    fn fractions_follow_the_column_scale() {
        assert_eq!(fraction(5, 0), "");
        assert_eq!(fraction(5, 6), ".000005");
        assert_eq!(fraction(120_000, 2), ".12");
    }
}
