//! The Overview tab on a real database: the map of a small shop schema
//! (keys, a cascade, a view, an unlinked table), selection, join paths
//! and their SQL, the Objects list with definitions and Search code, a
//! function tab; on SQLite, and on Postgres 17, MySQL 8.4 and MariaDB
//! 11.4 when they are up, each in a database of its own.

use super::*;

pub(super) fn overview_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::overview::graph::EdgeKind;
    use rt_app::model::workspace::{ObjectKind, State};
    use rt_app::shell::actions::{
        FocusSelected, ForgetSubset, OpenOverview, SaveSubset, SearchCode, ShowObjects, ShowSubset,
        ShowWholeDatabase, ToggleInferredLinks,
    };
    use rt_app::views::workspace::WorkspaceWindow;

    let mut written = Vec::new();
    let mut dbs = vec![rt_testutil::sqlite()];
    dbs.extend(rt_testutil::pg(17));
    dbs.extend(rt_testutil::mysql("8.4"));
    dbs.extend(rt_testutil::mariadb("11.4"));
    for db in dbs {
        let (mut cfg, password) = db.config().unwrap();
        let engine = cfg.engine;
        let pg = engine == Engine::Postgres;
        let mysql = engine == Engine::MySql;
        let name = engine.info().name.to_lowercase();
        let (int, key) = if pg {
            ("int", "int PRIMARY KEY")
        } else {
            ("INTEGER", "INTEGER PRIMARY KEY")
        };
        let tables = format!(
            "CREATE TABLE customers (id {key}, name TEXT);
             CREATE TABLE products (id {key}, sku TEXT);
             CREATE TABLE orders (id {key},
                 customer_id {int} NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
                 status VARCHAR(20));
             CREATE TABLE order_lines (id {key},
                 order_id {int} NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
                 product_id {int} REFERENCES products(id), qty {int});
             CREATE INDEX order_lines_order ON order_lines(order_id);
             CREATE TABLE notes (body TEXT, product_id {int});
             CREATE VIEW open_orders AS
                 SELECT o.id, c.name FROM orders o JOIN customers c ON c.id = o.customer_id
                 WHERE o.status = 'open';
             INSERT INTO customers VALUES (1, 'Ada');
             INSERT INTO orders VALUES (1, 1, 'open');
             INSERT INTO order_lines VALUES (1, 1, NULL, 2), (2, 1, NULL, 3);"
        );
        db.exec(&tables).unwrap();
        // MySQL's inline REFERENCES are ignored: the keys are added after.
        if mysql {
            db.exec_statements(&[
                "ALTER TABLE orders ADD FOREIGN KEY (customer_id) REFERENCES customers(id) ON DELETE CASCADE",
                "ALTER TABLE order_lines ADD FOREIGN KEY (order_id) REFERENCES orders(id) ON DELETE CASCADE",
                "ALTER TABLE order_lines ADD FOREIGN KEY (product_id) REFERENCES products(id)",
                "CREATE TRIGGER orders_touch BEFORE UPDATE ON orders FOR EACH ROW SET NEW.status = 'touched'",
                "CREATE FUNCTION add_one(x INT) RETURNS INT DETERMINISTIC RETURN x + 1",
            ])
            .unwrap();
        } else if pg {
            db.exec(
                "CREATE FUNCTION add_one(x int) RETURNS int LANGUAGE sql AS $$ SELECT x + 1 $$;
                 CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS
                     $$ BEGIN NEW.status := 'touched'; RETURN NEW; END $$;
                 CREATE TRIGGER orders_touch BEFORE UPDATE ON orders
                     FOR EACH ROW EXECUTE FUNCTION touch();",
            )
            .unwrap();
        } else {
            db.exec(
                "CREATE TRIGGER orders_touch AFTER UPDATE ON orders
                     BEGIN UPDATE orders SET status = 'touched' WHERE id = NEW.id AND 0; END;",
            )
            .unwrap();
        }
        cfg.name = format!("overview-{name}");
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

        // The header's Overview button: the map, laid out.
        act(&mut cx, Box::new(OpenOverview));
        wait_for(&mut cx, "the map", &|cx| {
            cx.update(|cx| w.read(cx).overview_map().is_some_and(|(_, ready)| ready))
        });
        let (graph, _) = cx.update(|cx| w.read(cx).overview_map()).unwrap();
        let find = |n: &str| graph.nodes.iter().position(|x| x.name == n);
        for t in ["customers", "orders", "open_orders"] {
            assert!(find(t).is_some(), "{name}: {t} on the map");
        }
        let (c, o) = (find("customers").unwrap(), find("orders").unwrap());
        let key = graph
            .edges
            .iter()
            .find(|e| e.from == o && e.to == c && e.kind == EdgeKind::Foreign)
            .expect("orders → customers");
        assert!(key.cascades() && !key.optional, "{name}: {key:?}");
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.kind == EdgeKind::View && graph.nodes[e.from].name == "open_orders"),
            "{name}: the view's line"
        );
        // It opens fitted, at names up to 150 tables.
        let (scale, _) = cx.update(|cx| w.read(cx).overview_view()).unwrap();
        assert!(scale.is_some(), "{name}: the first frame placed the map");
        if engine == Engine::Sqlite {
            written.extend(shot(&mut cx, handle, "overview-map-middle"));
        }

        // Selecting, then ⇧-selecting: the join.
        in_window(&mut cx, &|w, _, cx| {
            w.overview_select("customers", false, cx);
            w.overview_select("order_lines", true, cx);
        });
        let join = cx.update(|cx| w.read(cx).overview_join()).expect("a join");
        assert!(join.starts_with("SELECT *\nFROM "), "{name}: {join}");
        assert!(
            join.contains("\nJOIN ") && join.contains("customer_id"),
            "{name}: {join}"
        );
        assert_eq!(join.matches("\nJOIN ").count(), 2, "{name}: {join}");
        if engine == Engine::Sqlite {
            in_window(&mut cx, &|w, _, cx| w.overview_zoom(1.0, cx));
            written.extend(shot(&mut cx, handle, "overview-map-near"));
            in_window(&mut cx, &|w, _, cx| w.overview_zoom(0.1, cx));
            written.extend(shot(&mut cx, handle, "overview-map-far"));
        }
        // The whole map saved as a picture, PNG then SVG.
        let dir = std::env::temp_dir().join(format!("rt-map-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, start) in [("map.png", &b"\x89PNG"[..]), ("map.svg", &b"<svg"[..])] {
            let path = dir.join(file);
            in_window(&mut cx, &|w, _, cx| w.save_map_to(path.clone(), cx));
            wait_for(&mut cx, "the saved picture", &|cx| {
                cx.update(|cx| w.read(cx).map_saved())
                    .is_some_and(|n| n.contains(file))
            });
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.starts_with(start), "{name}: {file}");
        }
        std::fs::remove_dir_all(&dir).unwrap();

        // Focus: the selected table and its neighbours only.
        in_window(&mut cx, &|w, _, cx| {
            w.overview_select("customers", false, cx)
        });
        act(&mut cx, Box::new(FocusSelected));
        wait_for(&mut cx, "the focused map", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .overview_map()
                    .is_some_and(|(g, ready)| ready && g.nodes.len() < graph.nodes.len())
            })
        });
        act(&mut cx, Box::new(ShowWholeDatabase));
        wait_for(&mut cx, "the whole map", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .overview_map()
                    .is_some_and(|(g, ready)| ready && g.nodes.len() == graph.nodes.len())
            })
        });
        // The focused part kept as a named subset, then shown again from
        // the whole map.
        act(&mut cx, Box::new(FocusSelected));
        wait_for(&mut cx, "the focused map again", &|cx| {
            cx.update(|cx| w.read(cx).overview_map())
                .is_some_and(|(g, ready)| ready && g.nodes.len() < graph.nodes.len())
        });
        let part = cx
            .update(|cx| w.read(cx).overview_map())
            .map(|(g, _)| g.nodes.len())
            .unwrap();
        in_window(&mut cx, &|w, window, cx| {
            w.overview_subset_name("customers' part", window, cx)
        });
        act(&mut cx, Box::new(SaveSubset));
        assert_eq!(
            cx.update(|cx| w.read(cx).overview_subsets()),
            ["customers' part"],
            "{name}"
        );
        act(&mut cx, Box::new(ShowWholeDatabase));
        wait_for(&mut cx, "the whole map again", &|cx| {
            cx.update(|cx| w.read(cx).overview_map())
                .is_some_and(|(g, ready)| ready && g.nodes.len() == graph.nodes.len())
        });
        act(&mut cx, Box::new(ShowSubset { index: 0 }));
        wait_for(&mut cx, "the subset", &|cx| {
            cx.update(|cx| w.read(cx).overview_map())
                .is_some_and(|(g, ready)| ready && g.nodes.len() == part)
        });
        if engine == Engine::Sqlite {
            written.extend(shot(&mut cx, handle, "overview-subset"));
        }
        act(&mut cx, Box::new(ForgetSubset { index: 0 }));
        wait_for(&mut cx, "the whole map, the subset gone", &|cx| {
            cx.update(|cx| w.read(cx).overview_map())
                .is_some_and(|(g, ready)| ready && g.nodes.len() == graph.nodes.len())
        });
        assert!(cx.update(|cx| w.read(cx).overview_subsets()).is_empty());
        // Inferred links: notes.product_id → products.
        {
            act(&mut cx, Box::new(ToggleInferredLinks));
            wait_for(&mut cx, "inferred links", &|cx| {
                cx.update(|cx| {
                    w.read(cx).overview_map().is_some_and(|(g, ready)| {
                        ready
                            && g.edges.iter().any(|e| {
                                e.kind == EdgeKind::Inferred && g.nodes[e.from].name == "notes"
                            })
                    })
                })
            });
            act(&mut cx, Box::new(ToggleInferredLinks));
        }

        // Objects: the view, the trigger (and the function), each defined.
        act(&mut cx, Box::new(ShowObjects));
        let listed = cx.update(|cx| w.read(cx).overview_objects());
        let mut want = vec!["open_orders", "orders_touch"];
        if engine != Engine::Sqlite {
            want.push("add_one");
        }
        for o in &want {
            assert!(listed.iter().any(|l| l == o), "{name}: {o} in {listed:?}");
        }
        in_window(&mut cx, &|w, window, cx| {
            w.overview_choose("orders_touch", window, cx)
        });
        wait_for(&mut cx, "the trigger's definition", &|cx| {
            cx.update(|cx| w.read(cx).overview_definition().is_some())
        });
        let text = cx
            .update(|cx| w.read(cx).overview_definition())
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(text.contains("orders_touch"), "{name}: {text}");
        if engine == Engine::Sqlite {
            written.extend(shot(&mut cx, handle, "overview-objects"));
        }
        // Search code: every definition read, then searched.
        in_window(&mut cx, &|w, window, cx| {
            w.overview_filter("touched", window, cx)
        });
        act(&mut cx, Box::new(SearchCode));
        wait_for(&mut cx, "the code search", &|cx| {
            cx.update(|cx| w.read(cx).overview_found().is_some())
        });
        let found = cx.update(|cx| w.read(cx).overview_found()).unwrap();
        let trigger_or_function = if pg { "touch" } else { "orders_touch" };
        assert!(
            found.iter().any(|(o, _)| o == trigger_or_function),
            "{name}: {found:?}"
        );

        // Following keys from the grid: an order's customer, by the link
        // in its customer_id cell; then, in row detail, the orders that
        // point at that customer, counted and followed back.
        use rt_app::shell::actions::{FollowKey, FollowReference};
        let schema = pg.then(|| "public".to_string());
        let page = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(k, _, d)| Some((k, d?)))
        };
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "orders", cx)
        });
        wait_for(&mut cx, "orders' linked rows", &|cx| {
            page(cx).is_some_and(|(_, d)| d.rows.len() == 1 && d.columns.iter().any(|c| c.link))
        });
        let (_, data) = page(&mut cx).unwrap();
        let linked: Vec<&str> = data
            .columns
            .iter()
            .filter(|c| c.link)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(linked, ["customer_id"], "{name}");
        let column = data
            .columns
            .iter()
            .position(|c| c.name == "customer_id")
            .unwrap();
        in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
        act(&mut cx, Box::new(FollowKey { row: 0, column }));
        wait_for(&mut cx, "the order's customer", &|cx| {
            page(cx).is_some_and(|(k, d)| k.ends_with("customers") && d.rows.len() == 1)
        });
        let filtered = cx.update(|cx| w.read(cx).browsing_filters());
        assert_eq!(filtered, [("id".to_string(), "1".to_string())], "{name}");
        cx.update(|cx| w.update(cx, |w, cx| w.set_row_detail(true, Some((0, 0)), cx)));
        wait_for(&mut cx, "the counted references", &|cx| {
            cx.update(|cx| w.read(cx).referenced_by()) == ["orders: 1"]
        });
        if engine == Engine::Sqlite {
            written.extend(shot(&mut cx, handle, "overview-referenced-by"));
        }
        in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
        act(&mut cx, Box::new(FollowReference { line: 0 }));
        wait_for(&mut cx, "the customer's orders", &|cx| {
            page(cx).is_some_and(|(k, d)| k.ends_with("orders") && d.rows.len() == 1)
        });
        let filtered = cx.update(|cx| w.read(cx).browsing_filters());
        assert_eq!(
            filtered,
            [("customer_id".to_string(), "1".to_string())],
            "{name}"
        );
        cx.update(|cx| w.update(cx, |w, cx| w.set_row_detail(false, None, cx)));

        // Deleting a customer: the review sheet names the trigger-free
        // table's cascades, counted.
        use rt_app::shell::actions::{Cancel, IssueRevision};
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "customers", cx)
        });
        wait_for(&mut cx, "customers' rows", &|cx| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(_, _, d)| d)
                .is_some_and(|d| d.rows.len() == 1)
        });
        wait_for(&mut cx, "an editable grid", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .active_grid()
                    .is_some_and(|g| g.read(cx).delegate().editable().is_some())
            })
        });
        cx.update(|cx| {
            let g = w.read(cx).active_grid().unwrap();
            g.update(cx, |s, _| {
                s.delegate_mut().selection_mut().click_row(0, false);
                s.delegate_mut().delete_rows();
            });
        });
        in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the counted notes", &|cx| {
            cx.update(|cx| w.read(cx).confirming().is_some())
                && cx.update(|cx| {
                    let n = w.read(cx).review_notes();
                    n.len() == 2 && !n.iter().any(|n| n.contains("counting"))
                })
        });
        let notes = cx.update(|cx| w.read(cx).review_notes());
        assert_eq!(
            notes,
            [
                "Also deletes 1 row of orders (on delete cascade).",
                "Also deletes 2 rows of order_lines (on delete cascade, through orders).",
            ],
            "{name}"
        );
        if engine == Engine::Sqlite {
            written.extend(shot(&mut cx, handle, "overview-review-notes"));
        }
        act(&mut cx, Box::new(Cancel));
        // Deleting an order: its lines go with it.
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "orders", cx)
        });
        wait_for(&mut cx, "orders' rows", &|cx| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(_, _, d)| d)
                .is_some_and(|d| d.rows.len() == 1)
        });
        wait_for(&mut cx, "an editable grid", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .active_grid()
                    .is_some_and(|g| g.read(cx).delegate().editable().is_some())
            })
        });
        cx.update(|cx| {
            let g = w.read(cx).active_grid().unwrap();
            g.update(cx, |s, _| {
                s.delegate_mut().selection_mut().click_row(0, false);
                s.delegate_mut().delete_rows();
            });
        });
        in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the trigger note", &|cx| {
            cx.update(|cx| w.read(cx).confirming().is_some())
                && cx.update(|cx| !w.read(cx).review_notes().is_empty())
        });
        let notes = cx.update(|cx| w.read(cx).review_notes());
        assert!(
            notes.iter().any(|n| n.contains("order_lines")),
            "{name}: {notes:?}"
        );
        act(&mut cx, Box::new(Cancel));

        // A function opens on its definition.
        if engine != Engine::Sqlite {
            in_window(&mut cx, &|w, _, cx| {
                w.open_object(
                    ObjectKind::Function,
                    pg.then(|| "public".to_string()),
                    "add_one",
                    cx,
                )
            });
            wait_for(&mut cx, "the function's definition", &|cx| {
                cx.update(|cx| w.read(cx).function_definition().is_some())
            });
            let text = cx
                .update(|cx| w.read(cx).function_definition())
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(text.contains("add_one"), "{name}: {text}");
        }
        // Its windows close before the database goes.
        drop(cx);
        drop(db);
        println!("overview-flow: {name} ok");
    }
    written
}
