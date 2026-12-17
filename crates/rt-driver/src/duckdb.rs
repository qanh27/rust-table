//! DuckDB session: like SQLite's, a connection lives on one dedicated
//! thread and `execute` sends it requests. Every session of a file shares
//! one database instance (a registry keyed by the file), each with its own
//! connection to it: DuckDB lets one process write a file only through one
//! instance. Rows stream: a statement's result is fetched a chunk at a
//! time, and when the reader stops, `send_blocking` blocks and DuckDB stops.
//!
//! Every value is sent as DuckDB's own text (`CAST(x AS VARCHAR)`), which
//! the edit guard compares against; binary values are sent as bytes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use duckdb::core::{LogicalTypeHandle, LogicalTypeId};
use duckdb::types::{TimeUnit, Value as Duck, ValueRef};
use duckdb::{AccessMode, Config, Connection, InterruptHandle};
use rt_core::{
    ColumnMeta, ColumnType, ConnectionConfig, DbError, Endpoint, MEMORY, Product, SafeMode,
    ServerInfo, Value, Version,
};
use rt_sql::Dialect;

use crate::errors::from_duckdb;
use crate::session::{Cancel, CancelHandle, ExecOutcome, ResultTx, Sender, Session};

struct Request {
    sql: String,
    params: Vec<Value>,
    out: ResultTx,
    reply: async_channel::Sender<Result<ExecOutcome, DbError>>,
}

pub(crate) struct DuckSession {
    server: ServerInfo,
    requests: mpsc::Sender<Request>,
    interrupt: Arc<InterruptHandle>,
}

/// One open database: the connection sessions clone theirs from, and the
/// settings it was opened with.
pub struct Shared {
    base: Mutex<Connection>,
    read_only: bool,
    deny_file_access: bool,
}

/// The open databases, by file (or by connection, for one in memory).
fn registry() -> &'static Mutex<HashMap<String, Weak<Shared>>> {
    static OPEN: OnceLock<Mutex<HashMap<String, Weak<Shared>>>> = OnceLock::new();
    OPEN.get_or_init(Default::default)
}

