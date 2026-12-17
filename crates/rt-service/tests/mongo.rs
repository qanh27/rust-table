//! A MongoDB connection through the service: its catalog (databases,
//! collections and views, a collection's sampled fields), a page with the
//! filter bar and a sort, a count, one field whole, and the jobs it
//! doesn't take. On each configured MongoDB server.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use bson::{Bson, doc, oid::ObjectId};
use common::real::{on_server, query};
use common::until_end;
use rt_core::{CatalogData, CatalogRequest, ObjectKind, TableRef, Value};
use rt_service::{EventKind, EventRx, Job, JobId, KeyValue, Read, Rows};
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

            // Edits, SQL and the rest aren't taken.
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
