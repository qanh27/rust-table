//! The query tab's language: the calls of the MongoDB shell that read and
//! change data, parsed here into database commands. No JavaScript runs;
//! anything else is an error that says what is supported.
//!
//! ```text
//! db.orders.find({ status: "paid" }, { total: 1 }).sort({ _id: -1 }).limit(20)
//! db.getCollection("orders").aggregate([{ $match: { total: { $gt: 100 } } }])
//! db.orders.updateOne({ _id: ObjectId("65a1…") }, { $set: { status: "sent" } })
//! db.runCommand({ collStats: "orders" })
//! ```
//!
//! Values are the shell's: relaxed JSON (unquoted keys, single quotes,
//! trailing commas), `ObjectId("…")`, `ISODate("…")`, `new Date("…")`,
//! `NumberLong(…)`, `NumberInt(…)`, `NumberDecimal("…")`, `UUID("…")`,
//! `/regex/flags`. Whole numbers are ints (longs past 32 bits), others
//! doubles, as mongosh stores them.

use std::ops::Range;

use bson::{Bson, Document, doc};
use rt_core::{DbError, MongoCommand};
use rt_sql::classify::StatementKind;
use rt_sql::complete::{Completion, SchemaIndex, Suggestion, SuggestionKind};

/// A statement of the tab as the command it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub command: MongoCommand,
    /// For the safety gate: a read, a write, a schema change (indexes,
    /// collections), or `Unknown` (an admin command).
    pub kind: StatementKind,
    /// It drops a collection, a database or indexes, or is an admin
    /// command: asked about in every safe mode but Read only.
    pub destroys: bool,
}

/// What the tab runs, for its error.
pub const SUPPORTED: &str = "Supported: db.<collection>.find, findOne, aggregate, \
     countDocuments, estimatedDocumentCount, distinct, insertOne, insertMany, updateOne, \
     updateMany, replaceOne, deleteOne, deleteMany, createIndex, dropIndex, drop, getIndexes; \
     db.runCommand, db.getCollectionNames, db.dropDatabase";

/// Commands a `runCommand` may name that only read.
const READS: &[&str] = &[
    "find",
    "aggregate",
    "count",
    "distinct",
    "listCollections",
    "listIndexes",
    "listDatabases",
    "collStats",
    "dbStats",
    "buildInfo",
    "hello",
    "isMaster",
    "ismaster",
    "ping",
    "serverStatus",
    "connectionStatus",
    "hostInfo",
    "explain",
    "getParameter",
    "currentOp",
    "validate",
];

/// Commands never sent from the tab.
const REFUSED: &[&str] = &[
    "shutdown",
    "fsync",
    "fsyncUnlock",
    "setFeatureCompatibilityVersion",
];

/// Each statement of `text`: ended by `;`, or by a line break where the
/// next line doesn't go on with `.` (a chained `.sort(…)`). Comments and
/// blank text between statements belong to none.
pub fn split(text: &str) -> Vec<Range<usize>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0i32;
    let mut i = 0;
    let end = |out: &mut Vec<Range<usize>>, start: &mut Option<usize>, upto: usize| {
        if let Some(s) = start.take() {
            let piece = text[s..upto].trim_end();
            if !piece.is_empty() {
                out.push(s..s + piece.len());
            }
        }
    };
    while i < b.len() {
        let c = b[i];
        match c {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = text[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
                continue;
            }
            b'"' | b'\'' => {
                start.get_or_insert(i);
                i = skip_string(b, i);
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b';' if depth <= 0 => {
                end(&mut out, &mut start, i);
                depth = 0;
                i += 1;
                continue;
            }
            b'\n' if depth <= 0 && start.is_some() => {
                let next = text[i..].trim_start();
                if !next.starts_with('.') {
                    end(&mut out, &mut start, i);
                    depth = 0;
                }
            }
            _ => {}
        }
        if !c.is_ascii_whitespace() {
            start.get_or_insert(i);
        }
        i += 1;
    }
    end(&mut out, &mut start, b.len());
    out
}

/// The statement holding byte `at`, else the one before it, else the
/// first after it.
pub fn statement_at(text: &str, at: usize) -> Option<Range<usize>> {
    let all = split(text);
    all.iter()
        .find(|r| r.start <= at && at <= r.end)
        .or_else(|| all.iter().rev().find(|r| r.end <= at))
        .or_else(|| all.first())
        .cloned()
}

/// Past the string starting at `i` (its quote).
fn skip_string(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() && b[j] != q {
        if b[j] == b'\\' {
            j += 1;
        }
        j += 1;
    }
    j + 1
}

/// One statement as the command it runs on `database`.
pub fn parse(statement: &str, database: &str) -> Result<Call, DbError> {
    let mut p = Parser {
        s: statement,
        at: 0,
    };
    let call = p.statement(database)?;
    p.space();
    if p.eat(';') {
        p.space();
    }
    if p.at < p.s.len() {
        return Err(p.error("expected the end of the statement"));
    }
    if REFUSED.contains(&call.command.name()) {
        return Err(DbError::other(format!(
            "rust-table doesn't send {}",
            call.command.name()
        )));
    }
    Ok(call)
}