/// Opens the file (never creates it: a new database is its own action), or
/// joins the instance already open on it. Safe mode Read-only opens it read
/// only, so DuckDB itself refuses writes; the connection's file-access
/// switch turns DuckDB's external access off. Extensions are never
/// installed or loaded unasked.
pub(crate) async fn connect(cfg: &ConnectionConfig) -> Result<Box<dyn Session>, DbError> {
    let Endpoint::File(path) = &cfg.endpoint else {
        return Err(DbError::Connect(
            "a DuckDB connection needs a database file".into(),
        ));
    };
    let memory = path.as_os_str() == MEMORY;
    let key = if memory {
        format!("{MEMORY}{:?}", cfg.id)
    } else {
        if !path.is_file() {
            return Err(DbError::Connect(format!(
                "no DuckDB file at {}",
                path.display()
            )));
        }
        std::fs::canonicalize(path)
            .map_err(|e| DbError::Connect(e.to_string()))?
            .display()
            .to_string()
    };
    let open = Open {
        key,
        path: (!memory).then(|| path.clone()),
        read_only: cfg.safe_mode == SafeMode::ReadOnly,
        deny_file_access: cfg.deny_file_access,
    };
    let (requests, incoming) = mpsc::channel::<Request>();
    let (ready_tx, ready_rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("rt-duckdb-session".into())
        .spawn(move || match open.connection() {
            Ok((shared, conn)) => {
                let version = conn.version().unwrap_or_default();
                let server = ServerInfo {
                    product: Product::DuckDb,
                    version: Version::parse_leading(version.trim_start_matches('v'))
                        .unwrap_or(Version::new(0, 0, 0)),
                };
                if ready_tx
                    .send_blocking(Ok((conn.interrupt_handle(), server)))
                    .is_ok()
                    && let Some(d) = Dialect::for_server(&server)
                {
                    serve(&conn, &incoming, &d);
                }
                drop(conn);
                drop(shared);
            }
            Err(e) => {
                let _ = ready_tx.send_blocking(Err(e));
            }
        })
        .map_err(|e| DbError::Connect(e.to_string()))?;
    let (interrupt, server) = ready_rx
        .recv()
        .await
        .map_err(|_| DbError::ConnectionLost)??;
    Ok(Box::new(DuckSession {
        server,
        requests,
        interrupt,
    }))
}

/// What a session opens.
struct Open {
    key: String,
    /// `None`: in memory.
    path: Option<PathBuf>,
    read_only: bool,
    deny_file_access: bool,
}

impl Open {
    /// The shared instance (kept alive by the session) and the session's
    /// own connection to it.
    fn connection(&self) -> Result<(Arc<Shared>, Connection), DbError> {
        let connect_error = |e: duckdb::Error| crate::errors::as_connect(from_duckdb(&e, None));
        let mut open = registry()
            .lock()
            .map_err(|_| DbError::Connect("the DuckDB registry failed".into()))?;
        open.retain(|_, w| w.strong_count() > 0);
        let shared = match open.get(&self.key).and_then(Weak::upgrade) {
            Some(s) => {
                if s.read_only != self.read_only || s.deny_file_access != self.deny_file_access {
                    return Err(DbError::Connect(
                        "this file is open in another connection with other settings (read \
                         only, or file access): close that one first"
                            .into(),
                    ));
                }
                s
            }
            None => {
                let config = Config::default()
                    .access_mode(if self.read_only {
                        AccessMode::ReadOnly
                    } else {
                        AccessMode::ReadWrite
                    })
                    .and_then(|c| c.enable_autoload_extension(false))
                    .and_then(|c| c.with("autoinstall_known_extensions", "false"))
                    .and_then(|c| c.enable_external_access(!self.deny_file_access))
                    .map_err(connect_error)?;
                let base = match &self.path {
                    Some(p) => Connection::open_with_flags(p, config),
                    None => Connection::open_in_memory_with_flags(config),
                }
                .map_err(connect_error)?;
                let s = Arc::new(Shared {
                    base: Mutex::new(base),
                    read_only: self.read_only,
                    deny_file_access: self.deny_file_access,
                });
                open.insert(self.key.clone(), Arc::downgrade(&s));
                s
            }
        };
        let conn = shared
            .base
            .lock()
            .map_err(|_| DbError::Connect("the DuckDB instance failed".into()))?
            .try_clone()
            .map_err(connect_error)?;
        drop(open);
        Ok((shared, conn))
    }
}

/// A connection to `path`'s shared instance, read-write with file access,
/// creating the file if it is missing: for setting a file up outside a
/// session (tests). Going through the registry matters: two instances on
/// one file in one process aren't detected by DuckDB, and neither sees the
/// other's writes.
pub fn shared_connection(path: &Path) -> Result<SharedConnection, DbError> {
    if !path.exists() {
        drop(Connection::open(path).map_err(|e| from_duckdb(&e, None))?);
    }
    let key = std::fs::canonicalize(path)
        .map_err(|e| DbError::Connect(e.to_string()))?
        .display()
        .to_string();
    let open = Open {
        key,
        path: Some(path.to_path_buf()),
        read_only: false,
        deny_file_access: false,
    };
    open.connection().map(|(instance, conn)| SharedConnection {
        conn,
        _instance: instance,
    })
}

/// A connection that keeps its instance registered while it lives.
pub struct SharedConnection {
    conn: Connection,
    _instance: Arc<Shared>,
}

impl std::ops::Deref for SharedConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

fn serve(conn: &Connection, incoming: &mpsc::Receiver<Request>, dialect: &Dialect) {
    // Ends when the session (the only sender) is dropped.
    while let Ok(req) = incoming.recv() {
        let result = run(conn, &req.sql, &req.params, &req.out, dialect);
        let _ = req.reply.send_blocking(result);
    }
}

/// How a column's values are printed: by its type, where the value alone
/// doesn't say (a time zone, BIT's and BIGNUM's bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Print {
    Plain,
    WithZone,
    Bits,
    BigNum,
    /// Sent as a number under lossless conversion.
    Bool,
    /// Sent as bytes under lossless conversion.
    TimeTz,
    Uuid,
    HugeInt,
    UHugeInt,
}

