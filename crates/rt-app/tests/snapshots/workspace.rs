//! The workspace window: connecting, switching, keys and menus.

use super::*;

/// The main window through the real service on a SQLite file:
/// Connect from the connections window opens it; object tabs open once,
/// cycle with ⌃Tab/⌃⇧Tab and close with ⌘W (then the connection); a
/// running query shows in the title block and ⌘. cancels it; a failed
/// connect shows its note and Retry connects once the file exists.
pub(super) fn workspace_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::sidebar::Row;
    use rt_app::model::workspace::{Activity, Loaded, ObjectKind, State};
    use rt_app::shell::actions::{
        CancelQuery, ClearSearch, CloseTab, NextTab, OpenObject, OpenObjectInNewTab, OpenStructure,
        PreviousTab, Refresh, RetryConnect, SelectNext,
    };
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("w.sqlite");
    std::fs::write(&file, b"").unwrap();
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        Backend::install(cx, rt_service::Drivers::default(), |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap()
    });
    let mut lite = sample()
        .connections
        .into_iter()
        .find(|c| c.engine == Engine::Sqlite)
        .unwrap();
    lite.endpoint = Endpoint::File(file.clone());

    // Connect from the connections window opens the main window.
    let windows = |cx: &mut HeadlessAppContext| cx.update(|cx| cx.windows().len());
    cx.update(|cx| rt_app::views::connect(lite.clone(), cx));
    cx.run_until_parked();
    assert_eq!(windows(&mut cx), 1, "the main window opened");
    cx.update(|cx| rt_app::views::connect(lite.clone(), cx));
    cx.run_until_parked();
    assert_eq!(windows(&mut cx), 1, "and is reused");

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
    let state = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).workspace().current().map(|c| c.state.clone()))
    };
    wait_for(&mut cx, "the connection", &|cx| {
        matches!(state(cx), Some(State::Connected { .. }))
    });
    assert_eq!(
        cx.update(|cx| w.read(cx).workspace().connections.len()),
        1,
        "connected once"
    );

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
    let tabs = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let ws = w.read(cx).workspace();
            let c = ws.current().unwrap();
            (
                c.tabs.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
                c.active_tab,
            )
        })
    };
    in_window(&mut cx, &|w, _, cx| {
        for name in ["a", "b", "c", "a"] {
            w.open_object(ObjectKind::Table, None, name, cx);
        }
    });
    assert_eq!(
        tabs(&mut cx),
        (vec!["a".into(), "b".into(), "c".into()], Some(0))
    );
    act(&mut cx, Box::new(PreviousTab));
    assert_eq!(tabs(&mut cx).1, Some(2), "⌃⇧Tab wraps");
    act(&mut cx, Box::new(NextTab));
    act(&mut cx, Box::new(NextTab));
    assert_eq!(tabs(&mut cx).1, Some(1), "⌃Tab");
    act(&mut cx, Box::new(CloseTab));
    assert_eq!(tabs(&mut cx), (vec!["a".into(), "c".into()], Some(1)));

    // A slow query: Running in the title block, ⌘. cancels it.
    let activity = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).workspace().current().unwrap().activity().clone())
    };
    in_window(&mut cx, &|w, window, cx| {
        w.run(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) FROM n",
            window,
            cx,
        )
    });
    assert!(matches!(activity(&mut cx), Activity::Running { .. }));
    act(&mut cx, Box::new(CancelQuery));
    wait_for(&mut cx, "the cancelled query", &|cx| {
        !matches!(activity(cx), Activity::Running { .. })
    });
    assert!(
        matches!(activity(&mut cx), Activity::Cancelled { .. }),
        "{:?}",
        activity(&mut cx)
    );
    in_window(&mut cx, &|w, window, cx| w.run("SELECT 1", window, cx));
    wait_for(&mut cx, "the quick query", &|cx| {
        matches!(activity(cx), Activity::Done { .. })
    });
    match activity(&mut cx) {
        Activity::Done { sql, .. } => assert_eq!(sql, "SELECT 1"),
        other => panic!("{other:?}"),
    }

    // ⌘W closes the tabs, then the connection.
    act(&mut cx, Box::new(CloseTab));
    act(&mut cx, Box::new(CloseTab));
    act(&mut cx, Box::new(CloseTab));
    assert!(cx.update(|cx| w.read(cx).workspace().connections.is_empty()));

    // A file that can't be opened: the note; Retry once it can.
    let mut missing = lite.clone();
    missing.id = ConnectionId::new();
    let later = dir.join("later").join("x.sqlite");
    missing.endpoint = Endpoint::File(later.clone());
    in_window(&mut cx, &|w, window, cx| {
        w.connect(missing.clone(), window, cx)
    });
    wait_for(&mut cx, "the failed connect", &|cx| {
        matches!(state(cx), Some(State::Failed(_)))
    });
    std::fs::create_dir_all(later.parent().unwrap()).unwrap();
    std::fs::write(&later, b"").unwrap();
    act(&mut cx, Box::new(RetryConnect));
    wait_for(&mut cx, "the retried connect", &|cx| {
        matches!(state(cx), Some(State::Connected { .. }))
    });

    // The sidebar: read from the catalog once connected, again after a
    // statement that changes the schema, and on ⌘R.
    let catalog = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).workspace().current().unwrap().catalog.clone())
    };
    wait_for(&mut cx, "the empty catalog", &|cx| {
        matches!(catalog(cx).objects, Loaded::Ready(_))
    });
    assert!(catalog(&mut cx).rows.is_empty());
    assert_eq!(catalog(&mut cx).database.as_deref(), Some("main"));
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Sql, None, "scratch", cx)
    });
    for sql in [
        "CREATE TABLE orders (id INTEGER PRIMARY KEY)",
        "CREATE TABLE customers (id INTEGER PRIMARY KEY)",
        "CREATE VIEW late_orders AS SELECT id FROM orders",
    ] {
        in_window(&mut cx, &|w, window, cx| w.run(sql, window, cx));
        wait_for(&mut cx, sql, &|cx| {
            matches!(activity(cx), Activity::Done { .. })
        });
    }
    // Our own DDL: listed without ⌘R (it once listed nothing until ⌘R).
    wait_for(&mut cx, "the catalog after our DDL", &|cx| {
        catalog(cx).rows.len() == 5
    });
    // Another client's DDL: listed on ⌘R.
    rusqlite::Connection::open(&later)
        .unwrap()
        .execute_batch("CREATE TABLE elsewhere (id INTEGER PRIMARY KEY)")
        .unwrap();
    act(&mut cx, Box::new(Refresh));
    wait_for(&mut cx, "the reloaded catalog", &|cx| {
        catalog(cx).rows.len() == 6
    });
    rusqlite::Connection::open(&later)
        .unwrap()
        .execute_batch("DROP TABLE elsewhere")
        .unwrap();
    act(&mut cx, Box::new(Refresh));
    wait_for(&mut cx, "the catalog again", &|cx| {
        catalog(cx).rows.len() == 5
    });
    let shown = |cx: &mut HeadlessAppContext| {
        let c = catalog(cx);
        c.rows
            .iter()
            .map(|r| match r {
                Row::Header { section, count } => format!("{}:{count}", section.label()),
                Row::Object(i) => c.objects()[*i].name.clone(),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shown(&mut cx),
        ["TABLES:2", "customers", "orders", "VIEWS:1", "late_orders"]
    );
    // ↓ ↓ ↵ opens orders; Open in New Tab opens it again; ↓ ↵ the view.
    in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
    act(&mut cx, Box::new(SelectNext));
    act(&mut cx, Box::new(SelectNext));
    act(&mut cx, Box::new(OpenObject));
    act(&mut cx, Box::new(OpenObjectInNewTab));
    act(&mut cx, Box::new(OpenObject));
    in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
    act(&mut cx, Box::new(SelectNext));
    act(&mut cx, Box::new(OpenStructure));
    let open = cx.update(|cx| {
        let c = w.read(cx).workspace().current().unwrap().clone();
        (
            c.tabs
                .iter()
                .map(|t| (t.name.clone(), t.kind, t.structure))
                .collect::<Vec<_>>(),
            c.active_tab,
        )
    });
    assert_eq!(
        open,
        (
            vec![
                ("scratch".into(), ObjectKind::Sql, false),
                ("orders".into(), ObjectKind::Table, false),
                ("orders".into(), ObjectKind::Table, false),
                ("late_orders".into(), ObjectKind::View, true),
            ],
            Some(3)
        )
    );
    // DDL from the SQL tab: an open table's page is read again when it is
    // next shown, new columns and all (it once kept the old ones
    // until ⌘R).
    let columns = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            w.read(cx).active_grid().map(|g| {
                g.read(cx)
                    .delegate()
                    .data()
                    .columns
                    .iter()
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>()
            })
        })
    };
    for (sql, want) in [
        (
            "ALTER TABLE orders ADD COLUMN note TEXT",
            vec!["id", "note"],
        ),
        ("ALTER TABLE orders DROP COLUMN note", vec!["id"]),
    ] {
        act(&mut cx, Box::new(NextTab));
        in_window(&mut cx, &|w, window, cx| w.run(sql, window, cx));
        wait_for(&mut cx, "the ALTER", &|cx| {
            matches!(activity(cx), Activity::Done { .. })
        });
        act(&mut cx, Box::new(NextTab));
        let want: Vec<String> = want.into_iter().map(String::from).collect();
        wait_for(&mut cx, sql, &|cx| columns(cx).as_ref() == Some(&want));
        act(&mut cx, Box::new(NextTab));
        act(&mut cx, Box::new(NextTab));
    }
    // The filter: fuzzy, then Esc clears it.
    in_window(&mut cx, &|w, window, cx| w.set_filter("lto", window, cx));
    assert_eq!(shown(&mut cx), ["VIEWS:1", "late_orders"]);
    in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
    act(&mut cx, Box::new(ClearSearch));
    assert_eq!(shown(&mut cx).len(), 5);

    // ⌘P and ⌘K, keyboard only.
    let keys = |cx: &mut HeadlessAppContext, keys: &'static str| {
        for k in keys.split(' ') {
            let k = gpui_kit::Keystroke::parse(k)
                .map_err(|e| format!("{e:?}"))
                .unwrap();
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_keystroke(k.clone(), cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    };
    let picker = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).picker_rows());
    let active = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let c = w.read(cx).workspace().current().unwrap().clone();
            let t = &c.tabs[c.active_tab.unwrap()];
            let sel = c
                .catalog
                .selected
                .map(|i| c.catalog.objects()[i].name.clone());
            (t.name.clone(), sel)
        })
    };
    keys(&mut cx, "cmd-p");
    assert_eq!(
        picker(&mut cx),
        Some(vec![
            "customers".into(),
            "late_orders".into(),
            "orders".into()
        ])
    );
    keys(&mut cx, "down down up enter");
    assert_eq!(picker(&mut cx), None, "↵ closes it");
    assert_eq!(
        active(&mut cx),
        ("late_orders".into(), Some("late_orders".into())),
        "opened and selected in the sidebar"
    );
    keys(&mut cx, "cmd-p c u s");
    assert_eq!(
        picker(&mut cx),
        Some(vec!["customers".into()]),
        "typed filter"
    );
    keys(&mut cx, "enter");
    assert_eq!(active(&mut cx).0, "customers");
    keys(&mut cx, "cmd-p z z q");
    assert_eq!(picker(&mut cx), Some(vec![]));
    keys(&mut cx, "escape");
    assert_eq!(picker(&mut cx), None, "esc closes it");
    keys(&mut cx, "cmd-k");
    wait_for(&mut cx, "the databases", &|cx| {
        cx.update(|cx| {
            !w.read(cx)
                .workspace()
                .current()
                .unwrap()
                .catalog
                .databases
                .is_empty()
        })
    });
    assert_eq!(picker(&mut cx), Some(vec!["main".into()]));
    keys(&mut cx, "enter");
    assert_eq!(picker(&mut cx), None);
    assert_eq!(
        catalog(&mut cx).database.as_deref(),
        Some("main"),
        "the same one: nothing to do"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Vec::new()
}