/// `call` behind `explain`: its plan, with the run's statistics when
/// `run` (the query runs; a write's changes don't happen).
pub fn explain(call: &Call, run: bool) -> Call {
    let mut inner = call.command.command.clone();
    inner.remove("cursor");
    let verbosity = if run {
        "executionStats"
    } else {
        "queryPlanner"
    };
    Call {
        command: MongoCommand {
            database: call.command.database.clone(),
            command: doc! { "explain": inner, "verbosity": verbosity },
        },
        kind: StatementKind::Read,
        destroys: false,
    }
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
}

/// A method's call: its name and arguments.
struct Method {
    name: String,
    args: Vec<Bson>,
}

impl<'a> Parser<'a> {
    fn error(&self, what: &str) -> DbError {
        let line = self.s[..self.at].matches('\n').count() + 1;
        let column = self.s[..self.at]
            .rsplit('\n')
            .next()
            .map_or(0, |l| l.chars().count())
            + 1;
        DbError::other(format!("{what} at line {line}, column {column}"))
    }

    fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Skips white space and comments.
    fn space(&mut self) {
        loop {
            let r = self.rest();
            let t = r.trim_start();
            self.at += r.len() - t.len();
            if t.starts_with("//") {
                self.at += t.find('\n').unwrap_or(t.len());
            } else if t.starts_with("/*") {
                self.at += t.find("*/").map_or(t.len(), |e| e + 2);
            } else {
                return;
            }
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.space();
        if self.peek() == Some(c) {
            self.at += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), DbError> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {c}")))
        }
    }

