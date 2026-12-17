//! The MongoDB session on real servers: commands run, documents stream as
//! rows (fields as columns, missing apart from null, types kept), a
//! password and a refused SQL statement. MongoDB 7 and 8 replica sets and
//! a standalone 8 with a password, when `RT_TEST_MONGO*` are set.

use mongodb::bson::{Bson, doc, oid::ObjectId};
use rt_core::{MongoCommand, Statement, Value};
use rt_driver::{ResultEvent, result_channel};

fn servers() -> Vec<rt_testutil::TestDb> {
    ["7", "8", "8solo"]
        .into_iter()
        .filter_map(rt_testutil::mongo)
        .collect()
}

/// Every event of `statement`, gathered.
async fn run(
    s: &mut Box<dyn rt_driver::Session>,
    statement: &Statement,
) -> Result<Vec<ResultEvent>, rt_core::DbError> {
    let (tx, rx) = result_channel();
    let gather = async {
        let mut events = Vec::new();
        while let Ok(e) = rx.recv().await {
            events.push(e);
        }
        events
    };
    let (result, events) = tokio::join!(
        async {
            let r = s.execute(statement, &tx).await;
            drop(tx);
            r
        },
        gather
    );
    result.map(|_| events)
}

#[tokio::test]
async fn documents_stream_as_rows() {
    for db in servers() {
        let id = ObjectId::new();
        db.insert(
            "people",
            vec![
                doc! { "_id": id, "name": "Ada", "born": 1815_i32, "tags": ["math"] },
                doc! { "_id": 2_i32, "name": "Grace", "note": Bson::Null },
            ],
        )
        .unwrap();
        let (cfg, secret) = db.config().unwrap();
        let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
            .await
            .unwrap();
        assert_eq!(s.server().product, rt_core::Product::MongoDb);
        assert!(s.server().version.major >= 7, "{:?}", s.server().version);
        let find = Statement::Mongo(MongoCommand {
            database: db.name.clone(),
            command: doc! { "find": "people", "sort": { "name": 1 } },
        });
        let events = run(&mut s, &find).await.unwrap();
        let ResultEvent::Columns(columns) = &events[0] else {
            panic!("{events:?}")
        };
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["_id", "name", "born", "tags", "note"]);
        assert_eq!(columns[0].ty.engine_name, "mixed");
        assert_eq!(columns[2].ty.engine_name, "int");
        let rows: Vec<&Vec<Value>> = events
            .iter()
            .filter_map(|e| match e {
                ResultEvent::Rows(r) => Some(r),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0], Value::bson(Bson::ObjectId(id)));
        assert_eq!(rows[0][1], Value::text("Ada"));
        assert_eq!(rows[0][4], Value::Missing, "Ada has no note");
        assert_eq!(rows[1][4], Value::Null, "Grace's note is null");
        assert_eq!(rows[1][2], Value::Missing);
        assert!(matches!(events.last(), Some(ResultEvent::Done { .. })));
        // A reply that isn't a cursor is one row.
        let count = Statement::Mongo(MongoCommand {
            database: db.name.clone(),
            command: doc! { "count": "people" },
        });
        let events = run(&mut s, &count).await.unwrap();
        let ResultEvent::Columns(columns) = &events[0] else {
            panic!()
        };
        let n = columns.iter().position(|c| c.name == "n").unwrap();
        let ResultEvent::Rows(rows) = &events[1] else {
            panic!()
        };
        assert_eq!(rows[0][n], Value::bson(Bson::Int32(2)));
        // SQL isn't MongoDB's.
        let sql = Statement::sql("SELECT 1", Vec::new());
        assert!(run(&mut s, &sql).await.is_err());
        // A server error is reported, with its code name.
        let bad = Statement::Mongo(MongoCommand {
            database: db.name.clone(),
            command: doc! { "find": "people", "filter": { "$nope": 1 } },
        });
        match run(&mut s, &bad).await {
            Err(rt_core::DbError::Other { code, .. }) => assert!(code.is_some()),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_wrong_password_is_refused() {
    let Some(db) = rt_testutil::mongo("8solo") else {
        return;
    };
    let (cfg, _) = db.config().unwrap();
    let wrong = rt_core::Secret::new("not-it");
    match rt_driver::connect(&cfg, Some(&wrong), None).await {
        Err(rt_core::DbError::Auth) => {}
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("connected with a wrong password"),
    }
}