/// ⌘K on servers: Postgres connects again to the chosen database;
/// MySQL lists it on the same connection. Keyboard only.
pub(super) fn switch_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{Activity, Loaded, ObjectKind, State};
    use rt_app::views::workspace::WorkspaceWindow;

    let servers: Vec<(Engine, String)> = [
        (Engine::Postgres, "RT_TEST_PG17"),
        (Engine::MySql, "RT_TEST_MYSQL84"),
    ]
    .into_iter()
    .filter_map(|(e, var)| rt_testutil::url(var).map(|url| (e, url)))
    .collect();
    if servers.is_empty() {
        println!("switch-flow: RT_TEST_PG17 and RT_TEST_MYSQL84 unset, skipping");
        return Vec::new();
    }
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        Backend::install(cx, rt_service::Drivers::default(), |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap()
    });
    for (engine, url) in servers {
        let (user, host, port, password) = url_parts(&url);
        let mut cfg = sample().connections[0].clone();
        cfg.id = ConnectionId::new();
        cfg.engine = engine;
        cfg.name = format!("switch-{}", engine.info().name);
        cfg.endpoint = Endpoint::Tcp { host, port };
        cfg.user = Some(user);
        cfg.database = (engine == Engine::Postgres).then(|| "postgres".to_string());
        cfg.tls = TlsConfig::default();
        cfg.ssh = None;
        cfg.secret = SecretRef::AskEveryTime;
        // Setup statements on a throwaway database: no safety gate.
        cfg.safe_mode = SafeMode::Off;
        cx.update(|cx| {
            let secrets = cx.global::<Backend>().secrets.clone().unwrap();
            secrets.hold(
                cfg.id,
                rt_service::SecretFor::Database,
                rt_core::Secret::new(password.clone()),
            );
            rt_app::views::connect(cfg.clone(), cx)
        });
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
        let current = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).workspace().current().unwrap().clone())
        };
        wait_for(&mut cx, "the server's list", &|cx| {
            let c = current(cx);
            matches!(c.catalog.objects, Loaded::Ready(_) | Loaded::Failed(_))
                || matches!(c.state, State::Failed(_))
        });
        let c = current(&mut cx);
        assert!(
            matches!(c.catalog.objects, Loaded::Ready(_)),
            "{:?} {:?}",
            c.state,
            c.catalog.objects
        );
        let first = current(&mut cx).state.clone();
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
        let keys = |cx: &mut HeadlessAppContext, keys: &'static str| {
            for k in keys.split(' ') {
                let k = gpui_kit::Keystroke::parse(k)
                    .map_err(|e| format!("{e:?}"))
                    .unwrap();
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.dispatch_keystroke(k.clone(), cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        };
        // A database to switch to (there already, after an earlier run).
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "scratch", cx)
        });
        // A run stopped midway leaves it behind.
        let mut setup = vec![
            "DROP DATABASE IF EXISTS rt_ws_switch",
            "CREATE DATABASE rt_ws_switch",
        ];
        if engine == Engine::MySql {
            setup.push("CREATE TABLE IF NOT EXISTS rt_ws_switch.moved (id INT)");
        }
        for sql in setup {
            in_window(&mut cx, &|w, window, cx| w.run(sql, window, cx));
            wait_for(&mut cx, sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
        }
        in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
        keys(&mut cx, "cmd-k");
        wait_for(&mut cx, "the databases", &|cx| {
            cx.update(|cx| w.read(cx).picker_rows())
                .is_some_and(|rows| rows.iter().any(|r| r == "rt_ws_switch"))
        });
        let rows = cx.update(|cx| w.read(cx).picker_rows()).unwrap();
        if engine == Engine::Postgres {
            // The current database first (with its schemas, if a flow that
            // failed left a table behind).
            assert!(
                rows[0] == "postgres" || rows[0].starts_with("postgres / "),
                "{rows:?}"
            );
            assert!(!rows.iter().any(|r| r == "template0"), "{rows:?}");
        } else {
            assert!(!rows.iter().any(|r| r == "mysql" || r == "sys"), "{rows:?}");
        }
        in_window(&mut cx, &|w, window, cx| {
            w.picker_filter("rt_ws_sw", window, cx)
        });
        keys(&mut cx, "enter");
        wait_for(&mut cx, "the switched list", &|cx| {
            let c = current(cx);
            c.catalog.database.as_deref() == Some("rt_ws_switch")
                && matches!(c.catalog.objects, Loaded::Ready(_))
        });
        let c = current(&mut cx);
        if engine == Engine::Postgres {
            assert_ne!(c.state, first, "connected again");
            assert!(matches!(c.state, State::Connected { .. }));
            assert_eq!(c.cfg.database.as_deref(), Some("rt_ws_switch"));
            // The SQL tab stays, its text the user's, on no session until
            // it runs again.
            assert_eq!(c.tabs.len(), 1, "only the SQL tab");
            assert_eq!(c.tabs[0].kind, ObjectKind::Sql);
            assert_eq!(c.tabs[0].session, None);
        } else {
            assert_eq!(c.state, first, "the same connection");
            assert_eq!(c.tabs.len(), 1);
            assert!(c.tabs[0].session.is_some(), "the SQL tab keeps its session");
            assert!(
                c.catalog.objects().iter().any(|o| o.name == "moved"),
                "{:?}",
                c.catalog.objects()
            );
            // The SQL tab's session, and a new tab's, run on the new
            // database: `moved` is found unqualified.
            for tab in ["scratch", "fresh"] {
                in_window(&mut cx, &|w, _, cx| {
                    w.open_object(ObjectKind::Sql, None, tab, cx)
                });
                in_window(&mut cx, &|w, window, cx| {
                    w.run("SELECT id FROM moved", window, cx)
                });
                wait_for(&mut cx, "the unqualified read", &|cx| {
                    !matches!(current(cx).activity().clone(), Activity::Running { .. })
                });
                let a = current(&mut cx).activity().clone();
                assert!(matches!(a, Activity::Done { .. }), "{tab}: {a:?}");
            }
            // Left as found, so the next run switches again.
            in_window(&mut cx, &|w, window, cx| {
                w.run("DROP DATABASE rt_ws_switch", window, cx)
            });
            wait_for(&mut cx, "the dropped database", &|cx| {
                matches!(current(cx).activity().clone(), Activity::Done { .. })
            });
        }
    }
    Vec::new()
}