fn run(
    conn: &Connection,
    sql: &str,
    params: &[Value],
    out: &ResultTx,
    dialect: &Dialect,
) -> Result<ExecOutcome, DbError> {
    let error = |e: duckdb::Error| from_duckdb(&e, Some(sql));
    let mut stmt = conn.prepare(sql).map_err(error)?;
    if stmt.parameter_count() != params.len() {
        return Err(DbError::other(format!(
            "the statement has {} parameters but {} values were given",
            stmt.parameter_count(),
            params.len()
        )));
    }
    let mut bound = Vec::with_capacity(params.len());
    for p in params {
        bound.push(match p {
            Value::Null | Value::Missing => Duck::Null,
            Value::Bson(_) => return Err(crate::errors::document_param()),
            Value::Text(t) => Duck::Text(t.to_string()),
            Value::Bytes(b) => Duck::Blob(b.to_vec()),
            Value::Truncated { .. } => return Err(crate::errors::truncated_param()),
        });
    }
    // Origins come from DuckDB's parse of a read, asked before the
    // statement runs: another query on the connection would end its result.
    let writes = !rt_sql::classify::classify(dialect, sql).is_read();
    let parsed = if writes {
        None
    } else {
        conn.query_row(rt_sql::engines::duckdb::ORIGINS, [sql], |r| {
            r.get::<_, String>(0)
        })
        .ok()
    };
    let lossless =
        (0..stmt.column_count()).any(|i| stmt.column_logical_type(i).id() == LogicalTypeId::TimeTZ);
    let _lossless = if lossless {
        conn.execute_batch(rt_sql::engines::duckdb::LOSSLESS_ON)
            .map_err(error)?;
        Some(Reset(conn))
    } else {
        None
    };
    // Executed streaming: rows are fetched as they are read.
    drop(
        stmt.stream_arrow(duckdb::params_from_iter(bound.iter()))
            .map_err(error)?,
    );
    let count = stmt.column_count();
    let names: Vec<String> = (0..count)
        .map(|i| stmt.column_name(i).cloned().unwrap_or_default())
        .collect();
    let types: Vec<LogicalTypeHandle> = (0..count).map(|i| stmt.column_logical_type(i)).collect();
    let ids: Vec<LogicalTypeId> = types.iter().map(LogicalTypeHandle::id).collect();
    let mut to = Sender::new(out);
    let mut rows = stmt.raw_query();

    // DDL, SET and transaction control answer `Success`; INSERT, UPDATE,
    // DELETE and COPY the rows they changed, as `Count`.
    let single = |name: &str, id: LogicalTypeId| names == [name] && ids == [id];
    if single("Success", LogicalTypeId::Boolean) {
        while rows.next().map_err(error)?.is_some() {}
        return done(&mut to, None);
    }
    if writes && single("Count", LogicalTypeId::Bigint) {
        let mut affected = None;
        while let Some(row) = rows.next().map_err(error)? {
            if let ValueRef::BigInt(n) = row.get_ref(0).map_err(error)? {
                affected = Some(u64::try_from(n).unwrap_or(0));
            }
        }
        return done(&mut to, affected);
    }

    let prints: Vec<Print> = ids
        .iter()
        .map(|id| match id {
            LogicalTypeId::TimestampTZ => Print::WithZone,
            LogicalTypeId::TimeTZ => Print::TimeTz,
            LogicalTypeId::Boolean => Print::Bool,
            LogicalTypeId::Uuid => Print::Uuid,
            LogicalTypeId::Hugeint => Print::HugeInt,
            LogicalTypeId::UHugeint => Print::UHugeInt,
            LogicalTypeId::Bit => Print::Bits,
            LogicalTypeId::Bignum => Print::BigNum,
            _ => Print::Plain,
        })
        .collect();
    let origins = match &parsed {
        Some(json) => rt_sql::engines::duckdb::parse_origins(json, &names),
        None => vec![None; names.len()],
    };
    let columns = names
        .iter()
        .zip(&types)
        .zip(origins)
        .map(|((name, t), origin)| {
            let engine_name = type_name(t);
            ColumnMeta {
                name: name.clone(),
                ty: ColumnType {
                    category: dialect.type_category(&engine_name),
                    engine_name,
                },
                origin,
                nullable: None,
            }
        })
        .collect();
    if to.columns_blocking(columns).is_err() {
        return Ok(ExecOutcome::Abandoned);
    }
    while let Some(row) = rows.next().map_err(error)? {
        let mut cells = Vec::with_capacity(count);
        for (i, print) in prints.iter().enumerate() {
            cells.push(value(row.get_ref(i).map_err(error)?, *print));
        }
        if to.row_blocking(cells).is_err() {
            // Dropping the rows closes the result: DuckDB reads no further.
            return Ok(ExecOutcome::Abandoned);
        }
    }
    done(&mut to, None)
}