    fn ident(&mut self) -> Option<&'a str> {
        self.space();
        let r = self.rest();
        let len = r
            .char_indices()
            .find(|&(i, c)| {
                !(c == '_' || c == '$' || c.is_alphanumeric()) || (i == 0 && c.is_ascii_digit())
            })
            .map_or(r.len(), |(i, _)| i);
        if len == 0 {
            return None;
        }
        self.at += len;
        Some(&r[..len])
    }

    /// `db.x.m(…).m(…)`, `db.getCollection("x").m(…)`, `db["x"].m(…)`,
    /// `db.m(…)`.
    fn statement(&mut self, database: &str) -> Result<Call, DbError> {
        if self.ident() != Some("db") {
            return Err(DbError::other(format!(
                "a statement starts with db. — {SUPPORTED}"
            )));
        }
        let collection = if self.eat('[') {
            let name = self.string()?;
            self.expect(']')?;
            Some(name)
        } else {
            self.expect('.')?;
            let name = self.ident().ok_or_else(|| self.error("expected a name"))?;
            if self.peek_after_space() == Some('(') {
                if name == "getCollection" {
                    let m = self.args()?;
                    match m.as_slice() {
                        [Bson::String(n)] => Some(n.clone()),
                        _ => return Err(self.error("getCollection takes a name")),
                    }
                } else {
                    let args = self.args()?;
                    return self.database_call(database, name, args);
                }
            } else {
                Some(name.to_string())
            }
        };
        let Some(collection) = collection else {
            return Err(self.error("expected a collection"));
        };
        let mut methods = Vec::new();
        while self.eat('.') {
            let name = self
                .ident()
                .ok_or_else(|| self.error("expected a method"))?
                .to_string();
            let args = self.args()?;
            methods.push(Method { name, args });
        }
        collection_call(database, &collection, methods).map_err(|e| match e {
            DbError::Other { message, .. } => DbError::other(message),
            e => e,
        })
    }

    fn peek_after_space(&mut self) -> Option<char> {
        self.space();
        self.peek()
    }

    /// `(a, b, …)`.
    fn args(&mut self) -> Result<Vec<Bson>, DbError> {
        self.expect('(')?;
        let mut args = Vec::new();
        loop {
            if self.eat(')') {
                return Ok(args);
            }
            args.push(self.value()?);
            if !self.eat(',') {
                self.expect(')')?;
                return Ok(args);
            }
        }
    }

    fn database_call(
        &mut self,
        database: &str,
        name: &str,
        args: Vec<Bson>,
    ) -> Result<Call, DbError> {
        let on = |db: &str, command: Document, kind, destroys| Call {
            command: MongoCommand {
                database: db.to_string(),
                command,
            },
            kind,
            destroys,
        };
        match (name, args.as_slice()) {
            ("runCommand" | "adminCommand", [Bson::Document(d)]) => {
                let db = if name == "adminCommand" {
                    "admin"
                } else {
                    database
                };
                let (kind, destroys) = command_kind(d);
                Ok(on(db, d.clone(), kind, destroys))
            }
            ("getCollectionNames", []) => Ok(on(
                database,
                doc! { "listCollections": 1, "nameOnly": true },
                StatementKind::Read,
                false,
            )),
            ("dropDatabase", []) => Ok(on(
                database,
                doc! { "dropDatabase": 1 },
                StatementKind::Ddl,
                true,
            )),
            ("stats", []) => Ok(on(
                database,
                doc! { "dbStats": 1 },
                StatementKind::Read,
                false,
            )),
            _ => Err(DbError::other(format!(
                "db.{name}(…) isn't supported. {SUPPORTED}"
            ))),
        }
    }

    fn string(&mut self) -> Result<String, DbError> {
        self.space();
        let q = match self.peek() {
            Some(q @ ('"' | '\'')) => q,
            _ => return Err(self.error("expected a string")),
        };
        self.at += 1;
        let mut out = String::new();
        let mut chars = self.rest().char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                c if c == q => {
                    self.at += i + 1;
                    return Ok(out);
                }
                '\\' => match chars.next() {
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, 'u')) => {
                        let hex: String = (0..4)
                            .filter_map(|_| chars.next().map(|(_, c)| c))
                            .collect();
                        let ch = u32::from_str_radix(&hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or_else(|| self.error("a bad \\u escape"))?;
                        out.push(ch);
                    }
                    Some((_, c)) => out.push(c),
                    None => break,
                },
                c => out.push(c),
            }
        }
        Err(self.error("a string isn't closed"))
    }

    fn value(&mut self) -> Result<Bson, DbError> {
        self.space();
        match self.peek() {
            Some('{') => self.object().map(Bson::Document),
            Some('[') => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    if self.eat(']') {
                        return Ok(Bson::Array(items));
                    }
                    items.push(self.value()?);
                    if !self.eat(',') {
                        self.expect(']')?;
                        return Ok(Bson::Array(items));
                    }
                }
            }
            Some('"' | '\'') => self.string().map(Bson::String),
            Some('/') => self.regex(),
            Some(c) if c == '-' || c == '+' || c == '.' || c.is_ascii_digit() => self.number(),
            Some(_) => self.word(),
            None => Err(self.error("expected a value")),
        }
    }

    fn object(&mut self) -> Result<Document, DbError> {
        self.expect('{')?;
        let mut d = Document::new();
        loop {
            if self.eat('}') {
                return Ok(d);
            }
            self.space();
            let key = match self.peek() {
                Some('"' | '\'') => self.string()?,
                _ => self
                    .ident()
                    .ok_or_else(|| self.error("expected a key"))?
                    .to_string(),
            };
            self.expect(':')?;
            let v = self.value()?;
            d.insert(key, v);
            if !self.eat(',') {
                self.expect('}')?;
                return Ok(d);
            }
        }
    }

    fn number(&mut self) -> Result<Bson, DbError> {
        let r = self.rest();
        let len = r
            .char_indices()
            .find(|&(i, c)| {
                !(c.is_ascii_alphanumeric()
                    || c == '.'
                    || ((c == '-' || c == '+') && (i == 0 || r[..i].ends_with(['e', 'E']))))
            })
            .map_or(r.len(), |(i, _)| i);
        let t = &r[..len];
        let v = number(t).ok_or_else(|| self.error(&format!("{t} isn't a number")))?;
        self.at += len;
        Ok(v)
    }

    fn regex(&mut self) -> Result<Bson, DbError> {
        self.at += 1;
        let r = self.rest();
        let mut escaped = false;
        let end = r
            .char_indices()
            .find(|&(_, c)| {
                let stop = c == '/' && !escaped;
                escaped = c == '\\' && !escaped;
                stop
            })
            .map(|(i, _)| i)
            .ok_or_else(|| self.error("a regular expression isn't closed"))?;
        let pattern = r[..end].to_string();
        self.at += end + 1;
        let options = self
            .rest()
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect::<String>();
        self.at += options.len();
        let mut options: Vec<char> = options.chars().collect();
        options.sort_unstable();
        Ok(Bson::RegularExpression(bson::Regex {
            pattern,
            options: options.into_iter().collect(),
        }))
    }

    /// `true`, `null`, `ObjectId("…")`, `new Date("…")`…
    fn word(&mut self) -> Result<Bson, DbError> {
        let mut name = self.ident().ok_or_else(|| self.error("expected a value"))?;
        if name == "new" {
            name = self.ident().ok_or_else(|| self.error("expected a type"))?;
        }
        match name {
            "true" => return Ok(Bson::Boolean(true)),
            "false" => return Ok(Bson::Boolean(false)),
            "null" => return Ok(Bson::Null),
            "undefined" => return Ok(Bson::Undefined),
            "Infinity" => return Ok(Bson::Double(f64::INFINITY)),
            "NaN" => return Ok(Bson::Double(f64::NAN)),
            "MinKey" | "MaxKey" if self.peek_after_space() != Some('(') => {
                return Ok(if name == "MinKey" {
                    Bson::MinKey
                } else {
                    Bson::MaxKey
                });
            }
            _ => {}
        }
        let at = self.at;
        let args = self.args()?;
        let bad = |p: &Self| p.error(&format!("{name}(…) takes a different value"));
        let text = match args.as_slice() {
            [Bson::String(s)] => Some(s.clone()),
            _ => None,
        };
        let whole = |v: &Bson| match v {
            Bson::Int32(n) => Some(i64::from(*n)),
            Bson::Int64(n) => Some(*n),
            Bson::Double(f) if f.fract() == 0.0 => Some(*f as i64),
            Bson::String(s) => s.parse().ok(),
            _ => None,
        };
        let v = match name {
            "ObjectId" => match &text {
                Some(t) => bson::oid::ObjectId::parse_str(t).ok().map(Bson::ObjectId),
                None if args.is_empty() => Some(Bson::ObjectId(bson::oid::ObjectId::new())),
                None => None,
            },
            "ISODate" | "Date" => match (&text, args.as_slice()) {
                (Some(t), _) => date(t).map(Bson::DateTime),
                (None, []) => Some(Bson::DateTime(bson::DateTime::now())),
                (None, [n]) => whole(n).map(|ms| Bson::DateTime(bson::DateTime::from_millis(ms))),
                _ => None,
            },
            "NumberLong" | "Long" => args.first().and_then(whole).map(Bson::Int64),
            "NumberInt" | "Int32" => args
                .first()
                .and_then(whole)
                .and_then(|n| i32::try_from(n).ok())
                .map(Bson::Int32),
            "NumberDecimal" | "Decimal128" => {
                let t = text.clone().or_else(|| {
                    args.first().map(|a| match a {
                        Bson::Int32(n) => n.to_string(),
                        Bson::Int64(n) => n.to_string(),
                        Bson::Double(f) => f.to_string(),
                        _ => String::new(),
                    })
                });
                t.and_then(|t| t.parse().ok()).map(Bson::Decimal128)
            }
            "UUID" => text.as_deref().and_then(uuid).map(|bytes| {
                Bson::Binary(bson::Binary {
                    subtype: bson::spec::BinarySubtype::Uuid,
                    bytes,
                })
            }),
            "Timestamp" => {
                match args.as_slice() {
                    [t, i] => match (whole(t), whole(i)) {
                        (Some(t), Some(i)) => u32::try_from(t).ok().zip(u32::try_from(i).ok()).map(
                            |(time, increment)| {
                                Bson::Timestamp(bson::Timestamp { time, increment })
                            },
                        ),
                        _ => None,
                    },
                    _ => None,
                }
            }
            "MinKey" => Some(Bson::MinKey),
            "MaxKey" => Some(Bson::MaxKey),
            _ => {
                self.at = at;
                return Err(self.error(&format!("{name} isn't a value the tab reads")));
            }
        };
        v.ok_or_else(|| bad(self))
    }
}

