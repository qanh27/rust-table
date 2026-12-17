//! MongoDB, through the official driver. Every request is a database
//! command (`find`, `aggregate`, `count`, `listCollections`…) built in
//! rt-nosql and run with `runCommand`: a cursor's documents stream out as
//! rows, a write's count as rows affected, any other reply as one row.
//!
//! Rows: the columns are the documents' top-level fields, `_id` first, then
//! in the order they first appear among the first batch's documents. A
//! field a document lacks is `Value::Missing`. A field first seen after the
//! first batch isn't shown; a notice names it.
//!
//! Cancel: every command carries a `comment` naming this session's running
//! operation; Cancel finds it with `$currentOp` and ends it with `killOp`.
//!
//! Writes: `insert`, `update` and `delete` report the documents they
//! matched as rows affected, and no rows; a write error in the reply is the command's
//! error. Transactions: `startTransaction` (rt-nosql's `write::begin`)
//! starts one in a driver session, and the commands after it run in it
//! until `commitTransaction` or `abortTransaction` ends it.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use mongodb::bson::{Bson as Raw, Document, doc};
use mongodb::options::{ClientOptions, Tls, TlsOptions};
use mongodb::{Client, ClientSession, error::ErrorKind};
use rt_core::document::{field_type, field_value, type_name};
use rt_core::{
    ColumnMeta, ConnectionConfig, DbError, Endpoint, MongoCommand, Product, Secret, ServerInfo,
    Statement, TlsMode, Value, Version,
};

use crate::session::{
    BATCH_ROWS, Cancel, CancelHandle, ExecOutcome, ResultEvent, ResultTx, Sender, Session,
};

/// The `comment` prefix the operations of this app carry.
const COMMENT: &str = "rust-table";

/// Commands whose reply is a cursor of documents.
const CURSOR_COMMANDS: &[&str] = &["find", "aggregate", "listCollections", "listIndexes"];

/// Commands whose reply's `n` is the documents they matched.
const WRITE_COMMANDS: &[&str] = &["insert", "update", "delete"];

pub(crate) async fn connect(
    cfg: &ConnectionConfig,
    secret: Option<&Secret>,
    via: Option<SocketAddr>,
) -> Result<Box<dyn Session>, DbError> {
    let mut cfg = cfg.clone();
    if let Some(local) = via {
        // Through a tunnel: one server, as addressed, whatever the set
        // calls its members.
        cfg.endpoint = Endpoint::Tcp {
            host: local.ip().to_string(),
            port: local.port(),
        };
        cfg.mongo.srv = false;
        let q = &mut cfg.mongo.query;
        if !q.split('&').any(|p| p.starts_with("directConnection=")) {
            if !q.is_empty() {
                q.push('&');
            }
            q.push_str("directConnection=true");
        }
    }
    let url = rt_core::url::mongo_url(&cfg, secret.map(Secret::expose));
    let mut options = ClientOptions::parse(&url)
        .await
        .map_err(|e| from_mongo(&e))?;
    options.app_name = Some(COMMENT.into());
    options.connect_timeout = Some(std::time::Duration::from_secs(10));
    options.server_selection_timeout = Some(std::time::Duration::from_secs(10));
    if let Some(tls) = tls(&cfg) {
        options.tls = Some(tls);
    }
    let client = Client::with_options(options).map_err(|e| from_mongo(&e))?;
    let admin = client.database("admin");
    let build = admin
        .run_command(doc! { "buildInfo": 1 })
        .await
        .map_err(|e| from_mongo(&e))?;
    let version = build
        .get_str("version")
        .ok()
        .and_then(Version::parse_leading)
        .unwrap_or(Version::new(0, 0, 0));
    let running = Arc::new(Mutex::new(None));
    Ok(Box::new(MongoSession {
        server: ServerInfo {
            product: Product::MongoDb,
            version,
        },
        client,
        running,
        next: 0,
        transaction: None,
    }))
}

/// The connection's TLS mode as MongoDB's; `None`: as the URL says
/// (`Prefer`: MongoDB has no "if offered", so the URL's `tls` decides).
fn tls(cfg: &ConnectionConfig) -> Option<Tls> {
    let base = || TlsOptions::builder().ca_file_path(cfg.tls.ca_file.clone());
    Some(match cfg.tls.mode {
        TlsMode::Prefer => return None,
        TlsMode::Disable => Tls::Disabled,
        TlsMode::Require if cfg.tls.ca_file.is_none() => Tls::Enabled(
            base()
                .allow_invalid_certificates(Some(true))
                .cert_key_file_path(cfg.tls.client_cert.clone())
                .build(),
        ),
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => Tls::Enabled(
            base()
                .cert_key_file_path(cfg.tls.client_cert.clone())
                .build(),
        ),
    })
}