/// Turns lossless conversion off again when the statement's result is done.
struct Reset<'a>(&'a Connection);

impl Drop for Reset<'_> {
    fn drop(&mut self) {
        // Fails only where every statement does (a failed transaction);
        // the next one with a TIMETZ column sets it again.
        let _ = self.0.execute_batch(rt_sql::engines::duckdb::LOSSLESS_OFF);
    }
}

fn done(to: &mut Sender<'_>, affected: Option<u64>) -> Result<ExecOutcome, DbError> {
    Ok(if to.done_blocking(affected).is_err() {
        ExecOutcome::Abandoned
    } else {
        ExecOutcome::Completed
    })
}

/// A column type's name as `duckdb_columns().data_type` spells it.
fn type_name(t: &LogicalTypeHandle) -> String {
    use LogicalTypeId as L;
    let id = t.id();
    if id != L::Enum
        && let Some(alias) = t.get_alias()
    {
        return alias.to_ascii_uppercase();
    }
    let children = |sep: &str| {
        (0..t.num_children())
            .map(|i| format!("{} {}", t.child_name(i), type_name(&t.child(i))))
            .collect::<Vec<_>>()
            .join(sep)
    };
    match id {
        L::Boolean => "BOOLEAN".into(),
        L::Tinyint => "TINYINT".into(),
        L::Smallint => "SMALLINT".into(),
        L::Integer => "INTEGER".into(),
        L::Bigint => "BIGINT".into(),
        L::Hugeint => "HUGEINT".into(),
        L::UTinyint => "UTINYINT".into(),
        L::USmallint => "USMALLINT".into(),
        L::UInteger => "UINTEGER".into(),
        L::UBigint => "UBIGINT".into(),
        L::UHugeint => "UHUGEINT".into(),
        L::Float => "FLOAT".into(),
        L::Double => "DOUBLE".into(),
        L::Decimal => format!("DECIMAL({},{})", t.decimal_width(), t.decimal_scale()),
        L::Varchar => "VARCHAR".into(),
        L::Blob => "BLOB".into(),
        L::Date => "DATE".into(),
        L::Time => "TIME".into(),
        L::TimeTZ => "TIME WITH TIME ZONE".into(),
        L::Timestamp => "TIMESTAMP".into(),
        L::TimestampS => "TIMESTAMP_S".into(),
        L::TimestampMs => "TIMESTAMP_MS".into(),
        L::TimestampNs => "TIMESTAMP_NS".into(),
        L::TimestampTZ => "TIMESTAMP WITH TIME ZONE".into(),
        L::Interval => "INTERVAL".into(),
        L::Uuid => "UUID".into(),
        L::Bit => "BIT".into(),
        L::Bignum => "BIGNUM".into(),
        L::Enum => "ENUM".into(),
        L::List => format!("{}[]", type_name(&t.child(0))),
        L::Array => format!("{}[]", type_name(&t.child(0))),
        L::Map => format!(
            "MAP({}, {})",
            type_name(&t.child(0)),
            type_name(&t.child(1))
        ),
        L::Struct => format!("STRUCT({})", children(", ")),
        L::Union => format!("UNION({})", children(", ")),
        L::SqlNull => "\"NULL\"".into(),
        other => format!("{other:?}").to_ascii_uppercase(),
    }
}

