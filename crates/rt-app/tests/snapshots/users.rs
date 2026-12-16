//! Your access and the Users & roles tab, connected as a limited user:
//! a table it may only read, a table it may update one column of, the
//! Structure tab's YOUR ACCESS, and who can do what. On SQLite (the
//! file's permissions, no Users tab), and on Postgres 17, MySQL 8.4 and
//! MariaDB 11.4 when they are up.

use super::*;

const PASSWORD: &str = "rt-users-flow-pw";

pub(super) fn users_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{ObjectKind, State};
    use rt_app::shell::actions::{OpenUsers, ShowStructure};
    use rt_app::views::workspace::WorkspaceWindow;

    let mut written = Vec::new();
    let mut dbs = vec![rt_testutil::sqlite()];
    dbs.extend(rt_testutil::pg(17));
    dbs.extend(rt_testutil::mysql("8.4"));
    dbs.extend(rt_testutil::mariadb("11.4"));
    for db in dbs {
        let (admin, _) = db.config().unwrap();
        let engine = admin.engine;
        let pg = engine == Engine::Postgres;
        let sqlite = engine == Engine::Sqlite;
        let name = engine.info().name.to_lowercase();
        let n = db.name();
        let reader = format!("u{}_r", &n[n.len().saturating_sub(10)..]);
        db.exec(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, status VARCHAR(20), total INTEGER);
             CREATE TABLE items (id INTEGER PRIMARY KEY, status VARCHAR(20), total INTEGER);
             INSERT INTO orders VALUES (1, 'open', 5);
             INSERT INTO items VALUES (1, 'open', 5);",
        )
        .unwrap();
        // The account the app connects as, and its own (MySQL) name.
        let account = if pg {
            db.exec(&format!(
                "CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}';
                 GRANT USAGE ON SCHEMA public TO {reader};
                 GRANT SELECT ON orders TO {reader};
                 GRANT SELECT, UPDATE (status) ON items TO {reader};"
            ))
            .unwrap();
            reader.clone()
        } else if !sqlite {
            db.exec_statements(&[
                &format!("CREATE USER `{reader}`@`%` IDENTIFIED BY '{PASSWORD}'"),
                &format!("GRANT SELECT ON `{n}`.`orders` TO `{reader}`@`%`"),
                &format!("GRANT SELECT, UPDATE (`status`) ON `{n}`.`items` TO `{reader}`@`%`"),
            ])
            .unwrap();
            format!("{reader}@%")
        } else {
            String::new()
        };
        let (mut cfg, password) = if sqlite {
            db.config().unwrap()
        } else {
            db.as_user(&reader, PASSWORD).unwrap()
        };
        cfg.name = format!("users-{name}");
        let password = password.map(|p| p.expose().to_string());
        let mut cx = headless(Appearance::Film);
        cx.update(|cx| {
            Backend::install(cx, rt_service::Drivers::default(), move |prompt| {
                let s = rt_app::storage::secrets::Secrets::with_store(
                    keyring_core::mock::Store::new().unwrap(),
                    "rt-test",
                    prompt,
                );
                Ok(s)
            })
            .unwrap()
        });
        cx.update(|cx| {
            if let Some(password) = &password {
                cx.global::<Backend>().secrets.clone().unwrap().hold(
                    cfg.id,
                    rt_service::SecretFor::Database,
                    rt_core::Secret::new(password.clone()),
                );
            }
        });
        cx.update(|cx| rt_app::views::connect(cfg.clone(), cx));
        cx.run_until_parked();
        let handle = cx.update(|cx| cx.windows()[0]);
        let w: gpui_kit::Entity<WorkspaceWindow> = cx
            .update_window(handle, |root, _, cx| {
                let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
                main.read(cx)
                    .view
                    .clone()
                    .downcast::<WorkspaceWindow>()
                    .unwrap()
            })
            .unwrap();
        wait_for(&mut cx, "the connection", &|cx| {
            cx.update(|cx| {
                matches!(
                    w.read(cx).workspace().current().map(|c| &c.state),
                    Some(State::Connected { .. })
                )
            })
        });
        let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_action(action, cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        let in_window = |cx: &mut HeadlessAppContext,
                         f: &dyn Fn(
            &mut WorkspaceWindow,
            &mut Window,
            &mut gpui_kit::Context<WorkspaceWindow>,
        )| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| f(w, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        let schema = pg.then(|| "public".to_string());
        let open = |cx: &mut HeadlessAppContext, table: &'static str| {
            in_window(cx, &|w, _, cx| {
                w.open_object(ObjectKind::Table, schema.clone(), table, cx)
            });
            wait_for(cx, "the rows", &|cx| {
                cx.update(|cx| w.read(cx).table_page(cx))
                    .and_then(|(_, _, d)| d)
                    .is_some_and(|d| d.rows.len() == 1)
            });
            cx.update(|cx| w.read(cx).read_only_banner(cx))
        };

        if sqlite {
            assert_eq!(open(&mut cx, "orders"), None, "{name}: a writable file");
            act(&mut cx, Box::new(ShowStructure));
            wait_for(&mut cx, "the file's access", &|cx| {
                cx.update(|cx| w.read(cx).structure_sections(cx))
                    .iter()
                    .any(|(t, _)| *t == "YOUR ACCESS")
            });
            let sections = cx.update(|cx| w.read(cx).structure_sections(cx));
            let (_, rows) = sections.iter().find(|(t, _)| *t == "YOUR ACCESS").unwrap();
            assert_eq!(rows[1][..2], [Some("write".into()), Some("yes".into())]);
            // No users on SQLite: no tab.
            act(&mut cx, Box::new(OpenUsers));
            assert!(cx.update(|cx| w.read(cx).users_list()).is_none());
            drop(cx);
            drop(db);
            println!("users-flow: {name} ok");
            continue;
        }

        // SELECT only: read only, and the banner says why.
        let banner = open(&mut cx, "orders").unwrap_or_default();
        assert!(
            banner.contains("no UPDATE, INSERT or DELETE") && banner.contains(&account),
            "{name}: {banner}"
        );
        // UPDATE on one column: that column's cells only.
        let banner = open(&mut cx, "items").unwrap_or_default();
        assert!(
            banner.contains("Only some columns")
                && banner.contains("total")
                && !banner.contains("status"),
            "{name}: {banner}"
        );
        let editable = cx.update(|cx| {
            let g = w.read(cx).active_grid().unwrap();
            let d = g.read(cx).delegate();
            let at = |c: &str| d.data().columns.iter().position(|x| x.name == c).unwrap();
            (d.can_edit(0, at("status")), d.can_edit(0, at("total")))
        });
        assert_eq!(editable, (true, false), "{name}");
        if pg {
            written.extend(shot(&mut cx, handle, "users-locked-column"));
        }

        // Structure: YOUR ACCESS, each privilege and how.
        act(&mut cx, Box::new(ShowStructure));
        wait_for(&mut cx, "your access", &|cx| {
            cx.update(|cx| w.read(cx).structure_sections(cx))
                .iter()
                .any(|(t, _)| *t == "YOUR ACCESS")
        });
        let sections = cx.update(|cx| w.read(cx).structure_sections(cx));
        let (_, rows) = sections.iter().find(|(t, _)| *t == "YOUR ACCESS").unwrap();
        let row = |p: &str| {
            rows.iter()
                .find(|r| r[0].as_deref() == Some(p))
                .cloned()
                .unwrap_or_else(|| panic!("{name}: {p} in {rows:?}"))
        };
        assert_eq!(row("SELECT")[1].as_deref(), Some("yes"), "{name}");
        assert_eq!(row("UPDATE")[3].as_deref(), Some("status"), "{name}");
        assert_eq!(row("DELETE")[1].as_deref(), Some("no"), "{name}");

        // Users & roles: the reader, what it holds, who can on items.
        act(&mut cx, Box::new(OpenUsers));
        wait_for(&mut cx, "the users", &|cx| {
            cx.update(|cx| w.read(cx).users_list()).is_some()
        });
        let list = cx.update(|cx| w.read(cx).users_list()).unwrap();
        assert!(list.contains(&account), "{name}: {list:?}");
        in_window(&mut cx, &|w, _, cx| w.users_select(&account, cx));
        let detail = cx.update(|cx| w.read(cx).users_detail());
        assert!(
            detail
                .iter()
                .any(|l| l.starts_with("UPDATE on column") && l.contains("items.status")),
            "{name}: {detail:?}"
        );
        if pg {
            written.extend(shot(&mut cx, handle, "users-role"));
        }
        let table = if pg { "public.items" } else { "items" };
        in_window(&mut cx, &|w, window, cx| w.users_table(table, window, cx));
        let who = cx.update(|cx| w.read(cx).users_who_can(cx));
        let holders = |p: &str| -> Vec<String> {
            who.iter()
                .find(|(x, _)| *x == p)
                .map(|(_, h)| h.iter().map(|(n, _)| n.clone()).collect())
                .unwrap_or_default()
        };
        assert!(holders("UPDATE").contains(&account), "{name}: {who:?}");
        assert!(!holders("DELETE").contains(&account), "{name}: {who:?}");
        if pg {
            written.extend(shot(&mut cx, handle, "users-who-can"));
        }

        // Its windows close before the user and the database go.
        drop(cx);
        if pg {
            db.exec(&format!("DROP OWNED BY {reader}; DROP ROLE {reader};"))
                .unwrap();
        } else {
            db.exec_statements(&[&format!("DROP USER `{reader}`@`%`")])
                .unwrap();
        }
        drop(db);
        println!("users-flow: {name} ok");
    }
    written
}