/// A driver error as the app's.
fn from_mongo(e: &mongodb::error::Error) -> DbError {
    match e.kind.as_ref() {
        ErrorKind::Authentication { .. } => DbError::Auth,
        ErrorKind::ServerSelection { message, .. } => DbError::Connect(message.clone()),
        ErrorKind::DnsResolve { message, .. } => DbError::Connect(message.clone()),
        ErrorKind::Io(_) | ErrorKind::ConnectionPoolCleared { .. } => DbError::ConnectionLost,
        ErrorKind::Command(c) if c.code == 11601 => DbError::Cancelled,
        ErrorKind::Command(c) if c.code == 13 => DbError::Permission(c.message.clone()),
        ErrorKind::Command(c) => DbError::Other {
            code: Some(c.code_name.clone()),
            message: c.message.clone(),
            position: None,
        },
        _ => DbError::other(e.to_string()),
    }
}

struct MongoSession {
    server: ServerInfo,
    client: Client,
    /// The running command's comment, for Cancel.
    running: Arc<Mutex<Option<String>>>,
    next: u64,
    /// The driver session of an open transaction.
    transaction: Option<ClientSession>,
}

/// Ends the operation whose comment is the running one's.
struct KillOp {
    client: Client,
    running: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Cancel for KillOp {
    async fn cancel(&self) -> Result<(), DbError> {
        let comment = self.running.lock().ok().and_then(|r| r.clone());
        let Some(comment) = comment else {
            return Ok(());
        };
        let admin = self.client.database("admin");
        let mut ops = admin
            .aggregate(vec![
                doc! { "$currentOp": { "allUsers": false } },
                doc! { "$match": { "command.comment": &comment } },
            ])
            .await
            .map_err(|e| from_mongo(&e))?;
        while ops.advance().await.map_err(|e| from_mongo(&e))? {
            let op: Document = ops.deserialize_current().map_err(|e| from_mongo(&e))?;
            if let Some(id) = op.get("opid") {
                admin
                    .run_command(doc! { "killOp": 1, "op": id.clone() })
                    .await
                    .map_err(|e| from_mongo(&e))?;
            }
        }
        Ok(())
    }
}

/// Columns for `docs`: `_id` first, then each field as it first appears.
fn columns(docs: &[Document]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if docs.iter().any(|d| d.contains_key("_id")) {
        names.push("_id".into());
    }
    for d in docs {
        for k in d.keys() {
            if !names.iter().any(|n| n == k) {
                names.push(k.clone());
            }
        }
    }
    names
}

fn metas(names: &[String], docs: &[Document]) -> Vec<ColumnMeta> {
    names
        .iter()
        .map(|n| ColumnMeta {
            name: n.clone(),
            ty: field_type(docs.iter().filter_map(|d| d.get(n)).map(type_name)),
            origin: None,
            nullable: None,
        })
        .collect()
}

fn row(names: &[String], d: &Document) -> Vec<Value> {
    names.iter().map(|n| field_value(d.get(n))).collect()
}

impl MongoSession {
    async fn run(&mut self, c: &MongoCommand, out: &ResultTx) -> Result<ExecOutcome, DbError> {
        self.next += 1;
        let comment = format!("{COMMENT} {:p}-{}", self, self.next);
        let mut command = c.command.clone();
        if !command.contains_key("comment") {
            command.insert("comment", Raw::String(comment.clone()));
        }
        if let Ok(mut r) = self.running.lock() {
            *r = Some(comment);
        }
        let result = self.run_marked(c, command, out).await;
        if let Ok(mut r) = self.running.lock() {
            *r = None;
        }
        result
    }

