//! A revision of a collection's documents as commands, as
//! `rt_sql::write::change_set_sql` is for a table: one `delete`, `update`
//! or `insert` per document, in the same order (deletes, then updates,
//! then inserts). A loaded document is named by its `_id`; with "only if
//! unchanged", by its other loaded fields too, so one changed since it was
//! loaded matches nothing and the revision stops.
//!
//! Transactions: on a replica set or a sharded cluster the revision runs
//! in one (`begin`, then `end`); a standalone server has none, so its
//! changes are saved one document at a time. `hello` tells which.

use bson::{Bson, Document, doc, oid::ObjectId};
use rt_core::document::cell_bson;
use rt_core::{ChangeSet, DbError, MongoCommand, TableRef, Value};

use crate::browse::database;

/// One command of a revision.
#[derive(Debug, Clone, PartialEq)]
pub struct DocChange {
    pub command: MongoCommand,
    /// An update or a delete: it must match exactly one document, or the
    /// revision stops.
    pub one: bool,
    /// An insert: the `find` that reads its document back, run once the
    /// revision is saved.
    pub read_back: Option<MongoCommand>,
}

/// The commands that make `changes` to collection `c`. `names` are the
/// grid's fields, in the change set's order; the key is `_id`'s position.
pub fn change_set(
    c: &TableRef,
    names: &[String],
    changes: &ChangeSet,
    only_if_unchanged: bool,
) -> Result<Vec<DocChange>, DbError> {
    let database = database(c)?;
    let key = match changes.key() {
        [k] if names.get(*k).is_some_and(|n| n == "_id") => *k,
        _ => return Err(DbError::other("a document is named by its _id")),
    };
    let name = |i: usize| {
        names
            .get(i)
            .map(String::as_str)
            .ok_or_else(|| DbError::other("a change names a field the grid doesn't have"))
    };
    let named = |row: &[Value]| -> Result<Document, DbError> {
        let id = row
            .get(key)
            .and_then(cell_bson)
            .filter(|_| !matches!(row.get(key), Some(Value::Truncated { .. })))
            .ok_or_else(|| DbError::other("a document without a whole _id can't be named"))?;
        let mut q = doc! { "_id": id };
        if only_if_unchanged {
            for (i, v) in row.iter().enumerate() {
                let n = name(i)?;
                if i == key || !plain(n) {
                    continue;
                }
                match v {
                    Value::Truncated { .. } => {}
                    Value::Missing => {
                        q.insert(n, doc! { "$exists": false });
                    }
                    Value::Null => {
                        q.insert(n, doc! { "$type": "null" });
                    }
                    v => {
                        if let Some(b) = cell_bson(v) {
                            q.insert(n, doc! { "$eq": b });
                        }
                    }
                }
            }
        }
        Ok(q)
    };
    let command = |command: Document| MongoCommand {
        database: database.clone(),
        command,
    };
    let mut out = Vec::new();
    for row in changes.deletes() {
        out.push(DocChange {
            command: command(doc! {
                "delete": c.name.clone(),
                "deletes": [{ "q": named(row)?, "limit": 1_i32 }],
            }),
            one: true,
            read_back: None,
        });
    }
    for edit in changes.updates() {
        if !edit.defaults.is_empty() {
            return Err(DbError::other("a document's field has no DEFAULT"));
        }
        let mut set = Document::new();
        let mut unset = Document::new();
        for (&i, v) in &edit.cells {
            let n = written(name(i)?)?;
            if i == key {
                return Err(DbError::other("a document's _id can't be changed"));
            }
            match v {
                Value::Missing => {
                    unset.insert(n, "");
                }
                v => {
                    set.insert(n, field(v)?);
                }
            }
        }
        let mut u = Document::new();
        if !set.is_empty() {
            u.insert("$set", set);
        }
        if !unset.is_empty() {
            u.insert("$unset", unset);
        }
        out.push(DocChange {
            command: command(doc! {
                "update": c.name.clone(),
                "updates": [{ "q": named(&edit.loaded)?, "u": u }],
            }),
            one: true,
            read_back: None,
        });
    }
    for row in changes.inserts() {
        let mut d = Document::new();
        for (&i, v) in &row.cells {
            if *v == Value::Missing {
                continue;
            }
            d.insert(written(name(i)?)?, field(v)?);
        }
        // Given here when the row has none, so it can be read back.
        let id = match d.get("_id") {
            Some(id) => id.clone(),
            None => {
                let id = Bson::ObjectId(ObjectId::new());
                let mut with = doc! { "_id": id.clone() };
                with.extend(d);
                d = with;
                id
            }
        };
        out.push(DocChange {
            command: command(doc! { "insert": c.name.clone(), "documents": [d] }),
            one: true,
            read_back: Some(command(doc! {
                "find": c.name.clone(),
                "filter": { "_id": id },
                "limit": 1_i32,
            })),
        });
    }
    Ok(out)
}

