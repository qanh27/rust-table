//! A MongoDB connection through the service: its catalog (databases,
//! collections and views, a collection's sampled fields), a page with the
//! filter bar and a sort, a count, one field whole, the jobs it doesn't
//! take, and revisions of documents (in a transaction on a replica set,
//! one document at a time on a standalone server). On each configured
//! MongoDB server.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use bson::{Bson, doc, oid::ObjectId};
use common::real::{on_server, on_server_with, query};
use common::{next, until_end};
use rt_core::{CatalogData, CatalogRequest, ChangeSet, Column, ObjectKind, TableRef, Value};
use rt_service::{EventKind, EventRx, Job, JobId, KeyValue, Read, Rows, SessionService};
use rt_sql::browse::SortKey;
use rt_sql::filter::{Filter, Filters, Op};

fn servers() -> Vec<rt_testutil::TestDb> {
    ["7", "8", "8solo"]
        .into_iter()
        .filter_map(rt_testutil::mongo)
        .collect()
}

async fn rows(events: &EventRx, job: JobId) -> Vec<Vec<Value>> {
    let kinds = until_end(events, job).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    kinds
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Rows(r) => Some(r),
            _ => None,
        })
        .flatten()
        .collect()
}

async fn catalog(events: &EventRx, job: JobId) -> CatalogData {
    let kinds = until_end(events, job).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    kinds
        .into_iter()
        .find_map(|k| match k {
            EventKind::Catalog(d) => Some(d),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_collection_is_browsed_as_a_table() {
    for db in servers() {
        let id = ObjectId::new();
        db.insert(
            "people",
            vec![
                doc! { "_id": id, "name": "Ada", "born": 1815, "bio": "x".repeat(rt_core::CUT_OVER + 10) },
                doc! { "_id": 2, "name": "Grace", "born": 1906, "tags": ["navy"] },
                doc! { "_id": 3, "name": "Alan", "born": Bson::Null },
            ],
        )
        .unwrap();
        db.command(doc! {
            "create": "early",
            "viewOn": "people",
            "pipeline": [ { "$match": { "born": { "$lt": 1900 } } } ],
        })
        .unwrap();
        on_server(Some(db), None, async |service, events, c, db| {
            let databases = service.load(c.connection, CatalogRequest::Databases);
            let CatalogData::Databases(names) = catalog(events, databases).await else {
                panic!()
            };
            assert!(names.contains(&db.name), "{names:?}");

            let objects = CatalogRequest::Objects {
                database: db.name.clone(),
            };
            let CatalogData::Objects(objects) =
                catalog(events, service.load(c.connection, objects)).await
            else {
                panic!()
            };
            let listed: Vec<(&str, ObjectKind)> =
                objects.iter().map(|o| (o.name.as_str(), o.kind)).collect();
            assert_eq!(
                listed,
                [("early", ObjectKind::View), ("people", ObjectKind::Table)]
            );

            let people = TableRef {
                database: Some(db.name.clone()),
                schema: None,
                name: "people".into(),
            };
            let request = CatalogRequest::Table(people.clone());
            let CatalogData::Table(schema) =
                catalog(events, service.load(c.connection, request)).await
            else {
                panic!()
            };
            let fields: Vec<(&str, &str, bool)> = schema
                .columns
                .iter()
                .map(|c| (c.name.as_str(), c.ty.engine_name.as_str(), c.nullable))
                .collect();
            assert_eq!(
                fields,
                [
                    ("_id", "mixed", false),
                    ("name", "string", false),
                    ("born", "int", true),
                    ("bio", "string", true),
                    ("tags", "array", true),
                ]
            );
            assert_eq!(schema.primary_key, Some(vec!["_id".to_string()]));

            // Born after 1800, newest first: Grace, then Ada (Alan's is null).
            let ty = |n: &str| schema.column(n).unwrap().ty.clone();
            let filters = Filters {
                any: false,
                items: vec![Filter {
                    column: "born".into(),
                    ty: ty("born"),
                    op: Op::Gt,
                    values: vec!["1800".into()],
                }],
                raw: None,
            };
            let rows_of = Rows {
                table: people.clone(),
                filters: filters.clone(),
                sort: vec![SortKey {
                    column: "born".into(),
                    descending: true,
                }],
                key: vec!["_id".into()],
            };
            let page = Read::Page {
                rows: rows_of,
                limit: 10,
                offset: 0,
            };
            let s = c.metadata;
            let got = rows(events, service.submit(s, Job::Read(page))).await;
            assert_eq!(got.len(), 2);
            assert_eq!(got[0][0], Value::bson(Bson::Int32(2)));
            assert_eq!(got[1][0], Value::bson(Bson::ObjectId(id)));
            // A page cuts long text; the value read gives it whole.
            let bio = got[1]
                .iter()
                .position(|v| matches!(v, Value::Truncated { .. }));
            assert!(bio.is_some(), "{:?}", got[1]);

            let count = Read::Count {
                table: people.clone(),
                filters,
            };
            let got = rows(events, service.submit(s, Job::Read(count))).await;
            assert_eq!(got[0][0].grid_text().as_deref(), Some("2"));

            let value = Read::Value {
                table: people.clone(),
                column: "bio".into(),
                key: vec![KeyValue {
                    column: "_id".into(),
                    ty: ty("_id"),
                    value: Value::bson(Bson::ObjectId(id)),
                }],
            };
            let got = rows(events, service.fetch(c.connection, value)).await;
            assert_eq!(
                got[0][0].as_text().map(str::len),
                Some(rt_core::CUT_OVER + 10)
            );

            // SQL isn't a statement here.
            let kinds = until_end(events, service.submit(s, query("SELECT 1"))).await;
            assert!(
                matches!(kinds.last(), Some(EventKind::Failed(_))),
                "{kinds:?}"
            );
            // The overview's relations: collections keyed by `_id`, views
            // on their source.
            let request = CatalogRequest::Relations {
                database: db.name.clone(),
            };
            let kinds = until_end(events, service.load(c.connection, request)).await;
            let Some(EventKind::Catalog(CatalogData::Relations(r))) =
                kinds.iter().find(|k| matches!(k, EventKind::Catalog(_)))
            else {
                panic!("{kinds:?}")
            };
            assert_eq!(r.tables.len(), 1);
            assert_eq!(r.tables[0].primary_key, Some(vec!["_id".to_string()]));
            assert_eq!(r.views[0].tables[0].name, "people");
        });
    }
}

/// The job's events, saying yes to its `ConfirmRequired`.
async fn confirmed(service: &SessionService, events: &EventRx, job: JobId) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = next(events).await;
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

/// A collection's documents now, by `_id`, through another client.
fn documents(db: &rt_testutil::TestDb, collection: &str) -> Vec<bson::Document> {
    let reply = db
        .command(doc! { "find": collection, "sort": { "_id": 1 } })
        .unwrap();
    reply
        .get_document("cursor")
        .unwrap()
        .get_array("firstBatch")
        .unwrap()
        .iter()
        .map(|d| d.as_document().unwrap().clone())
        .collect()
}

#[test]
fn documents_are_revised() {
    for db in servers() {
        db.insert(
            "people",
            vec![
                doc! { "_id": 1, "name": "Ada", "born": 1815 },
                doc! { "_id": 2, "name": "Grace", "born": 1906 },
                doc! { "_id": 3, "name": "Alan", "born": 1912 },
            ],
        )
        .unwrap();
        on_server(Some(db), None, async |service, events, c, db| {
            let people = TableRef {
                database: Some(db.name.clone()),
                schema: None,
                name: "people".into(),
            };
            let request = CatalogRequest::Table(people.clone());
            let CatalogData::Table(schema) =
                catalog(events, service.load(c.connection, request)).await
            else {
                panic!()
            };
            let names = ["_id", "name", "born"];
            let columns: Vec<Column> = names
                .iter()
                .map(|n| schema.column(n).unwrap().clone())
                .collect();
            let row = |id: i32, name: &str, born: i32| {
                vec![
                    Value::bson(Bson::Int32(id)),
                    Value::text(name),
                    Value::bson(Bson::Int32(born)),
                ]
            };
            let s = c.metadata;
            let commit = |changes: ChangeSet| Job::Commit {
                table: people.clone(),
                columns: columns.clone(),
                changes,
                only_if_unchanged: true,
            };

            // Ada renamed and born a year later, Alan deleted, Bo added.
            let mut changes = ChangeSet::new(vec![0]);
            let ada = row(1, "Ada", 1815);
            changes.edit(&ada, 1, Value::text("Ada L")).unwrap();
            let born = rt_core::document::typed("int", "1816").unwrap();
            changes.edit(&ada, 2, born).unwrap();
            changes.delete(&row(3, "Alan", 1912)).unwrap();
            let bo = changes.insert();
            changes.edit_new(bo, 1, Some(Value::text("Bo"))).unwrap();
            let kinds = confirmed(service, events, service.submit(s, commit(changes))).await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            let Some(EventKind::ConfirmRequired {
                statements, note, ..
            }) = kinds
                .iter()
                .find(|k| matches!(k, EventKind::ConfirmRequired { .. }))
            else {
                panic!("{kinds:?}")
            };
            assert_eq!(statements.len(), 3, "{statements:?}");
            assert!(statements[0].contains("delete"), "{statements:?}");
            let standalone = note.is_some();
            let Some(EventKind::Committed { inserted }) = kinds
                .iter()
                .find(|k| matches!(k, EventKind::Committed { .. }))
            else {
                panic!("{kinds:?}")
            };
            let new = inserted[0].as_ref().unwrap();
            assert_eq!(new[1], Value::text("Bo"));
            assert!(matches!(&new[0], Value::Bson(b) if b.type_name() == "objectId"));
            let now = documents(db, "people");
            assert_eq!(now.len(), 3, "{now:?}");
            assert_eq!(now[0], doc! { "_id": 1, "name": "Ada L", "born": 1816 });
            assert_eq!(now[1].get_str("name"), Ok("Grace"));
            assert_eq!(now[2].get_str("name"), Ok("Bo"));
            let bo_id = now[2].get("_id").unwrap().clone();

            // Bo deleted, then Grace, changed since she was loaded: the
            // revision stops at Grace. A replica set rolls Bo's delete
            // back; a standalone server keeps it.
            db.command(doc! {
                "update": "people",
                "updates": [{ "q": { "_id": 2 }, "u": { "$set": { "born": 1907 } } }],
            })
            .unwrap();
            let mut changes = ChangeSet::new(vec![0]);
            let bo_row = vec![Value::bson(bo_id), Value::text("Bo"), Value::Missing];
            changes.delete(&bo_row).unwrap();
            let grace = row(2, "Grace", 1906);
            changes.edit(&grace, 1, Value::text("Grace H")).unwrap();
            let kinds = confirmed(service, events, service.submit(s, commit(changes))).await;
            assert!(
                kinds.contains(&EventKind::CommitStopped { statement: Some(1) }),
                "{kinds:?}"
            );
            let Some(EventKind::Failed(e)) = kinds.last() else {
                panic!("{kinds:?}")
            };
            let now = documents(db, "people");
            assert_eq!(now[1].get_str("name"), Ok("Grace"));
            if standalone {
                assert_eq!(now.len(), 2, "{now:?}");
                assert!(e.to_string().contains("stay saved"), "{e}");
            } else {
                assert_eq!(now.len(), 3, "Bo's delete rolled back: {now:?}");
                assert_eq!(e, &rt_core::DbError::NotOneRow { affected: 0 });
            }

            // A duplicate _id is the server's error.
            let mut changes = ChangeSet::new(vec![0]);
            let dup = changes.insert();
            let one = Value::bson(Bson::Int32(1));
            changes.edit_new(dup, 0, Some(one)).unwrap();
            let kinds = confirmed(service, events, service.submit(s, commit(changes))).await;
            let Some(EventKind::Failed(e)) = kinds.last() else {
                panic!("{kinds:?}")
            };
            assert!(e.to_string().contains("duplicate key"), "{e}");
        });
    }
}

/// The query tab's statements: reads stream their documents, a write is
/// run with safe mode off, a drop is asked about even then, an explain is
/// a read, and an unsupported call fails before anything is sent.
#[test]
fn shell_statements_run() {
    for db in servers() {
        db.insert(
            "orders",
            vec![
                doc! { "_id": 1, "status": "paid", "total": 30 },
                doc! { "_id": 2, "status": "open", "total": 12 },
                doc! { "_id": 3, "status": "paid", "total": 7 },
            ],
        )
        .unwrap();
        let off = |cfg: &mut rt_core::ConnectionConfig| cfg.safe_mode = rt_core::SafeMode::Off;
        on_server_with(Some(db), off, async |service, events, c, db| {
            let s = c.metadata;
            let got = rows(
                events,
                service.submit(
                    s,
                    query("db.orders.find({ status: 'paid' }, { total: 1 }).sort({ total: -1 })"),
                ),
            )
            .await;
            assert_eq!(
                got,
                [
                    [Value::bson(Bson::Int32(1)), Value::bson(Bson::Int32(30))],
                    [Value::bson(Bson::Int32(3)), Value::bson(Bson::Int32(7))],
                ]
            );
            let got = rows(
                events,
                service.submit(s, query("db.orders.countDocuments({ total: { $gt: 10 } })")),
            )
            .await;
            assert_eq!(got[0][0], Value::bson(Bson::Int32(2)));

            // Safe mode off: a write runs and reports what it matched.
            let kinds = until_end(
                events,
                service.submit(
                    s,
                    query("db.orders.updateMany({ status: 'open' }, { $set: { status: 'paid' } })"),
                ),
            )
            .await;
            assert!(
                kinds.contains(&EventKind::ResultDone { affected: Some(1) }),
                "{kinds:?}"
            );
            assert_eq!(documents(db, "orders")[1].get_str("status"), Ok("paid"));
            // A write's reply is no result, and the catalog is read again
            // (an insert can make a collection).
            assert!(
                !kinds
                    .iter()
                    .any(|k| matches!(k, EventKind::ResultStarted(_))),
                "{kinds:?}"
            );
            assert!(kinds.contains(&EventKind::SchemaChanged), "{kinds:?}");

            // Explain is a read: the plan comes back, nothing changes.
            let kinds = until_end(
                events,
                service.submit(
                    s,
                    query("db.orders.deleteMany({}).explain('executionStats')"),
                ),
            )
            .await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            assert!(
                !kinds
                    .iter()
                    .any(|k| matches!(k, EventKind::ConfirmRequired { .. }))
            );
            assert_eq!(documents(db, "orders").len(), 3);

            // Unsupported: an error naming what is.
            let kinds = until_end(events, service.submit(s, query("db.orders.mapReduce()"))).await;
            let Some(EventKind::Failed(e)) = kinds.last() else {
                panic!("{kinds:?}")
            };
            assert!(e.to_string().contains("Supported:"), "{e}");

            // A drop is asked about even with safe mode off; refusing it
            // leaves the collection.
            let job = service.submit(s, query("db.orders.drop()"));
            loop {
                let e = next(events).await;
                if e.job != job {
                    continue;
                }
                if let EventKind::ConfirmRequired { statements, .. } = &e.kind {
                    assert!(statements[0].contains("drop"), "{statements:?}");
                    service.cancel(job);
                }
                if matches!(e.kind, EventKind::Finished | EventKind::Failed(_)) {
                    assert!(
                        matches!(e.kind, EventKind::Failed(rt_core::DbError::Cancelled)),
                        "{:?}",
                        e.kind
                    );
                    break;
                }
            }
            assert_eq!(documents(db, "orders").len(), 3);
            let kinds = confirmed(
                service,
                events,
                service.submit(s, query("db.orders.drop()")),
            )
            .await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            assert!(kinds.contains(&EventKind::SchemaChanged), "{kinds:?}");
            assert!(documents(db, "orders").is_empty());
        });
    }
}

/// A collection exported as JSON Lines and JSON keeps each document whole
/// (a field first seen late included) and its types (relaxed Extended
/// JSON: a long past 32 bits stays one); CSV takes the
/// fields. JSON Lines and CSV import back in order, typed; a bad line
/// fails it before anything is sent; a document the server refuses stops
/// it there, those before it in. Truncate… and Drop… of a collection.
#[test]
fn documents_are_exported_and_imported() {
    for db in servers() {
        let id = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
        let when = bson::DateTime::from_millis(1_700_000_000_000);
        let docs = vec![
            doc! { "_id": id, "name": "Ada", "born": 1815, "at": when, "address": { "city": "London" } },
            doc! { "_id": 2, "name": "Grace", "born": Bson::Int64(3_000_000_000) },
            doc! { "_id": 3, "name": "Alan", "late": true },
        ];
        db.insert("people", docs.clone()).unwrap();
        on_server(Some(db), None, async |service, events, c, db| {
            let dir = std::env::temp_dir().join(format!("rt-mongo-{}", ObjectId::new()));
            std::fs::create_dir_all(&dir).unwrap();
            let table = TableRef {
                database: Some(db.name.clone()),
                schema: None,
                name: "people".into(),
            };
            let source = || {
                rt_service::Exported::Table(Rows {
                    table: table.clone(),
                    filters: Filters::default(),
                    sort: vec![],
                    key: vec![],
                })
            };
            let export = |name: &str, format| {
                let path = dir.join(name);
                (
                    service.export_from(c.connection, source(), path.clone(), format),
                    path,
                )
            };
            let (job, lines) = export("people.jsonl", rt_service::formats::Format::JsonLines);
            let kinds = until_end(events, job).await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            let text = std::fs::read_to_string(&lines).unwrap();
            let read: Vec<bson::Document> = text
                .lines()
                .map(|l| {
                    let v: serde_json::Value = serde_json::from_str(l).unwrap();
                    bson::Document::try_from(
                        serde_json::from_value::<serde_json::Map<_, _>>(v).unwrap(),
                    )
                    .unwrap()
                })
                .collect();
            assert_eq!(read.len(), 3, "{text}");
            // In `_id` order: numbers sort before ObjectIds.
            assert_eq!(read[1].get_bool("late"), Ok(true), "{text}");
            assert!(text.lines().nth(2).unwrap().contains("\"$oid\""), "{text}");
            let (job, array) = export("people.json", rt_service::formats::Format::Json);
            until_end(events, job).await;
            let all: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&array).unwrap()).unwrap();
            assert_eq!(all.as_array().map(Vec::len), Some(3));
            let (job, csv) = export(
                "people.csv",
                rt_service::formats::Format::Csv(Default::default()),
            );
            until_end(events, job).await;
            let csv_text = std::fs::read_to_string(&csv).unwrap();
            assert!(
                csv_text.starts_with("_id,name,born,late,at,address\n"),
                "{csv_text}"
            );

            // JSON Lines back in: the same documents, types and all.
            let into = |name: &str, path: &std::path::Path| rt_service::import::DocPlan {
                collection: TableRef {
                    name: name.into(),
                    ..table.clone()
                },
                path: path.to_path_buf(),
            };
            let kinds = until_end(
                events,
                service.import_documents(c.connection, into("copy", &lines)),
            )
            .await;
            assert!(
                kinds.contains(&EventKind::Imported {
                    rows: 3,
                    skipped: 0
                }),
                "{kinds:?}"
            );
            assert_eq!(documents(db, "copy"), documents(db, "people"));

            // CSV: typed by its text, empty fields left out.
            let file = dir.join("in.csv");
            std::fs::write(&file, "name,age,ok\nAda,36,true\n\"7\",,false\nBo,2.5,x\n").unwrap();
            let kinds = until_end(
                events,
                service.import_documents(c.connection, into("csv", &file)),
            )
            .await;
            assert!(
                kinds.contains(&EventKind::Imported {
                    rows: 3,
                    skipped: 0
                }),
                "{kinds:?}"
            );
            let got: Vec<bson::Document> = documents(db, "csv")
                .into_iter()
                .map(|mut d| {
                    d.remove("_id");
                    d
                })
                .collect();
            assert_eq!(
                got,
                [
                    doc! { "name": "Ada", "age": 36, "ok": true },
                    doc! { "name": "7", "ok": false },
                    doc! { "name": "Bo", "age": 2.5, "ok": "x" },
                ]
            );

            // A line that isn't JSON: found while counting, nothing sent.
            let bad = dir.join("bad.jsonl");
            std::fs::write(&bad, "{\"a\": 1}\n{oops}\n{\"a\": 3}\n").unwrap();
            let kinds = until_end(
                events,
                service.import_documents(c.connection, into("bad", &bad)),
            )
            .await;
            let Some(EventKind::Failed(e)) = kinds.last() else {
                panic!("{kinds:?}")
            };
            assert!(e.to_string().contains("Line 2 isn't JSON"), "{e}");
            assert!(documents(db, "bad").is_empty());

            // A duplicate _id: the server stops there; those before stay.
            let dup = dir.join("dup.jsonl");
            std::fs::write(
                &dup,
                "{\"_id\": 10}\n{\"_id\": 11}\n{\"_id\": 10}\n{\"_id\": 12}\n",
            )
            .unwrap();
            let kinds = until_end(
                events,
                service.import_documents(c.connection, into("dup", &dup)),
            )
            .await;
            assert!(
                kinds.contains(&EventKind::ImportStopped { row: 3, kept: 2 }),
                "{kinds:?}"
            );
            assert_eq!(documents(db, "dup").len(), 2);

            // Truncate… empties a collection, Drop… removes it; both asked.
            let destroy = |name: &str, op| {
                let t = TableRef {
                    name: name.into(),
                    ..table.clone()
                };
                service.destroy(c.connection, t, rt_core::TableKind::Table, op)
            };
            let kinds = confirmed(
                service,
                events,
                destroy("dup", rt_service::Destroy::Truncate),
            )
            .await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            assert!(documents(db, "dup").is_empty());
            let kinds = confirmed(service, events, destroy("csv", rt_service::Destroy::Drop)).await;
            assert!(kinds.contains(&EventKind::SchemaChanged), "{kinds:?}");
            let left = db
                .command(doc! { "listCollections": 1, "nameOnly": true })
                .unwrap();
            let names: Vec<&str> = left
                .get_document("cursor")
                .unwrap()
                .get_array("firstBatch")
                .unwrap()
                .iter()
                .filter_map(|c| c.as_document()?.get_str("name").ok())
                .collect();
            assert!(
                names.contains(&"dup") && !names.contains(&"csv"),
                "{names:?}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
