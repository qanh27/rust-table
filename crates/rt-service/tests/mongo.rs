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

            // SQL isn't a statement here, and the overview's reads aren't taken.
            let kinds = until_end(events, service.submit(s, query("SELECT 1"))).await;
            assert!(
                matches!(kinds.last(), Some(EventKind::Failed(_))),
                "{kinds:?}"
            );
            let refused = CatalogRequest::Relations {
                database: db.name.clone(),
            };
            let kinds = until_end(events, service.load(c.connection, refused)).await;
            assert!(
                matches!(kinds.last(), Some(EventKind::Failed(_))),
                "{kinds:?}"
            );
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