/// A name a query or `$set` takes as one top-level field: not a path
/// (`a.b`) and not an operator (`$x`).
fn plain(name: &str) -> bool {
    !name.contains('.') && !name.starts_with('$')
}

fn written(name: &str) -> Result<&str, DbError> {
    if plain(name) {
        Ok(name)
    } else {
        Err(DbError::other(format!(
            "field {name} can't be written here: its name holds . or starts with $"
        )))
    }
}

fn field(v: &Value) -> Result<Bson, DbError> {
    if matches!(v, Value::Truncated { .. }) {
        return Err(DbError::other(
            "a value was cut for display: writing it would lose the rest",
        ));
    }
    cell_bson(v).ok_or_else(|| DbError::other("a missing field has no value to write"))
}

/// Every document of the collection `t` deleted (Truncate…).
pub fn delete_all(t: &TableRef) -> Result<MongoCommand, DbError> {
    Ok(MongoCommand {
        database: database(t)?,
        command: doc! { "delete": t.name.clone(), "deletes": [{ "q": {}, "limit": 0_i32 }] },
    })
}

/// The collection or view `t` dropped (Drop…).
pub fn drop(t: &TableRef) -> Result<MongoCommand, DbError> {
    Ok(MongoCommand {
        database: database(t)?,
        command: doc! { "drop": t.name.clone() },
    })
}

/// `documents` into the collection `t`, in order: the server stops at the
/// first it refuses, those before it in.
pub fn insert_many(t: &TableRef, documents: Vec<Document>) -> Result<MongoCommand, DbError> {
    Ok(MongoCommand {
        database: database(t)?,
        command: doc! { "insert": t.name.clone(), "documents": documents, "ordered": true },
    })
}

/// [`insert_many`] as the import's confirmation shows it: its documents
/// left out, `batch` a command.
pub fn insert_many_shown(t: &TableRef, batch: usize) -> Result<String, DbError> {
    let name = rt_core::document::Bson(Bson::String(t.name.clone())).shell();
    Ok(format!(
        "use {}; db.runCommand({{ insert: {name}, documents: [ … up to {batch} documents … ], ordered: true }})",
        database(t)?
    ))
}

/// The server's `hello`: whether it is a replica set or a sharded
/// cluster ([`transactions`]).
pub fn hello() -> MongoCommand {
    MongoCommand {
        database: "admin".into(),
        command: doc! { "hello": 1_i32 },
    }
}

/// Whether a server whose `hello` said `reply` runs transactions: a
/// replica set member or a `mongos`.
pub fn transactions(reply: &Document) -> bool {
    reply.get_str("setName").is_ok() || reply.get_str("msg") == Ok("isdbgrid")
}

/// Starts or ends the session's transaction. `startTransaction` isn't a
/// server command: the session starts one in its driver session and sends
/// the commands after it with that transaction's fields.
pub fn begin() -> MongoCommand {
    MongoCommand {
        database: "admin".into(),
        command: doc! { "startTransaction": 1_i32 },
    }
}