/// A cell as DuckDB's own text; binary values as bytes.
fn value(v: ValueRef<'_>, print: Print) -> Value {
    match (v, print) {
        (ValueRef::Null, _) => Value::Null,
        (ValueRef::Blob(b), Print::Bits) => Value::text(&bit_text(b)),
        (ValueRef::Blob(b), Print::BigNum) => Value::text(&bignum_text(b)),
        (ValueRef::TinyInt(n), Print::Bool) => Value::text(if n == 0 { "false" } else { "true" }),
        (ValueRef::Blob(b), Print::TimeTz) => match <[u8; 8]>::try_from(b) {
            Ok(raw) => Value::text(&time_tz_text(u64::from_le_bytes(raw))),
            Err(_) => Value::Bytes(b.into()),
        },
        (ValueRef::Blob(b), Print::Uuid | Print::HugeInt | Print::UHugeInt) => {
            match <[u8; 16]>::try_from(b) {
                Ok(raw) => Value::text(&match print {
                    Print::Uuid => uuid_text(raw),
                    Print::HugeInt => i128::from_le_bytes(raw).to_string(),
                    _ => u128::from_le_bytes(raw).to_string(),
                }),
                Err(_) => Value::Bytes(b.into()),
            }
        }
        (ValueRef::Blob(b) | ValueRef::Geometry(b), _) => Value::Bytes(b.into()),
        (ValueRef::Text(t), _) => Value::text(&String::from_utf8_lossy(t)),
        (ValueRef::Timestamp(unit, n), Print::WithZone) => {
            Value::text(&format!("{}+00", timestamp_text(unit, n)))
        }
        (v, _) => Value::text(&text(&v.to_owned())),
    }
}

