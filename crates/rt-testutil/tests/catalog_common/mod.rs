//! Runs `rt_sql`'s catalog queries through a real driver session (bound
//! parameters, binary rows) and prints the parsed result for snapshots.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use rt_core::{CatalogData, CatalogRequest, ObjectKind, RowKey, TableRef, Value};
use rt_driver::{ExecOutcome, Session};
use rt_sql::{Dialect, catalog};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

pub async fn session(db: &TestDb) -> Box<dyn Session> {
    let (cfg, secret) = db.config().unwrap();
    rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap()
}

/// Runs `request`'s queries in order and parses their rows.
pub async fn load(s: &mut Box<dyn Session>, request: &CatalogRequest) -> CatalogData {
    let d = Dialect::for_server(s.server()).unwrap();
    let mut results = Vec::new();
    for q in catalog::queries(&d, request).unwrap() {
        let (r, events) = collect(s, &q.text, &q.params).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{}: {events:?}", q.text);
        let rows: Vec<Vec<Value>> = events
            .into_iter()
            .filter_map(|e| match e {
                rt_driver::ResultEvent::Rows(b) => Some(b),
                _ => None,
            })
            .flatten()
            .collect();
        results.push(rows);
    }
    catalog::parse(&d, request, &results).unwrap()
}

/// The objects of the test database, and every table's schema with its row key.
pub async fn catalog_text(db: &TestDb) -> String {
    let mut s = session(db).await;
    let mut out = String::new();
    let CatalogData::Databases(databases) = load(&mut s, &CatalogRequest::Databases).await else {
        panic!()
    };
    let database = db.database();
    assert!(databases.contains(&database), "{databases:?}");
    let CatalogData::Objects(objects) = load(
        &mut s,
        &CatalogRequest::Objects {
            database: database.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    for o in objects {
        out += &format!(
            "\n== {:?}.{:?} {:?} (table {:?}, about {:?} rows)\n",
            o.schema.as_deref().unwrap_or("-"),
            o.name,
            o.kind,
            o.table,
            o.estimated_rows
        );
        if !matches!(
            o.kind,
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
        ) {
            continue;
        }
        // Postgres names the schema (the session is on the database);
        // MySQL names the database.
        let table = TableRef {
            database: o.schema.is_none().then(|| database.clone()),
            schema: o.schema.clone(),
            name: o.name.clone(),
        };
        let CatalogData::Table(schema) = load(&mut s, &CatalogRequest::Table(table.clone())).await
        else {
            panic!()
        };
        out += &format!("row key: {:?}\n{schema:#?}\n", RowKey::for_table(&schema));
        // The DDL tab's text.
        let CatalogData::Ddl(server) = load(&mut s, &CatalogRequest::Ddl(table)).await else {
            panic!()
        };
        let d = Dialect::for_server(s.server()).unwrap();
        let ddl = rt_sql::ddl::text(&d, &schema, server).unwrap_or_else(|e| format!("({e})"));
        out += &format!("ddl:\n{ddl}\n");
    }
    out
}

/// How the test database's tables connect (`Relations`), each view's,
/// trigger's and routine's text (`Definition`), and its id columns, as
/// text for a snapshot. `database` names the MySQL or SQLite database.
pub async fn relations_text(db: &TestDb, database: &str) -> String {
    let mut s = session(db).await;
    let mut out = String::new();
    let CatalogData::Relations(r) = load(
        &mut s,
        &CatalogRequest::Relations {
            database: database.to_string(),
        },
    )
    .await
    else {
        panic!()
    };
    let name = |t: &TableRef| match &t.schema {
        Some(s) => format!("{s}.{}", t.name),
        None => t.name.clone(),
    };
    for t in &r.tables {
        out += &format!("== {}\n", name(&t.table));
        if let Some(pk) = &t.primary_key {
            out += &format!("  primary {pk:?}\n");
        }
        for u in &t.unique_keys {
            out += &format!("  unique {:?}\n", u.columns);
        }
        for f in &t.foreign_keys {
            out += &format!(
                "  foreign {:?} -> {} {:?} update {:?} delete {:?}\n",
                f.columns,
                name(&f.references),
                f.referenced_columns,
                f.on_update,
                f.on_delete
            );
        }
        if !t.nullable.is_empty() {
            out += &format!("  nullable {:?}\n", t.nullable);
        }
        for i in &t.indexed {
            out += &format!("  indexed {i:?}\n");
        }
    }
    for v in &r.views {
        let tables: Vec<String> = v.tables.iter().map(name).collect();
        out += &format!("== view {} reads {tables:?}\n", name(&v.view));
    }
    let CatalogData::Objects(objects) = load(
        &mut s,
        &CatalogRequest::Objects {
            database: database.to_string(),
        },
    )
    .await
    else {
        panic!()
    };
    for o in objects {
        if matches!(o.kind, ObjectKind::Table) {
            continue;
        }
        let request = CatalogRequest::Definition(rt_core::ObjectRef {
            database: database.to_string(),
            schema: o.schema.clone(),
            name: o.name.clone(),
            kind: o.kind,
            table: o.table.clone(),
        });
        let CatalogData::Definition(text) = load(&mut s, &request).await else {
            panic!()
        };
        out += &format!(
            "\n== {:?} {}\n{}\n",
            o.kind,
            o.name,
            text.unwrap_or_default()
        );
    }
    let CatalogData::IdColumns(columns) = load(
        &mut s,
        &CatalogRequest::IdColumns {
            database: database.to_string(),
        },
    )
    .await
    else {
        panic!()
    };
    out += "\n== id columns\n";
    for c in columns {
        out += &format!("  {}.{} {}\n", name(&c.table), c.column, c.ty);
    }
    out
}

/// `CatalogRequest::Schema` for `database` (and `schema`): each table
/// must equal what `CatalogRequest::Table` reads for it alone, names
/// without the database. The tables' names and the definitions as text,
/// for a snapshot.
pub async fn schema_text(db: &TestDb, database: &str, schema: Option<&str>) -> String {
    let mut s = session(db).await;
    let CatalogData::Schema(model) = load(
        &mut s,
        &CatalogRequest::Schema {
            database: database.to_string(),
            schema: schema.map(str::to_string),
        },
    )
    .await
    else {
        panic!()
    };
    let mut out = format!(
        "engine {} database {} schema {:?}\n",
        model.engine, "<db>", model.schema
    );
    for t in &model.tables {
        let table = TableRef {
            database: schema.is_none().then(|| database.to_string()),
            ..t.table.clone()
        };
        let CatalogData::Table(alone) = load(&mut s, &CatalogRequest::Table(table)).await else {
            panic!()
        };
        let mut alone = (*alone).clone();
        alone.table.database = None;
        for fk in &mut alone.foreign_keys {
            if fk.references.database.as_deref() == Some(database) {
                fk.references.database = None;
            }
        }
        assert_eq!(*t, alone, "{}", t.table.name);
        out += &format!("table {}\n", t.table.name);
    }
    for (name, sql) in &model.table_sql {
        out += &format!("table sql {name}: {sql}\n");
    }
    for d in &model.definitions {
        out += &format!(
            "{:?} {} (on {:?}):\n{}\n",
            d.kind,
            d.name,
            d.table,
            d.sql.as_deref().unwrap_or("<hidden>")
        );
    }
    for e in &model.enums {
        out += &format!("enum {} {:?}\n", e.name, e.labels);
    }
    out
}