/// `commitTransaction` or `abortTransaction`, for the transaction
/// [`begin`] started.
pub fn end(commit: bool) -> MongoCommand {
    let name = if commit {
        "commitTransaction"
    } else {
        "abortTransaction"
    };
    MongoCommand {
        database: "admin".into(),
        command: doc! { name: 1_i32 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn people() -> TableRef {
        TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "people".into(),
        }
    }

    fn names() -> Vec<String> {
        ["_id", "name", "born", "tags"].map(String::from).to_vec()
    }

    fn row() -> Vec<Value> {
        vec![
            Value::bson(Bson::Int32(2)),
            Value::text("Ada"),
            Value::Missing,
            Value::Null,
        ]
    }

    #[test]
    fn edits_name_the_loaded_document() {
        let mut c = ChangeSet::new(vec![0]);
        c.edit(&row(), 1, Value::text("Grace")).unwrap();
        c.edit(&row(), 3, Value::Missing).unwrap();
        let guarded = change_set(&people(), &names(), &c, true).unwrap();
        assert_eq!(
            guarded[0].command.command,
            doc! {
                "update": "people",
                "updates": [{
                    "q": {
                        "_id": 2,
                        "name": { "$eq": "Ada" },
                        "born": { "$exists": false },
                        "tags": { "$type": "null" },
                    },
                    "u": { "$set": { "name": "Grace" }, "$unset": { "tags": "" } },
                }],
            }
        );
        assert_eq!(guarded[0].command.database, "shop");
        assert!(guarded[0].one);
        let bare = change_set(&people(), &names(), &c, false).unwrap();
        assert_eq!(
            bare[0].command.command.get_array("updates").unwrap()[0]
                .as_document()
                .unwrap()
                .get_document("q")
                .unwrap(),
            &doc! { "_id": 2 }
        );
    }

    #[test]
    fn deletes_then_updates_then_inserts() {
        let mut c = ChangeSet::new(vec![0]);
        let other = vec![
            Value::bson(Bson::Int32(3)),
            Value::text("Bo"),
            Value::Missing,
            Value::Missing,
        ];
        c.edit(&row(), 1, Value::text("Grace")).unwrap();
        c.delete(&other).unwrap();
        let id = c.insert();
        c.edit_new(id, 1, Some(Value::text("New"))).unwrap();
        let out = change_set(&people(), &names(), &c, false).unwrap();
        let kinds: Vec<&str> = out.iter().map(|s| s.command.name()).collect();
        assert_eq!(kinds, ["delete", "update", "insert"]);
        let inserted = &out[2];
        let d = inserted.command.command.get_array("documents").unwrap()[0]
            .as_document()
            .unwrap();
        assert_eq!(d.keys().collect::<Vec<_>>(), ["_id", "name"]);
        let back = inserted.read_back.as_ref().unwrap();
        assert_eq!(
            back.command.get_document("filter").unwrap().get("_id"),
            d.get("_id")
        );
    }

    #[test]
    fn refusals() {
        let mut c = ChangeSet::new(vec![0]);
        c.edit(&row(), 0, Value::bson(Bson::Int32(9))).unwrap();
        assert!(change_set(&people(), &names(), &c, true).is_err());
        let mut c = ChangeSet::new(vec![1]);
        c.edit(&row(), 2, Value::text("x")).unwrap();
        assert!(change_set(&people(), &names(), &c, true).is_err());
        let dotted = ["_id", "a.b"].map(String::from).to_vec();
        let mut c = ChangeSet::new(vec![0]);
        let r = vec![Value::bson(Bson::Int32(1)), Value::text("x")];
        c.edit(&r, 1, Value::text("y")).unwrap();
        assert!(change_set(&people(), &dotted, &c, false).is_err());
        let mut c = ChangeSet::new(vec![0]);
        c.insert_with(BTreeMap::from([(1, Value::text("y"))]));
        assert!(change_set(&people(), &dotted, &c, false).is_err());
    }

    #[test]
    fn transactions_from_hello() {
        assert!(transactions(&doc! { "setName": "rs0" }));
        assert!(transactions(&doc! { "msg": "isdbgrid" }));
        assert!(!transactions(&doc! { "isWritablePrimary": true }));
        assert_eq!(end(false).name(), "abortTransaction");
    }
}
