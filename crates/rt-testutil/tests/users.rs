//! Users, roles and grants on real servers: the connected user's rights on
//! a table (direct, through a role, on columns, row-level policies), the
//! role list, everyone's grants, and what a user with limited rights can
//! read. Each test creates its roles with names of its own and drops them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::load;
use rt_core::{CatalogData, CatalogRequest, DbError, Grantable, Privilege, TableRef, Value};
use rt_driver::{ExecOutcome, Session};
use rt_sql::{Dialect, catalog};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

const PASSWORD: &str = "rt-users-test-pw";

/// A short prefix for this database's roles (MySQL names stop at 32).
fn prefix(db: &TestDb) -> String {
    let n = db.name();
    format!("u{}", &n[n.len().saturating_sub(10)..])
}

async fn session_as(db: &TestDb, user: &str) -> Box<dyn Session> {
    let (cfg, secret) = db.as_user(user, PASSWORD).unwrap();
    rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap()
}

/// `request`'s answer, or the first statement's error.
async fn try_load(
    s: &mut Box<dyn Session>,
    request: &CatalogRequest,
) -> Result<CatalogData, DbError> {
    let d = Dialect::for_server(s.server()).unwrap();
    let mut results = Vec::new();
    for q in catalog::queries(&d, request)? {
        let (r, events) = collect(s, &q.text, &q.params).await;
        if r != Ok(ExecOutcome::Completed) {
            return Err(r.err().unwrap_or(DbError::ConnectionLost));
        }
        results.push(
            events
                .into_iter()
                .filter_map(|e| match e {
                    rt_driver::ResultEvent::Rows(b) => Some(b),
                    _ => None,
                })
                .flatten()
                .collect::<Vec<Vec<Value>>>(),
        );
    }
    catalog::parse(&d, request, &results)
}

fn access(data: CatalogData) -> std::sync::Arc<rt_core::Access> {
    match data {
        CatalogData::Access(a) => a,
        other => panic!("{other:?}"),
    }
}