/// A shell number: whole numbers as ints (longs past 32 bits), others as
/// doubles.
fn number(t: &str) -> Option<Bson> {
    let unsigned = t.trim_start_matches(['-', '+']);
    if unsigned == "Infinity" {
        return Some(Bson::Double(if t.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }));
    }
    if !unsigned.contains(['.', 'e', 'E'])
        && let Ok(n) = t.parse::<i64>()
    {
        return Some(i32::try_from(n).map_or(Bson::Int64(n), Bson::Int32));
    }
    t.parse::<f64>().ok().map(Bson::Double)
}

/// RFC 3339, or a day (midnight UTC), or a day and a time (UTC).
fn date(t: &str) -> Option<bson::DateTime> {
    if let Ok(d) = bson::DateTime::parse_rfc3339_str(t) {
        return Some(d);
    }
    let full = match t.len() {
        10 => format!("{t}T00:00:00Z"),
        _ => format!("{}Z", t.replacen(' ', "T", 1)),
    };
    bson::DateTime::parse_rfc3339_str(full).ok()
}

fn uuid(t: &str) -> Option<Vec<u8>> {
    let hex: String = t.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    (0..16)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

/// A `runCommand`'s kind: a read for [`READS`] (an aggregate without
/// `$out` or `$merge`), else an admin command (asked about always).
fn command_kind(d: &Document) -> (StatementKind, bool) {
    let name = d.keys().next().map_or("", String::as_str);
    let writes_out = name == "aggregate"
        && d.get_array("pipeline")
            .is_ok_and(|p| p.iter().any(writes_out));
    if READS.contains(&name) && !writes_out {
        (StatementKind::Read, false)
    } else if matches!(name, "insert" | "update" | "delete" | "findAndModify") || writes_out {
        (StatementKind::Write, false)
    } else {
        (StatementKind::Unknown, true)
    }
}

/// An aggregation stage that writes: `$out` or `$merge`.
fn writes_out(stage: &Bson) -> bool {
    stage
        .as_document()
        .is_some_and(|s| s.contains_key("$out") || s.contains_key("$merge"))
}

fn document(args: &[Bson], at: usize, method: &str) -> Result<Document, DbError> {
    match args.get(at) {
        None => Ok(Document::new()),
        Some(Bson::Document(d)) => Ok(d.clone()),
        Some(_) => Err(DbError::other(format!(
            "{method}'s argument {} must be a document",
            at + 1
        ))),
    }
}

fn required(args: &[Bson], at: usize, method: &str) -> Result<Document, DbError> {
    match args.get(at) {
        Some(Bson::Document(d)) => Ok(d.clone()),
        _ => Err(DbError::other(format!(
            "{method} needs a document as argument {}",
            at + 1
        ))),
    }
}

/// `db.<collection>.<methods…>` as one command.
fn collection_call(
    database: &str,
    collection: &str,
    methods: Vec<Method>,
) -> Result<Call, DbError> {
    let mut methods = methods.into_iter();
    let Some(Method { name, args }) = methods.next() else {
        return Err(DbError::other(format!(
            "db.{collection} needs a method. {SUPPORTED}"
        )));
    };
    let c = collection.to_string();
    use StatementKind::{Ddl, Read, Write};
    let (mut command, kind, destroys) = match name.as_str() {
        "find" | "findOne" => {
            let mut d = doc! { "find": c, "filter": document(&args, 0, &name)? };
            if let Some(Bson::Document(p)) = args.get(1) {
                d.insert("projection", p.clone());
            }
            if name == "findOne" {
                d.insert("limit", 1_i32);
                d.insert("singleBatch", true);
            }
            (d, Read, false)
        }
        "aggregate" => {
            let pipeline = match args.first() {
                Some(Bson::Array(p)) => p.clone(),
                None => Vec::new(),
                Some(_) => return Err(DbError::other("aggregate takes an array of stages")),
            };
            let kind = if pipeline.iter().any(writes_out) {
                Write
            } else {
                Read
            };
            (
                doc! { "aggregate": c, "pipeline": pipeline, "cursor": {} },
                kind,
                false,
            )
        }
        "countDocuments" | "count" => (
            doc! { "count": c, "query": document(&args, 0, &name)? },
            Read,
            false,
        ),
        "estimatedDocumentCount" => (doc! { "count": c }, Read, false),
        "distinct" => match args.first() {
            Some(Bson::String(key)) => (
                doc! { "distinct": c, "key": key.clone(), "query": document(&args, 1, &name)? },
                Read,
                false,
            ),
            _ => return Err(DbError::other("distinct takes a field name first")),
        },
        "getIndexes" => (doc! { "listIndexes": c }, Read, false),
        "stats" => (doc! { "collStats": c }, Read, false),
        "insertOne" => (
            doc! { "insert": c, "documents": [required(&args, 0, &name)?] },
            Write,
            false,
        ),
        "insertMany" => match args.first() {
            Some(Bson::Array(docs)) if docs.iter().all(|d| d.as_document().is_some()) => (
                doc! { "insert": c, "documents": docs.clone() },
                Write,
                false,
            ),
            _ => return Err(DbError::other("insertMany takes an array of documents")),
        },
        "updateOne" | "updateMany" | "replaceOne" => {
            let q = required(&args, 0, &name)?;
            let u = match args.get(1) {
                Some(u @ (Bson::Document(_) | Bson::Array(_))) => u.clone(),
                _ => {
                    return Err(DbError::other(format!(
                        "{name} needs the change as argument 2"
                    )));
                }
            };
            let options = document(&args, 2, &name)?;
            let mut one = doc! { "q": q, "u": u, "multi": name == "updateMany" };
            for k in ["upsert", "arrayFilters", "collation", "hint"] {
                if let Some(v) = options.get(k) {
                    one.insert(k, v.clone());
                }
            }
            (doc! { "update": c, "updates": [one] }, Write, false)
        }
        "deleteOne" | "deleteMany" => {
            let limit = i32::from(name == "deleteOne");
            let q = required(&args, 0, &name)?;
            (
                doc! { "delete": c, "deletes": [{ "q": q, "limit": limit }] },
                Write,
                false,
            )
        }
        "createIndex" => {
            let key = required(&args, 0, &name)?;
            let mut index = document(&args, 1, &name)?;
            if !index.contains_key("name") {
                let n: Vec<String> = key
                    .iter()
                    .map(|(k, v)| format!("{k}_{}", index_part(v)))
                    .collect();
                index.insert("name", n.join("_"));
            }
            let mut spec = doc! { "key": key };
            spec.extend(index);
            (doc! { "createIndexes": c, "indexes": [spec] }, Ddl, false)
        }
        "dropIndex" => match args.first() {
            Some(i @ (Bson::String(_) | Bson::Document(_))) => {
                (doc! { "dropIndexes": c, "index": i.clone() }, Ddl, true)
            }
            _ => return Err(DbError::other("dropIndex takes an index name or key")),
        },
        "drop" => (doc! { "drop": c }, Ddl, true),
        other => {
            return Err(DbError::other(format!(
                "{other}(…) isn't supported. {SUPPORTED}"
            )));
        }
    };
    // Chained: find's cursor methods, and `explain` last.
    let mut explained = None;
    for Method { name: m, args } in methods {
        if explained.is_some() {
            return Err(DbError::other("explain(…) comes last"));
        }
        let first = args.first().cloned();
        match (command.keys().next().map(String::as_str), m.as_str(), first) {
            (_, "explain", None) => explained = Some(false),
            (_, "explain", Some(Bson::String(v))) => {
                explained = Some(match v.as_str() {
                    "queryPlanner" => false,
                    "executionStats" | "allPlansExecution" => true,
                    _ => return Err(DbError::other(format!("explain doesn't take {v}"))),
                });
            }
            (_, "explain", Some(Bson::Boolean(run))) => explained = Some(run),
            (Some("find"), "sort", Some(Bson::Document(s))) => {
                command.insert("sort", s);
            }
            (Some("find"), "projection", Some(Bson::Document(p))) => {
                command.insert("projection", p);
            }
            (
                Some("find"),
                "limit" | "skip" | "batchSize",
                Some(n @ (Bson::Int32(_) | Bson::Int64(_))),
            ) => {
                command.insert(m, n);
            }
            (Some("find"), "hint", Some(h)) => {
                command.insert("hint", h);
            }
            (_, "toArray" | "pretty", None) => {}
            (_, m, _) => {
                return Err(DbError::other(format!("{m}(…) can't follow {name} here")));
            }
        }
    }
    let call = Call {
        command: MongoCommand {
            database: database.to_string(),
            command,
        },
        kind,
        destroys,
    };
    Ok(match explained {
        Some(run) => explain(&call, run),
        None => call,
    })
}

/// An index key's part in its default name: `1`, `-1`, `text`.
fn index_part(v: &Bson) -> String {
    match v {
        Bson::String(s) => s.clone(),
        Bson::Int32(n) => n.to_string(),
        Bson::Int64(n) => n.to_string(),
        Bson::Double(f) => f.to_string(),
        v => v.to_string(),
    }
}

/// Methods of `db`, for completion.
const DB_METHODS: &[&str] = &[
    "getCollection",
    "runCommand",
    "adminCommand",
    "getCollectionNames",
    "dropDatabase",
    "stats",
];

/// Methods of a collection, for completion.
const COLLECTION_METHODS: &[&str] = &[
    "find",
    "findOne",
    "aggregate",
    "countDocuments",
    "estimatedDocumentCount",
    "distinct",
    "insertOne",
    "insertMany",
    "updateOne",
    "updateMany",
    "replaceOne",
    "deleteOne",
    "deleteMany",
    "createIndex",
    "dropIndex",
    "getIndexes",
    "drop",
    "stats",
];

/// What may follow `find(…)`, for completion.
const CURSOR_METHODS: &[&str] = &["sort", "limit", "skip", "projection", "hint", "explain"];

/// Query and update operators and aggregation stages, for completion.
const OPERATORS: &[&str] = &[
    "$eq",
    "$ne",
    "$gt",
    "$gte",
    "$lt",
    "$lte",
    "$in",
    "$nin",
    "$and",
    "$or",
    "$nor",
    "$not",
    "$exists",
    "$type",
    "$regex",
    "$elemMatch",
    "$size",
    "$all",
    "$expr",
    "$set",
    "$unset",
    "$inc",
    "$push",
    "$pull",
    "$addToSet",
    "$rename",
    "$match",
    "$group",
    "$project",
    "$sort",
    "$limit",
    "$skip",
    "$unwind",
    "$lookup",
    "$count",
    "$addFields",
    "$facet",
    "$sum",
    "$avg",
    "$min",
    "$max",
    "$first",
    "$last",
];

/// What fits at byte `cursor` of `text`: after `db.` the collections and
/// `db`'s methods, after `db.<collection>.` its methods, after `find(…).`
/// the cursor's, a word starting `$` the operators, and inside a
/// collection's call its sampled fields (`missing` names it until they're
/// read).
pub fn complete(text: &str, cursor: usize, index: &SchemaIndex) -> Completion {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let before = &text[..cursor];
    let start = before
        .rfind(|c: char| !(c == '_' || c == '$' || c.is_alphanumeric()))
        .map_or(0, |i| {
            i + before[i..].chars().next().map_or(1, char::len_utf8)
        });
    let word = &before[start..];
    let mut out = Completion {
        replace: start..cursor,
        ..Completion::default()
    };
    let item = |kind, label: &str, detail: Option<&str>| Suggestion {
        kind,
        label: label.to_string(),
        insert: label.to_string(),
        detail: detail.map(str::to_string),
    };
    let lead = before[..start].trim_end();
    let fits = |label: &str| {
        let (l, w) = (label.to_lowercase(), word.to_lowercase());
        l.starts_with(&w) && l != w
    };
    if word.starts_with('$') {
        out.items = OPERATORS
            .iter()
            .filter(|o| fits(o))
            .map(|o| item(SuggestionKind::Keyword, o, None))
            .collect();
        return out;
    }
    if let Some(dot) = lead.strip_suffix('.') {
        let dot = dot.trim_end();
        if dot.ends_with("db")
            && !dot[..dot.len() - 2]
                .ends_with(|c: char| c == '_' || c == '.' || c.is_alphanumeric())
        {
            out.items = index
                .tables
                .iter()
                .filter(|t| fits(&t.name))
                .map(|t| {
                    let kind = if t.view {
                        SuggestionKind::View
                    } else {
                        SuggestionKind::Table
                    };
                    let mut s = item(kind, &t.name, None);
                    if !is_name(&t.name) {
                        s.insert = format!("getCollection({:?})", t.name);
                    }
                    s
                })
                .chain(
                    DB_METHODS
                        .iter()
                        .filter(|m| fits(m))
                        .map(|m| item(SuggestionKind::Function, m, None)),
                )
                .collect();
        } else if dot.ends_with(')') {
            out.items = CURSOR_METHODS
                .iter()
                .filter(|m| fits(m))
                .map(|m| item(SuggestionKind::Function, m, None))
                .collect();
        } else if collection_before(before).is_some() {
            out.items = COLLECTION_METHODS
                .iter()
                .filter(|m| fits(m))
                .map(|m| item(SuggestionKind::Function, m, None))
                .collect();
        }
        return out;
    }
    // Inside a call on a collection: its fields.
    let open = before.matches(['(', '[', '{']).count() > before.matches([')', ']', '}']).count();
    if let Some(name) = collection_before(before).filter(|_| open && !word.is_empty())
        && let Some(t) = index.tables.iter().find(|t| t.name == name)
    {
        match &t.columns {
            Some(fields) => {
                out.items = fields
                    .iter()
                    .filter(|f| fits(f))
                    .map(|f| item(SuggestionKind::Column, f, Some(&name)))
                    .collect();
            }
            None => out.missing.push(rt_core::TableRef {
                database: None,
                schema: None,
                name,
            }),
        }
    }
    out
}

/// A name the shell takes after `db.`.
pub(crate) fn is_name(n: &str) -> bool {
    n.chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_alphabetic())
        && n.chars()
            .all(|c| c == '_' || c == '$' || c.is_alphanumeric())
}

