//! M1-11: the schema cache, on a real SQLite file and on the fake.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{names, on_sqlite, until_end, with_service};
use rt_core::{CatalogData, CatalogRequest, DbError, DbObject, ObjectKind, TableRef};
use rt_service::{ConnectionHandle, EventKind, EventRx, Job, SessionService};

fn objects() -> CatalogRequest {
    CatalogRequest::Objects {
        database: "main".into(),
    }
}

fn table_names(data: &CatalogData) -> Vec<&str> {
    match data {
        CatalogData::Objects(o) => o
            .iter()
            .filter(|o| o.kind == ObjectKind::Table)
            .map(|o: &DbObject| o.name.as_str())
            .collect(),
        other => panic!("not objects: {other:?}"),
    }
}

/// Loads `request` and returns what the job's `Catalog` event carried.
async fn load(
    service: &SessionService,
    events: &EventRx,
    c: ConnectionHandle,
    request: CatalogRequest,
) -> CatalogData {
    let kinds = until_end(events, service.load(c, request)).await;
    match kinds.as_slice() {
        [
            EventKind::Started,
            EventKind::Catalog(data),
            EventKind::Finished,
        ] => data.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn another_sessions_table_shows_after_a_refresh() {
    on_sqlite(async |service, events, c, db| {
        assert_eq!(
            service.cached(c, &objects()),
            None,
            "nothing is loaded up front"
        );
        let first = load(service, events, c, objects()).await;
        assert_eq!(table_names(&first), ["t"]);
        assert_eq!(service.cached(c, &objects()), Some(first.clone()));
        // Another connection, not ours: the cache can't know.
        db.exec("CREATE TABLE u (x int)").unwrap();
        assert_eq!(service.cached(c, &objects()), Some(first));
        let refreshed = load(service, events, c, objects()).await;
        assert_eq!(table_names(&refreshed), ["t", "u"]);
        assert_eq!(service.cached(c, &objects()), Some(refreshed));
    });
}

#[test]
fn our_own_ddl_drops_the_cache() {
    on_sqlite(async |service, events, c, _| {
        load(service, events, c, objects()).await;
        load(service, events, c, CatalogRequest::Databases).await;
        // A tab's DDL, not the metadata session's.
        let tab = service.open_session(c);
        let job = service.submit(
            tab,
            Job::Query {
                sql: "-- new\nCREATE TABLE v (y int)".into(),
                params: vec![],
            },
        );
        assert_eq!(
            names(&until_end(events, job).await),
            [
                "Started",
                "Connected",
                "ResultDone",
                "SchemaChanged",
                "Finished"
            ]
        );
        assert_eq!(service.cached(c, &objects()), None);
        assert_eq!(service.cached(c, &CatalogRequest::Databases), None);
        assert_eq!(
            table_names(&load(service, events, c, objects()).await),
            ["t", "v"]
        );
        // A plain query leaves it alone.
        let job = service.submit(
            tab,
            Job::Query {
                sql: "SELECT 'create table'".into(),
                params: vec![],
            },
        );
        assert!(!names(&until_end(events, job).await).contains(&"SchemaChanged"));
        assert!(service.cached(c, &objects()).is_some());
        // So does the UI's refresh-all.
        service.invalidate(c);
        assert_eq!(service.cached(c, &objects()), None);
    });
}

#[test]
fn databases_and_table_structure() {
    on_sqlite(async |service, events, c, _| {
        match load(service, events, c, CatalogRequest::Databases).await {
            CatalogData::Databases(d) => assert_eq!(d.first().map(String::as_str), Some("main")),
            other => panic!("{other:?}"),
        }
        match load(
            service,
            events,
            c,
            CatalogRequest::Table(TableRef::new("t")),
        )
        .await
        {
            CatalogData::Table(t) => {
                assert_eq!(t.primary_key, Some(vec!["id".to_string()]));
                assert_eq!(
                    t.columns
                        .iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>(),
                    ["id", "name"]
                );
            }
            other => panic!("{other:?}"),
        }
        let missing = until_end(
            events,
            service.load(c, CatalogRequest::Table(TableRef::new("nope"))),
        )
        .await;
        assert!(
            matches!(missing.last(), Some(EventKind::Failed(_))),
            "{missing:?}"
        );
    });
}

#[test]
fn a_load_on_an_unknown_connection_fails_the_job() {
    with_service(async |service, events, _| {
        assert_eq!(
            until_end(
                events,
                service.load(ConnectionHandle(9_999), CatalogRequest::Databases)
            )
            .await,
            [EventKind::Failed(DbError::ConnectionLost)]
        );
    });
}