/// Connect, open a table, filter, edit and
/// issue the revision with keys alone; ⇥ stays in a sheet.
pub(super) fn keyboard_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::State;
    use rt_app::storage::settings::Settings;
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-keys-{}", std::process::id()));
    let (mut cfg, _) = flow_configs(&dir, "keyboard-flow", SafeMode::Off)
        .into_iter()
        .find(|(c, _)| c.engine == Engine::Sqlite)
        .unwrap();
    cfg.id = ConnectionId::new();
    cfg.name = "keys-SQLite".into();
    let Endpoint::File(file) = cfg.endpoint.clone() else {
        unreachable!()
    };
    {
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE kb (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
             INSERT INTO kb VALUES (1, 'ant'), (2, 'bee'), (3, 'cat');",
        )
        .unwrap();
    }
    let store_dir = dir.join("store");
    let store = Store::new(&store_dir);
    store
        .save_connections(&Connections {
            connections: vec![cfg.clone()],
            ..Default::default()
        })
        .unwrap();
    let mut shots = Vec::new();
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        Backend::install(cx, rt_service::Drivers::default(), |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap();
        cx.set_global(Store::new(&store_dir));
        views::install_settings(Settings::default(), None, true, cx);
        views::show_connections(cx);
    });
    cx.run_until_parked();
    let list = cx.update(|cx| cx.windows()[0]);
    let typ = |cx: &mut HeadlessAppContext, h: gpui_kit::AnyWindowHandle, text: &str| {
        for c in text.chars() {
            let k = if c == ' ' {
                "space".to_string()
            } else {
                c.to_string()
            };
            press(cx, h, &[&k]);
        }
    };

    // Connect: ↓ selects the connection, ↩ connects.
    press(&mut cx, list, &["down", "enter"]);
    wait_for(&mut cx, "the workspace window", &|cx| {
        cx.update(|cx| cx.windows().len()) == 2
    });
    let handle = cx.update(|cx| cx.windows().into_iter().find(|h| *h != list).unwrap());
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
    let current = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).workspace().current().unwrap().clone())
    };
    for _ in 0..200 {
        if !matches!(current(&mut cx).state, State::Connecting { .. }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
    }
    let state = current(&mut cx).state;
    assert!(matches!(state, State::Connected { .. }), "{state:?}");

    // Open the table: ⌘P, its name, ↩.
    press(&mut cx, handle, &["cmd-p"]);
    typ(&mut cx, handle, "kb");
    wait_for(&mut cx, "the picker's rows", &|cx| {
        cx.update(|cx| w.read(cx).picker_rows())
            .is_some_and(|r| !r.is_empty())
    });
    press(&mut cx, handle, &["enter"]);
    wait_for(&mut cx, "the table's rows", &|cx| {
        cx.update(|cx| {
            w.read(cx)
                .table_page(cx)
                .and_then(|(_, _, d)| d)
                .map(|d| d.rows.len())
        }) == Some(3)
    });

    // Filter: ⌘F; ⇧⇥ ⇧⇥ back to the column popup, ↓ chooses `name`;
    // ⇥ ⇥ to the value, "bee", ↩ applies.
    press(
        &mut cx,
        handle,
        &["cmd-f", "shift-tab", "shift-tab", "down", "tab", "tab"],
    );
    typ(&mut cx, handle, "bee");
    press(&mut cx, handle, &["enter"]);
    wait_for(&mut cx, "the filtered rows", &|cx| {
        cx.update(|cx| {
            w.read(cx)
                .table_page(cx)
                .and_then(|(_, _, d)| d)
                .map(|d| d.rows.len())
        }) == Some(1)
    });

    // Edit: Esc closes the bar and the grid has focus; → to `name`, ↩
    // edits, the new text, ↩ sets it.
    press(
        &mut cx,
        handle,
        &["escape", "down", "right", "enter", "cmd-a"],
    );
    typ(&mut cx, handle, "bea");
    press(&mut cx, handle, &["enter"]);
    assert_eq!(
        cx.update(|cx| w.read(cx).pending_lines(cx)),
        1,
        "one edited row"
    );

    // Issue revision: ⌘S opens the review sheet; ⇥ cycles its controls
    // and stays in it.
    press(&mut cx, handle, &["cmd-s"]);
    assert!(cx.update(|cx| w.read(cx).reviewing()), "the review sheet");
    let in_sheet = |cx: &mut HeadlessAppContext| {
        cx.update_window(handle, |_, window, cx| {
            w.read(cx).focus_in_sheet(window, cx)
        })
        .unwrap()
    };
    for _ in 0..6 {
        press(&mut cx, handle, &["tab"]);
        assert!(in_sheet(&mut cx), "⇥ stays in the sheet");
    }
    shots.extend(shot(&mut cx, handle, "keyboard-review-film"));
    press(&mut cx, handle, &["shift-tab", "shift-tab", "shift-tab"]);
    assert!(in_sheet(&mut cx), "⇧⇥ stays in the sheet");
    // The profile is Production: ⌘↩ issues (↩ is Cancel there).
    press(&mut cx, handle, &["cmd-enter"]);
    wait_for(&mut cx, "the revision", &|cx| {
        cx.update(|cx| w.read(cx).pending_lines(cx)) == 0 && !cx.update(|cx| w.read(cx).reviewing())
    });
    let db = rusqlite::Connection::open(&file).unwrap();
    let name: String = db
        .query_row("SELECT name FROM kb WHERE id = 2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "bea");
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// Every action of ours has a menu item, or a reason not to; every
/// shortcut in `TABLE` is bound, and no key means two of our actions in
/// one context.
pub(super) fn menus_check() -> Vec<PathBuf> {
    use gpui_kit::{Menu, MenuItem};
    const OURS: [&str; 11] = [
        "app::",
        "audit::",
        "schema_diff::",
        "overview::",
        "about::",
        "debug::",
        "connections::",
        "workspace::",
        "settings::",
        "grid::",
        "sheet::",
    ];
    // The keyboard shortcuts: (action, keys).
    const TABLE: &[(&str, &str)] = &[
        ("connections::ShowConnections", "cmd-shift-o"),
        ("connections::NewConnection", "cmd-n"),
        ("workspace::NewSqlTab", "cmd-e"),
        ("workspace::RunStatement", "cmd-enter"),
        ("workspace::RunAll", "cmd-shift-enter"),
        ("workspace::CancelQuery", "cmd-."),
        ("workspace::IssueRevision", "cmd-s"),
        ("workspace::DiscardRevision", "alt-cmd-z"),
        ("workspace::Refresh", "cmd-r"),
        ("workspace::SwitchDatabase", "cmd-k"),
        ("workspace::OpenAnything", "cmd-p"),
        ("workspace::ShowFilters", "cmd-f"),
        ("grid::InsertRow", "cmd-i"),
        ("grid::DuplicateRow", "cmd-d"),
        ("grid::DeleteRow", "backspace"),
        ("grid::SetNull", "cmd-backspace"),
        ("workspace::ShowData", "cmd-["),
        ("workspace::ShowStructure", "cmd-]"),
        ("input::ShowCompletions", "ctrl-space"),
        ("input::ShowCompletions", "alt-escape"),
        ("workspace::ToggleRowDetail", "cmd-alt-r"),
        ("workspace::ToggleQueryLog", "cmd-shift-l"),
        ("workspace::ShowHistory", "cmd-y"),
        ("workspace::SaveQuery", "cmd-shift-s"),
        ("workspace::FormatSql", "cmd-alt-f"),
        ("workspace::ExplainStatement", "cmd-alt-e"),
        ("workspace::CloseTab", "cmd-w"),
        ("workspace::NextTab", "ctrl-tab"),
        ("workspace::PreviousTab", "ctrl-shift-tab"),
        ("settings::OpenSettings", "cmd-,"),
        ("workspace::Export", "cmd-shift-e"),
        ("app::Quit", "cmd-q"),
    ];
    fn walk(m: &Menu, out: &mut Vec<String>) {
        for i in &m.items {
            match i {
                MenuItem::Action { action, .. } => out.push(action.name().to_string()),
                MenuItem::Submenu(sub) => walk(sub, out),
                _ => {}
            }
        }
    }
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        let mut in_menus = Vec::new();
        for m in rt_app::shell::menus::menus() {
            walk(&m, &mut in_menus);
        }
        let ours: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|n| OURS.iter().any(|p| n.starts_with(p)))
            .collect();
        assert!(ours.len() > 100, "{}", ours.len());
        let exempt: Vec<&str> = rt_app::shell::menus::NOT_IN_MENUS
            .iter()
            .map(|(n, _)| *n)
            .collect();
        for name in &ours {
            assert!(
                in_menus.iter().any(|m| m == name) || exempt.contains(name),
                "{name}: no menu item and no reason"
            );
        }
        for name in &exempt {
            assert!(ours.contains(name), "{name}: listed, but no such action");
            assert!(
                !in_menus.iter().any(|m| m == name),
                "{name}: in a menu and exempt"
            );
        }
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        for (name, keys) in TABLE {
            let want = gpui_kit::KeyBinding::new(keys, rt_app::shell::actions::Quit, None);
            let n = keymap
                .bindings()
                .filter(|b| b.action().name() == *name && b.keystrokes() == want.keystrokes())
                .count();
            assert!(n >= 1, "{name} isn't bound to {keys}");
        }
        // One action per key per context, among ours.
        let mut seen: std::collections::HashMap<(String, String), String> = Default::default();
        for b in keymap.bindings() {
            let name = b.action().name();
            if !OURS.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let key = (
                format!("{:?}", b.keystrokes()),
                format!("{:?}", b.predicate()),
            );
            if let Some(other) = seen.insert(key.clone(), name.to_string()) {
                assert_eq!(other, name, "{key:?} is bound to both");
            }
        }
    });
    Vec::new()
}