/// A value as `CAST(v AS VARCHAR)` prints it.
fn text(v: &Duck) -> String {
    match v {
        Duck::Null => "NULL".into(),
        Duck::Boolean(b) => b.to_string(),
        Duck::TinyInt(n) => n.to_string(),
        Duck::SmallInt(n) => n.to_string(),
        Duck::Int(n) => n.to_string(),
        Duck::BigInt(n) => n.to_string(),
        Duck::HugeInt(n) => n.to_string(),
        Duck::UTinyInt(n) => n.to_string(),
        Duck::USmallInt(n) => n.to_string(),
        Duck::UInt(n) => n.to_string(),
        Duck::UBigInt(n) => n.to_string(),
        Duck::UHugeInt(n) => n.to_string(),
        Duck::Float(f) => float_text(format!("{f:?}")),
        Duck::Double(f) => float_text(format!("{f:?}")),
        Duck::Decimal(d) => d.to_string(),
        Duck::Timestamp(unit, n) => timestamp_text(*unit, *n),
        Duck::Text(t) => t.clone(),
        Duck::Blob(b) | Duck::Geometry(b) => blob_text(b),
        Duck::Date32(days) => date_text(*days),
        Duck::Time64(unit, n) => time_text(*unit, *n),
        Duck::Interval {
            months,
            days,
            nanos,
        } => interval_text(*months, *days, nanos / 1000),
        Duck::Enum(label) => label.clone(),
        Duck::List(items) | Duck::Array(items) => format!(
            "[{}]",
            items.iter().map(child).collect::<Vec<_>>().join(", ")
        ),
        Duck::Struct(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(k, v)| format!("{}: {}", escaped(k, true), child(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Duck::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(k, v)| format!("{}={}", child(k), child(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Duck::Union(v) => text(v),
        other => format!("{other:?}"),
    }
}

/// A value inside a list, struct or map: NULL and nested values as they
/// are, the rest quoted where DuckDB quotes them.
fn child(v: &Duck) -> String {
    match v {
        Duck::Null
        | Duck::List(_)
        | Duck::Array(_)
        | Duck::Struct(_)
        | Duck::Map(_)
        | Duck::Union(_) => text(v),
        other => escaped(&text(other), false),
    }
}

/// DuckDB's quoting of text inside a nested value: quoted when empty, with
/// space at either end, `null` in any case, or holding one of `"'(),:=[\]{}`
/// (a struct's key always); `'` and `\` escaped with `\` then.
fn escaped(s: &str, key: bool) -> String {
    let special = |c: char| "\"'(),:=[\\]{}".contains(c);
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r');
    let quote = key
        || s.is_empty()
        || s.starts_with(space)
        || (s.len() >= 2 && s.ends_with(space))
        || s.eq_ignore_ascii_case("null")
        || s.chars().any(special);
    if !quote {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// Rust's shortest text for a float (`{:?}`) in DuckDB's form: `1e+20`,
/// `1.5e-07`, `nan`. DOUBLEs come out as DuckDB prints them but for a
/// last digit at an exact half (`.25` printed `.3`, DuckDB `.2`), and
/// some FLOATs with more digits there; the edit guard compares floats as
/// numbers for that reason.
fn float_text(debug: String) -> String {
    match debug.as_str() {
        "NaN" => return "nan".into(),
        "inf" | "-inf" => return debug,
        _ => {}
    }
    match debug.split_once('e') {
        Some((mantissa, exp)) => {
            let (sign, digits) = match exp.strip_prefix('-') {
                Some(d) => ('-', d),
                None => ('+', exp),
            };
            format!("{mantissa}e{sign}{digits:0>2}")
        }
        None => debug,
    }
}

const DAY_MICROS: i64 = 86_400_000_000;

/// `days` since 1970-01-01 as `YYYY-MM-DD`, ` (BC)` after a date before
/// year 1; DuckDB's infinite dates as `infinity`.
fn date_text(days: i32) -> String {
    match days {
        i32::MAX => return "infinity".into(),
        d if d == -i32::MAX => return "-infinity".into(),
        _ => {}
    }
    // Days to the proleptic Gregorian calendar (Howard Hinnant's method).
    let z = i64::from(days) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if year <= 0 {
        format!("{:04}-{month:02}-{day:02} (BC)", 1 - year)
    } else {
        format!("{year:04}-{month:02}-{day:02}")
    }
}

/// A time of day as `HH:MM:SS`, its fraction after a `.` without trailing
/// zeros (`01:02:03.5`).
fn clock(micros: i64, nanos: Option<i64>) -> String {
    let secs = micros / 1_000_000;
    let mut out = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    let fraction = match nanos {
        Some(n) => format!("{:09}", (micros % 1_000_000) * 1000 + n),
        None => format!("{:06}", micros % 1_000_000),
    };
    let fraction = fraction.trim_end_matches('0');
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

fn time_text(unit: TimeUnit, n: i64) -> String {
    match unit {
        TimeUnit::Nanosecond => clock(n / 1000, Some(n % 1000)),
        other => clock(other.to_micros(n), None),
    }
}

fn timestamp_text(unit: TimeUnit, n: i64) -> String {
    match n {
        i64::MAX => return "infinity".into(),
        n if n == -i64::MAX => return "-infinity".into(),
        _ => {}
    }
    let (micros, nanos) = match unit {
        TimeUnit::Nanosecond => (n.div_euclid(1000), Some(n.rem_euclid(1000))),
        other => (other.to_micros(n), None),
    };
    let days = micros.div_euclid(DAY_MICROS);
    let date = date_text(i32::try_from(days).unwrap_or(i32::MAX - 1));
    // ` (BC)` stays with the date: `0010-01-01 (BC) 10:00:00`.
    format!("{date} {}", clock(micros.rem_euclid(DAY_MICROS), nanos))
}

/// `1 year 2 months 3 days 04:05:06.5`, `00:00:00` for none.
fn interval_text(months: i32, days: i32, micros: i64) -> String {
    let mut parts = Vec::new();
    let mut unit = |n: i64, name: &str| {
        if n != 0 {
            let plural = if n == 1 || n == -1 { "" } else { "s" };
            parts.push(format!("{n} {name}{plural}"));
        }
    };
    unit(i64::from(months / 12), "year");
    unit(i64::from(months % 12), "month");
    unit(i64::from(days), "day");
    if micros != 0 || parts.is_empty() {
        let sign = if micros < 0 { "-" } else { "" };
        let m = micros.unsigned_abs();
        let secs = m / 1_000_000;
        let mut time = format!(
            "{sign}{:02}:{:02}:{:02}",
            secs / 3600,
            secs / 60 % 60,
            secs % 60
        );
        let fraction = format!("{:06}", m % 1_000_000);
        let fraction = fraction.trim_end_matches('0');
        if !fraction.is_empty() {
            time.push('.');
            time.push_str(fraction);
        }
        parts.push(time);
    }
    parts.join(" ")
}

/// DuckDB's TIMETZ bits: the time's microseconds above 24 bits that hold
/// the offset as `15:59:59 - offset` seconds. Printed `01:02:03+05:30`.
fn time_tz_text(bits: u64) -> String {
    const MAX_OFFSET: i64 = 16 * 60 * 60 - 1;
    let micros = i64::try_from(bits >> 24).unwrap_or(0);
    let offset = MAX_OFFSET - i64::try_from(bits & 0xFF_FFFF).unwrap_or(0);
    let sign = if offset < 0 { '-' } else { '+' };
    let o = offset.abs();
    let mut out = format!("{}{sign}{:02}", clock(micros, None), o / 3600);
    if o % 3600 != 0 {
        out.push_str(&format!(":{:02}", o / 60 % 60));
    }
    if o % 60 != 0 {
        out.push_str(&format!(":{:02}", o % 60));
    }
    out
}

fn uuid_text(raw: [u8; 16]) -> String {
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A BLOB as text: printable ASCII as it is, other bytes (and `\ ' "`)
/// as `\xHH`.
fn blob_text(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    for &c in b {
        if (32..=126).contains(&c) && !matches!(c, b'\\' | b'\'' | b'"') {
            out.push(char::from(c));
        } else {
            out.push_str(&format!("\\x{c:02X}"));
        }
    }
    out
}

/// BIT's bytes: the count of padding bits, then the bits, the first
/// byte's padding first.
fn bit_text(b: &[u8]) -> String {
    let Some((&padding, data)) = b.split_first() else {
        return String::new();
    };
    data.iter()
        .flat_map(|byte| {
            (0..8)
                .rev()
                .map(move |i| if byte >> i & 1 == 1 { '1' } else { '0' })
        })
        .skip(usize::from(padding))
        .collect()
}

/// BIGNUM's bytes: a 3-byte header (its top bit set for a value ≥ 0),
/// then the magnitude big-endian, every bit inverted for a negative value.
fn bignum_text(b: &[u8]) -> String {
    let Some((header, data)) = b.split_at_checked(3) else {
        return String::new();
    };
    let negative = header[0] & 0x80 == 0;
    let mut digits: Vec<u8> = data
        .iter()
        .map(|&x| if negative { !x } else { x })
        .collect();
    // Repeated division by 10 of the big-endian bytes.
    let mut out = Vec::new();
    while digits.iter().any(|&d| d != 0) {
        let mut rem = 0u32;
        for d in &mut digits {
            let cur = (rem << 8) | u32::from(*d);
            *d = u8::try_from(cur / 10).unwrap_or(0);
            rem = cur % 10;
        }
        out.push(char::from(b'0' + u8::try_from(rem).unwrap_or(0)));
    }
    if out.is_empty() {
        out.push('0');
    }
    if negative {
        out.push('-');
    }
    out.iter().rev().collect()
}

struct DuckCancel(Arc<InterruptHandle>);

#[async_trait::async_trait]
impl Cancel for DuckCancel {
    async fn cancel(&self) -> Result<(), DbError> {
        self.0.interrupt();
        Ok(())
    }
}

#[async_trait::async_trait]
impl Session for DuckSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        statement: &rt_core::Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let (sql, params) = crate::session::sql_of(statement, &self.server)?;
        let (reply, replies) = async_channel::bounded(1);
        self.requests
            .send(Request {
                sql: sql.to_string(),
                params: params.to_vec(),
                out: out.clone(),
                reply,
            })
            .map_err(|_| DbError::ConnectionLost)?;
        replies.recv().await.map_err(|_| DbError::ConnectionLost)?
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(DuckCancel(self.interrupt.clone()))
    }

    /// DuckDB's autocommit flag doesn't follow BEGIN: the service tracks
    /// transactions from the statements.
    fn in_transaction(&self) -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_in_duckdb_form() {
        for (f, t) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e20, "1e+20"),
            (1.5e-7, "1.5e-07"),
            (-0.0, "-0.0"),
            (f64::NAN, "nan"),
            (f64::INFINITY, "inf"),
            (1.2345678901234568e17, "1.2345678901234568e+17"),
        ] {
            assert_eq!(float_text(format!("{f:?}")), t);
        }
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(date_text(19782), "2024-02-29");
        assert_eq!(date_text(-735525), "0045-03-15 (BC)");
        assert_eq!(date_text(0), "1970-01-01");
        assert_eq!(
            time_text(TimeUnit::Microsecond, 3_723_500_000),
            "01:02:03.5"
        );
        assert_eq!(
            timestamp_text(TimeUnit::Microsecond, 1_704_164_645_123_456),
            "2024-01-02 03:04:05.123456"
        );
        assert_eq!(
            timestamp_text(TimeUnit::Nanosecond, 1_704_164_645_123_456_789),
            "2024-01-02 03:04:05.123456789"
        );
        assert_eq!(
            timestamp_text(TimeUnit::Second, 1_704_164_645),
            "2024-01-02 03:04:05"
        );
        assert_eq!(
            interval_text(14, 3, 14_706_500_000),
            "1 year 2 months 3 days 04:05:06.5"
        );
        assert_eq!(interval_text(0, 0, 0), "00:00:00");
        assert_eq!(interval_text(0, -1, 0), "-1 day");
    }

    #[test]
    fn nested_values_quote_as_duckdb_does() {
        let list = Duck::List(vec![
            Duck::Text("a".into()),
            Duck::Text("b c".into()),
            Duck::Text("it's".into()),
            Duck::Text(String::new()),
            Duck::Text("NULL".into()),
            Duck::Null,
        ]);
        assert_eq!(text(&list), r"[a, b c, 'it\'s', '', 'NULL', NULL]");
        let s = Duck::Struct(
            vec![
                (
                    "a".to_string(),
                    Duck::List(vec![Duck::Int(1), Duck::Int(2)]),
                ),
                ("b".to_string(), Duck::Null),
            ]
            .into(),
        );
        assert_eq!(text(&s), "{'a': [1, 2], 'b': NULL}");
        let m = Duck::Map(vec![(Duck::Text("k".into()), Duck::Int(1))].into());
        assert_eq!(text(&m), "{k=1}");
        assert_eq!(blob_text(&[0, 255, b'a']), r"\x00\xFFa");
    }

    #[test]
    fn times_with_zones() {
        let bits = |micros: u64, offset: i64| {
            (micros << 24) | u64::try_from(16 * 3600 - 1 - offset).unwrap()
        };
        assert_eq!(time_tz_text(bits(3_723_000_000, 19_800)), "01:02:03+05:30");
        assert_eq!(time_tz_text(bits(3_723_250_000, -28_800)), "01:02:03.25-08");
        assert_eq!(time_tz_text(bits(0, 0)), "00:00:00+00");
    }

    #[test]
    fn bits_and_bignums() {
        assert_eq!(bit_text(&[5, 253]), "101");
        assert_eq!(bignum_text(&[128, 0, 1, 123]), "123");
    }
}