    async fn run_marked(
        &mut self,
        c: &MongoCommand,
        command: Document,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let db = self.client.database(&c.database);
        let mut send = Sender::new(out);
        if !CURSOR_COMMANDS.contains(&c.name()) {
            let reply = self.reply(c.name(), &db, command).await?;
            // A write reports what it matched, as a SQL write does: its
            // reply (`n`, `opTime`, `$clusterTime`…) is no result.
            if WRITE_COMMANDS.contains(&c.name()) {
                if send.done(matched(&reply)).await.is_err() {
                    return Ok(ExecOutcome::Abandoned);
                }
                return Ok(ExecOutcome::Completed);
            }
            let docs = [reply];
            let names = columns(&docs);
            if send.columns(metas(&names, &docs)).await.is_err()
                || send.row(row(&names, &docs[0])).await.is_err()
                || send.done(None).await.is_err()
            {
                return Ok(ExecOutcome::Abandoned);
            }
            return Ok(ExecOutcome::Completed);
        }
        if self.transaction.is_some() {
            return Err(DbError::other(
                "documents aren't read inside a revision's transaction",
            ));
        }
        let mut cursor = db
            .run_cursor_command(command)
            .await
            .map_err(|e| from_mongo(&e))?;
        let mut first = Vec::new();
        let mut more = true;
        while first.len() < BATCH_ROWS {
            more = cursor.advance().await.map_err(|e| from_mongo(&e))?;
            if !more {
                break;
            }
            first.push(cursor.deserialize_current().map_err(|e| from_mongo(&e))?);
        }
        let names = columns(&first);
        if send.columns(metas(&names, &first)).await.is_err() {
            return Ok(ExecOutcome::Abandoned);
        }
        for d in &first {
            if send.row(row(&names, d)).await.is_err() {
                return Ok(ExecOutcome::Abandoned);
            }
        }
        let mut unseen: Vec<String> = Vec::new();
        while more && cursor.advance().await.map_err(|e| from_mongo(&e))? {
            let d: Document = cursor.deserialize_current().map_err(|e| from_mongo(&e))?;
            for k in d.keys() {
                if !names.contains(k) && !unseen.contains(k) {
                    unseen.push(k.clone());
                }
            }
            if send.row(row(&names, &d)).await.is_err() {
                return Ok(ExecOutcome::Abandoned);
            }
        }
        if !unseen.is_empty() {
            let note = format!(
                "Not shown: fields first seen after the first {} documents ({}).",
                rt_core::thousands(BATCH_ROWS as u64),
                unseen.join(", ")
            );
            if out.send(ResultEvent::Notice(note)).await.is_err() {
                return Ok(ExecOutcome::Abandoned);
            }
        }
        if send.done(None).await.is_err() {
            return Ok(ExecOutcome::Abandoned);
        }
        Ok(ExecOutcome::Completed)
    }
}

impl MongoSession {
    /// A command that isn't a cursor's: run in the open transaction, if
    /// any, or starting or ending one. A write error in the reply is the
    /// command's error.
    async fn reply(
        &mut self,
        name: &str,
        db: &mongodb::Database,
        command: Document,
    ) -> Result<Document, DbError> {
        let e = |e: mongodb::error::Error| from_mongo(&e);
        let reply = match (name, self.transaction.take()) {
            ("startTransaction", None) => {
                let mut s = self.client.start_session().await.map_err(e)?;
                s.start_transaction().await.map_err(e)?;
                self.transaction = Some(s);
                doc! { "ok": 1 }
            }
            ("startTransaction", Some(s)) => {
                self.transaction = Some(s);
                return Err(DbError::other("a transaction is already open"));
            }
            ("commitTransaction", Some(mut s)) => {
                s.commit_transaction().await.map_err(e)?;
                doc! { "ok": 1 }
            }
            ("abortTransaction", Some(mut s)) => {
                s.abort_transaction().await.map_err(e)?;
                doc! { "ok": 1 }
            }
            ("commitTransaction" | "abortTransaction", None) => {
                return Err(DbError::other("no transaction is open"));
            }
            (_, Some(mut s)) => {
                let r = db.run_command(command).session(&mut s).await;
                self.transaction = Some(s);
                r.map_err(e)?
            }
            (_, None) => db.run_command(command).await.map_err(e)?,
        };
        write_error(&reply).map_or(Ok(reply), Err)
    }
}

/// The documents a write matched: its reply's `n`.
fn matched(reply: &Document) -> Option<u64> {
    match reply.get("n")? {
        Raw::Int32(n) => u64::try_from(*n).ok(),
        Raw::Int64(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// The first write error a reply holds, as the app's: a duplicate key,
/// a document the validator refuses…
fn write_error(reply: &Document) -> Option<DbError> {
    let first = reply
        .get_array("writeErrors")
        .ok()
        .and_then(|a| a.first())
        .and_then(Raw::as_document)
        .or_else(|| reply.get_document("writeConcernError").ok())?;
    let code = first.get_i32("code").unwrap_or_default();
    let message = first
        .get_str("errmsg")
        .unwrap_or("write failed")
        .to_string();
    if code == 13 {
        return Some(DbError::Permission(message));
    }
    let name = match first.get_str("codeName") {
        Ok(n) => n.to_string(),
        Err(_) if code == 11000 => "DuplicateKey".into(),
        Err(_) => code.to_string(),
    };
    Some(DbError::Other {
        code: Some(name),
        message,
        position: None,
    })
}

#[async_trait::async_trait]
impl Session for MongoSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        statement: &Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        match statement {
            Statement::Mongo(c) => self.run(c, out).await,
            Statement::Sql { .. } => Err(DbError::other("MongoDB doesn't run SQL")),
        }
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(KillOp {
            client: self.client.clone(),
            running: self.running.clone(),
        })
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.transaction.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_put_id_first_then_as_seen() {
        let docs = [
            doc! { "name": "a", "_id": 1 },
            doc! { "_id": 2, "qty": 3, "name": "b" },
        ];
        let names = columns(&docs);
        assert_eq!(names, ["_id", "name", "qty"]);
        assert_eq!(
            row(&names, &docs[0]),
            [Value::bson(Raw::Int32(1)), Value::text("a"), Value::Missing]
        );
        let m = metas(&names, &docs);
        assert_eq!(m[2].ty.engine_name, "int");
    }

    #[test]
    fn writes_report_matches_and_errors() {
        assert_eq!(matched(&doc! { "n": 1, "ok": 1 }), Some(1));
        assert_eq!(matched(&doc! { "ok": 1 }), None);
        assert!(write_error(&doc! { "n": 0, "ok": 1 }).is_none());
        let dup = doc! { "n": 0, "writeErrors": [{ "index": 0, "code": 11000, "errmsg": "E11000 duplicate key" }] };
        assert_eq!(
            write_error(&dup),
            Some(DbError::Other {
                code: Some("DuplicateKey".into()),
                message: "E11000 duplicate key".into(),
                position: None,
            })
        );
    }
}