/// The collection of the last `db.<name>.` or `db.getCollection("name").`
/// in `before`, within its statement.
fn collection_before(before: &str) -> Option<String> {
    let from = split(before).last().map_or(0, |r| r.start);
    let stmt = &before[from..];
    let at = stmt.rfind("db.").or_else(|| stmt.rfind("db["))?;
    let mut p = Parser {
        s: &stmt[at..],
        at: 0,
    };
    p.ident();
    if p.eat('[') {
        return p.string().ok();
    }
    p.eat('.');
    let name = p.ident()?;
    if name == "getCollection" && p.peek_after_space() == Some('(') {
        p.at += 1;
        return p.string().ok();
    }
    p.space();
    (p.peek() == Some('.') && !DB_METHODS.contains(&name)).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str) -> Call {
        parse(s, "shop").unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn finds_with_their_cursor_methods() {
        let c = run(
            r#"db.orders.find({ status: 'paid', total: { $gt: 9.5 } }, { total: 1 }).sort({ _id: -1 }).limit(20)"#,
        );
        assert_eq!(c.command.database, "shop");
        assert_eq!(
            c.command.command,
            doc! {
                "find": "orders",
                "filter": { "status": "paid", "total": { "$gt": 9.5 } },
                "projection": { "total": 1 },
                "sort": { "_id": -1 },
                "limit": 20,
            }
        );
        assert_eq!((c.kind, c.destroys), (StatementKind::Read, false));
        let one = run(
            r#"db.getCollection("my orders").findOne({_id: ObjectId("65a1b2c3d4e5f60718293a4b")})"#,
        );
        assert_eq!(one.command.command.get_str("find"), Ok("my orders"));
        assert_eq!(one.command.command.get_i32("limit"), Ok(1));
        assert!(matches!(
            one.command
                .command
                .get_document("filter")
                .unwrap()
                .get("_id"),
            Some(Bson::ObjectId(_))
        ));
        assert_eq!(
            run("db['x'].find()").command.command.get_str("find"),
            Ok("x")
        );
    }

    #[test]
    fn shell_values() {
        let c = run(
            r#"db.t.insertOne({ a: 1, b: 3000000000, c: -2.5, d: ISODate("2024-05-01T09:30:00Z"),
                e: NumberLong(5), f: NumberDecimal("1.10"), g: /ab+c/ix, h: null, i: [1, 'two',],
                "j.k": true, l: new Date("2024-05-01"), m: UUID("0123456789abcdef0123456789abcdef") })"#,
        );
        let d = c.command.command.get_array("documents").unwrap()[0]
            .as_document()
            .unwrap()
            .clone();
        assert_eq!(d.get("a"), Some(&Bson::Int32(1)));
        assert_eq!(d.get("b"), Some(&Bson::Int64(3_000_000_000)));
        assert_eq!(d.get("c"), Some(&Bson::Double(-2.5)));
        assert!(matches!(d.get("d"), Some(Bson::DateTime(_))));
        assert_eq!(d.get("e"), Some(&Bson::Int64(5)));
        assert!(matches!(d.get("f"), Some(Bson::Decimal128(_))));
        assert_eq!(
            d.get("g"),
            Some(&Bson::RegularExpression(bson::Regex {
                pattern: "ab+c".into(),
                options: "ix".into()
            }))
        );
        assert_eq!(
            d.get("i"),
            Some(&Bson::Array(vec![
                Bson::Int32(1),
                Bson::String("two".into())
            ]))
        );
        assert_eq!(d.get("j.k"), Some(&Bson::Boolean(true)));
        assert_eq!(
            d.get("l"),
            d.get("l").filter(|v| matches!(v, Bson::DateTime(_)))
        );
        assert!(matches!(d.get("m"), Some(Bson::Binary(_))));
        assert_eq!(c.kind, StatementKind::Write);
    }

    #[test]
    fn kinds_for_the_gate() {
        let kind = |s: &str| {
            let c = run(s);
            (c.kind, c.destroys)
        };
        use StatementKind::*;
        assert_eq!(kind("db.t.aggregate([{ $match: {} }])"), (Read, false));
        assert_eq!(
            kind("db.t.aggregate([{ $match: {} }, { $out: 'u' }])"),
            (Write, false)
        );
        assert_eq!(
            kind("db.t.updateMany({}, { $set: { a: 1 } }, { upsert: true })"),
            (Write, false)
        );
        assert_eq!(kind("db.t.deleteOne({ a: 1 })"), (Write, false));
        assert_eq!(kind("db.t.createIndex({ a: 1, b: -1 })"), (Ddl, false));
        assert_eq!(kind("db.t.drop()"), (Ddl, true));
        assert_eq!(kind("db.dropDatabase()"), (Ddl, true));
        assert_eq!(kind("db.runCommand({ collStats: 't' })"), (Read, false));
        assert_eq!(
            kind("db.runCommand({ renameCollection: 'a.b', to: 'a.c' })"),
            (Unknown, true)
        );
        assert_eq!(
            run("db.t.createIndex({ a: 1, b: -1 })")
                .command
                .command
                .get_array("indexes")
                .unwrap()[0]
                .as_document()
                .unwrap()
                .get_str("name"),
            Ok("a_1_b_-1")
        );
        assert_eq!(
            run("db.t.deleteMany({})").command.command,
            doc! { "delete": "t", "deletes": [{ "q": {}, "limit": 0 }] }
        );
        assert_eq!(
            run("db.adminCommand({ ping: 1 })").command.database,
            "admin"
        );
    }

    #[test]
    fn errors_say_what_is_supported() {
        for bad in [
            "show dbs",
            "db.t.mapReduce(function() {})",
            "db.t.find({ a: })",
            "db.t.find({}).forEach(printjson)",
            "db.t.insertOne(1)",
            "db.adminCommand({ shutdown: 1 })",
            "db.t.find() extra",
        ] {
            assert!(parse(bad, "shop").is_err(), "{bad}");
        }
        let e = parse("db.t.find({ a: })", "shop").unwrap_err().to_string();
        assert!(e.contains("line 1, column 16"), "{e}");
    }

    #[test]
    fn statements_split_on_semicolons_and_lines() {
        let text =
            "db.a.find()\n  .sort({ x: 1 })\ndb.b.find({\n  y: ';'\n}); db.c.drop()\n// note\n";
        let parts: Vec<&str> = split(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(
            parts,
            [
                "db.a.find()\n  .sort({ x: 1 })",
                "db.b.find({\n  y: ';'\n})",
                "db.c.drop()"
            ]
        );
        assert_eq!(statement_at(text, 3).map(|r| &text[r]), Some(parts[0]));
        assert_eq!(
            statement_at(text, text.len()).map(|r| &text[r]),
            Some(parts[2])
        );
    }

    #[test]
    fn explain_wraps_the_command() {
        let c = explain(&run("db.t.aggregate([])"), true);
        assert_eq!(c.command.command.get_str("verbosity"), Ok("executionStats"));
        assert!(
            !c.command
                .command
                .get_document("explain")
                .unwrap()
                .contains_key("cursor")
        );
        let chained = run("db.t.find({ a: 1 }).sort({ a: 1 }).explain('executionStats')");
        assert_eq!(chained.kind, StatementKind::Read);
        assert_eq!(
            chained.command.command,
            doc! {
                "explain": { "find": "t", "filter": { "a": 1 }, "sort": { "a": 1 } },
                "verbosity": "executionStats",
            }
        );
        let write = run("db.t.deleteMany({}).explain()");
        assert_eq!((write.kind, write.destroys), (StatementKind::Read, false));
        assert!(parse("db.t.find().explain().limit(1)", "shop").is_err());
    }

    #[test]
    fn completion_by_place() {
        use rt_sql::complete::IndexTable;
        let index = SchemaIndex {
            tables: vec![
                IndexTable {
                    schema: None,
                    name: "orders".into(),
                    view: false,
                    columns: Some(vec!["status".into(), "total".into()]),
                },
                IndexTable {
                    schema: None,
                    name: "my orders".into(),
                    view: false,
                    columns: None,
                },
            ],
            ..SchemaIndex::default()
        };
        let labels = |t: &str| {
            let c = complete(t, t.len(), &index);
            (
                c.items.into_iter().map(|s| s.insert).collect::<Vec<_>>(),
                c.missing.len(),
            )
        };
        assert_eq!(labels("db.or").0, ["orders"]);
        assert!(
            labels("db.")
                .0
                .contains(&"getCollection(\"my orders\")".to_string())
        );
        assert_eq!(labels("db.orders.findO").0, ["findOne"]);
        assert_eq!(labels("db.orders.find({}).li").0, ["limit"]);
        assert_eq!(labels("db.orders.find({ st").0, ["status"]);
        assert_eq!(
            labels("db.orders.find({ total: { $g").0,
            ["$gt", "$gte", "$group"]
        );
        assert_eq!(
            labels("db.getCollection('my orders').find({ a"),
            (vec![], 1)
        );
        assert_eq!(labels("db.orders.find({})\ndb.x").0, Vec::<String>::new());
    }
}