fn how(a: &rt_core::Access, p: Privilege) -> Option<String> {
    a.right(p).and_then(|r| r.how.clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_rights_roles_and_grants() {
    for v in [14, 17] {
        let Some(db) = rt_testutil::pg(v) else {
            continue;
        };
        let p = prefix(&db);
        let (reader, writer, app) = (format!("{p}_r"), format!("{p}_w"), format!("{p}_a"));
        db.exec(&format!(
            "CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}';
             CREATE ROLE {writer} NOLOGIN;
             CREATE ROLE {app} LOGIN PASSWORD '{PASSWORD}' IN ROLE {writer};
             CREATE TABLE orders (id int PRIMARY KEY, status text, total int);
             GRANT USAGE ON SCHEMA public TO {reader}, {writer};
             GRANT SELECT ON orders TO {reader};
             GRANT SELECT, DELETE ON orders TO {writer};
             GRANT UPDATE (status) ON orders TO {writer};
             ALTER TABLE orders ENABLE ROW LEVEL SECURITY;
             CREATE POLICY own ON orders FOR SELECT TO {writer} USING (total > 0);"
        ))
        .unwrap();
        let orders = || {
            CatalogRequest::Access(TableRef {
                database: None,
                schema: Some("public".into()),
                name: "orders".into(),
            })
        };

        let mut s = session_as(&db, &app).await;
        let a = access(load(&mut s, &orders()).await);
        assert_eq!(a.user, app);
        let through = format!("through role {writer}");
        assert_eq!(how(&a, Privilege::Select), Some(through.clone()), "pg{v}");
        assert_eq!(how(&a, Privilege::Delete), Some(through), "pg{v}");
        assert!(
            a.may_update("status") && !a.may_update("total"),
            "pg{v}: {a:?}"
        );
        assert!(!a.allows(Privilege::Insert) && !a.allows(Privilege::Truncate));
        assert_eq!(a.policies.len(), 1, "pg{v}");
        assert_eq!(a.policies[0].using.as_deref(), Some("(total > 0)"));

        let mut s = session_as(&db, &reader).await;
        let a = access(load(&mut s, &orders()).await);
        assert_eq!(
            how(&a, Privilege::Select).as_deref(),
            Some("granted to you")
        );
        assert!(!a.may_change() && a.policies.is_empty(), "pg{v}: {a:?}");
        // Everything below is readable by any role.
        let CatalogData::Roles(roles) = load(&mut s, &CatalogRequest::Roles).await else {
            panic!()
        };
        let role = |n: &str| roles.roles.iter().find(|r| r.name == n).unwrap().clone();
        assert!(role(&reader).can_login && !role(&writer).can_login);
        assert_eq!(role(&app).member_of, std::slice::from_ref(&writer));
        let request = CatalogRequest::Grants {
            database: db.name().into(),
        };
        let CatalogData::Grants(g) = load(&mut s, &request).await else {
            panic!()
        };
        assert!(g.grants.iter().any(|x| x.grantee == writer
            && x.privilege == "UPDATE"
            && matches!(&x.on, Grantable::Column(t, c) if t.name == "orders" && c == "status")));
        assert!(g.grants.iter().any(|x| x.grantee == reader
            && x.privilege == "SELECT"
            && matches!(&x.on, Grantable::Table(t) if t.name == "orders")));
        assert!(
            g.policies
                .iter()
                .any(|x| x.name == "own" && x.roles == [writer.clone()])
        );
        drop(s);
        db.exec(&format!(
            "DROP OWNED BY {reader}, {writer}, {app}; DROP ROLE {app}, {reader}, {writer};"
        ))
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_rights_roles_and_grants() {
    let servers = [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb", rt_testutil::mariadb("11.4")),
    ];
    for (name, db) in servers {
        let Some(db) = db else { continue };
        let mariadb = name == "mariadb";
        let p = prefix(&db);
        let d = db.name();
        let (app, writer) = (format!("{p}_a"), format!("{p}_w"));
        let role = if mariadb {
            format!("`{writer}`")
        } else {
            format!("`{writer}`@`%`")
        };
        db.exec_statements(&[
            "CREATE TABLE orders (id INT PRIMARY KEY, status VARCHAR(20), total INT)",
            &format!("CREATE USER `{app}`@`%` IDENTIFIED BY '{PASSWORD}'"),
            &format!("CREATE ROLE {role}"),
            &format!("GRANT SELECT, DELETE ON `{d}`.`orders` TO `{app}`@`%`"),
            &format!("GRANT UPDATE (`status`) ON `{d}`.`orders` TO `{app}`@`%`"),
            &format!("GRANT INSERT ON `{d}`.* TO {role}"),
            &format!("GRANT {role} TO `{app}`@`%`"),
        ])
        .unwrap();
        let orders = CatalogRequest::Access(TableRef::new("orders"));

        let mut s = session_as(&db, &app).await;
        let a = access(load(&mut s, &orders).await);
        assert_eq!(a.user, format!("{app}@%"), "{name}");
        assert_eq!(
            how(&a, Privilege::Select).as_deref(),
            Some("granted to you"),
            "{name}"
        );
        assert!(
            a.allows(Privilege::Delete) && !a.allows(Privilege::Truncate),
            "{name}"
        );
        assert!(
            a.may_update("status") && !a.may_update("total"),
            "{name}: {a:?}"
        );
        assert!(
            a.unknown.as_deref().is_some_and(|u| u.contains(&writer)),
            "{name}: {a:?}"
        );

        // Without SELECT on mysql.user: no roles, said as a refusal.
        let refused = try_load(&mut s, &CatalogRequest::Roles).await;
        assert!(
            matches!(refused, Err(DbError::Permission(_))),
            "{name}: {refused:?}"
        );
        // Grants: only its own rows.
        let request = CatalogRequest::Grants {
            database: d.to_string(),
        };
        let CatalogData::Grants(g) = load(&mut s, &request).await else {
            panic!()
        };
        assert!(
            g.grants.iter().all(|x| x.grantee == format!("{app}@%")),
            "{name}: {g:?}"
        );
        assert!(g.grants.iter().any(|x| x.privilege == "UPDATE"
            && matches!(&x.on, Grantable::Column(_, c) if c == "status")));
        drop(s);

        let mut s = catalog_common::session(&db).await;
        let CatalogData::Roles(roles) = load(&mut s, &CatalogRequest::Roles).await else {
            panic!()
        };
        let member = roles
            .roles
            .iter()
            .find(|r| r.name == format!("{app}@%"))
            .unwrap();
        let writer_name = if mariadb {
            writer.clone()
        } else {
            format!("{writer}@%")
        };
        assert_eq!(
            member.member_of,
            std::slice::from_ref(&writer_name),
            "{name}"
        );
        assert!(member.can_login);
        let w = roles.roles.iter().find(|r| r.name == writer_name).unwrap();
        assert!(!w.can_login, "{name}: a role doesn't log in");
        let CatalogData::Grants(g) = load(&mut s, &request).await else {
            panic!()
        };
        assert!(
            g.grants.iter().any(|x| x.grantee == writer_name
                && x.privilege == "INSERT"
                && matches!(&x.on, Grantable::Database(n) if n == d)),
            "{name}: {g:?}"
        );
        drop(s);
        db.exec_statements(&[
            &format!("DROP USER `{app}`@`%`"),
            &format!("DROP ROLE {role}"),
        ])
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_has_no_users() {
    let db = rt_testutil::sqlite();
    db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    let mut s = catalog_common::session(&db).await;
    let refused = try_load(&mut s, &CatalogRequest::Roles).await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("this database has no users")
    );
}
