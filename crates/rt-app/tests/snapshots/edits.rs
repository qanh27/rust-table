//! Writes: transactions, the safety gate's sheets, editing rows.

use super::*;

/// `BEGIN; UPDATE …` in a SQL tab, then closing the tab asks about the open
/// transaction. Cancel keeps the tab and its transaction; Roll back closes
/// it and the row is as before; Commit closes it and the change stays. On
/// SQLite, Postgres 17 and MySQL 8.4.
pub(super) fn transaction_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{Activity, ObjectKind, State};
    use rt_app::shell::actions::{Cancel, CloseTab, Confirm, RollBack};
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-tx-{}", std::process::id()));
    let configs = flow_configs(&dir, "transaction-flow", SafeMode::Off);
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
    let mut shots = Vec::new();
    for (mut cfg, password) in configs {
        let engine = cfg.engine;
        cfg.id = ConnectionId::new();
        cfg.name = format!("tx-{}", engine.info().name);
        cx.update(|cx| {
            if let Some(password) = &password {
                cx.global::<Backend>().secrets.clone().unwrap().hold(
                    cfg.id,
                    rt_service::SecretFor::Database,
                    rt_core::Secret::new(password.clone()),
                );
            }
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
        wait_for(&mut cx, "the connection", &|cx| {
            matches!(current(cx).state, State::Connected { .. })
        });
        let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_action(action, cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        let seen = cx.update(|cx| {
            let log = cx.global::<Backend>().service.log_since(0);
            log.last().map_or(0, |e| e.seq)
        });
        // Runs `sql` in the current tab; the rows it affected.
        let run = |cx: &mut HeadlessAppContext, sql: &str| -> Option<u64> {
            let sql = sql.to_string();
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.run(&sql, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            wait_for(cx, &sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            let a = current(cx).activity().clone();
            assert!(
                matches!(a, Activity::Done { .. }),
                "{engine:?} {sql}: {a:?}"
            );
            cx.update(|cx| {
                let log = cx.global::<Backend>().service.log_since(seen);
                log.into_iter().rev().find(|e| e.sql == sql)?.affected
            })
        };
        let open = |cx: &mut HeadlessAppContext, name: &str| {
            cx.update_window(handle, |_, _, cx| {
                w.update(cx, |w, cx| w.open_object(ObjectKind::Sql, None, name, cx))
            })
            .unwrap();
        };
        let ending = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).ending());
        let in_tx = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).in_transaction());
        let tabs = |cx: &mut HeadlessAppContext| current(cx).tabs.len();
        let t = if engine == Engine::MySql {
            "rt_ws_tx.rt_tx"
        } else {
            "rt_tx"
        };
        open(&mut cx, "setup");
        if engine == Engine::MySql {
            run(&mut cx, "CREATE DATABASE IF NOT EXISTS rt_ws_tx");
        }
        run(&mut cx, &format!("DROP TABLE IF EXISTS {t}"));
        run(
            &mut cx,
            &format!("CREATE TABLE {t} (id INT PRIMARY KEY, name VARCHAR(10))"),
        );
        run(
            &mut cx,
            &format!("INSERT INTO {t} (id, name) VALUES (1, 'a')"),
        );
        act(&mut cx, Box::new(CloseTab));
        assert_eq!(ending(&mut cx), None, "no transaction: no sheet");
        assert_eq!(tabs(&mut cx), 0);

        // Roll back.
        open(&mut cx, "q");
        run(&mut cx, "BEGIN");
        assert!(in_tx(&mut cx), "{engine:?}");
        if engine == Engine::Sqlite {
            // The title block's TRANSACTION cell.
            shots.extend(shot(&mut cx, handle, "transaction-open"));
        }
        run(&mut cx, &format!("UPDATE {t} SET name = 'b'"));
        act(&mut cx, Box::new(CloseTab));
        assert_eq!(ending(&mut cx), Some(vec!["q".to_string()]), "{engine:?}");
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "transaction-sheet-film"));
        }
        act(&mut cx, Box::new(Cancel));
        assert_eq!(ending(&mut cx), None);
        assert_eq!(tabs(&mut cx), 1, "Cancel keeps the tab");
        assert!(in_tx(&mut cx), "and its transaction");
        act(&mut cx, Box::new(CloseTab));
        act(&mut cx, Box::new(RollBack));
        wait_for(&mut cx, "the roll back", &|cx| tabs(cx) == 0);
        assert_eq!(ending(&mut cx), None);
        open(&mut cx, "check");
        assert_eq!(
            run(
                &mut cx,
                &format!("UPDATE {t} SET name = 'c' WHERE name = 'a'")
            ),
            Some(1),
            "{engine:?}: rolled back"
        );

        // Commit.
        open(&mut cx, "q2");
        run(&mut cx, "BEGIN");
        run(&mut cx, &format!("UPDATE {t} SET name = 'd'"));
        act(&mut cx, Box::new(CloseTab));
        assert!(ending(&mut cx).is_some(), "{engine:?}");
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the commit", &|cx| tabs(cx) == 1);
        // The other tab holds no transaction: it closes without asking.
        open(&mut cx, "check2");
        assert_eq!(
            run(&mut cx, &format!("DELETE FROM {t} WHERE name = 'd'")),
            Some(1),
            "{engine:?}: committed"
        );
        // The server ends a session holding a transaction: the tab's
        // TRANSACTION cell clears and its next statement says the
        // transaction was lost.
        if engine == Engine::Postgres {
            // Runs `text` from the current tab's editor, as Run does.
            let typed = |cx: &mut HeadlessAppContext, text: &str| {
                let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
                let text = text.to_string();
                cx.update_window(handle, |_, window, cx| {
                    editor.update(cx, |e, cx| {
                        e.set_value(text, window, cx);
                        e.focus(window, cx);
                    })
                })
                .unwrap();
                act(cx, Box::new(rt_app::shell::actions::RunStatement));
                wait_for(cx, "the statement", &|cx| {
                    !matches!(current(cx).activity().clone(), Activity::Running { .. })
                });
            };
            open(&mut cx, "lost");
            typed(&mut cx, "BEGIN");
            typed(&mut cx, "SELECT 'rt-lost-tx-marker'");
            assert!(in_tx(&mut cx));
            open(&mut cx, "killer");
            typed(
                &mut cx,
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE query = 'SELECT ''rt-lost-tx-marker''' AND pid <> pg_backend_pid()",
            );
            act(&mut cx, Box::new(rt_app::shell::actions::PreviousTab));
            let name = current(&mut cx).current_tab().map(|t| t.name.clone());
            assert_eq!(name.as_deref(), Some("lost"));
            typed(&mut cx, "SELECT 1");
            assert!(!in_tx(&mut cx), "the transaction is gone");
            let messages = cx.update(|cx| w.read(cx).run_messages());
            assert!(
                messages
                    .iter()
                    .any(|m| m.contains("with a transaction open")),
                "{messages:?}"
            );
            act(&mut cx, Box::new(CloseTab));
            assert_eq!(ending(&mut cx), None, "nothing left to commit or roll back");
            act(&mut cx, Box::new(CloseTab));
        }
        let cleanup = if engine == Engine::MySql {
            "DROP DATABASE rt_ws_tx".to_string()
        } else {
            format!("DROP TABLE {t}")
        };
        run(&mut cx, &cleanup);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// query log records it. On SQLite, Postgres 17 and MySQL 8.4.
pub(super) fn confirm_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{Activity, ObjectKind, State};
    use rt_app::shell::actions::{Cancel, CloseTab, Confirm, DropObject, Refresh, TruncateTable};
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-confirm-{}", std::process::id()));
    let configs = flow_configs(&dir, "confirm-flow", SafeMode::ConfirmWrites);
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
    let mut shots = Vec::new();
    for (mut cfg, password) in configs {
        let engine = cfg.engine;
        cfg.id = ConnectionId::new();
        cfg.name = format!("confirm-{}", engine.info().name);
        cx.update(|cx| {
            if let Some(password) = &password {
                cx.global::<Backend>().secrets.clone().unwrap().hold(
                    cfg.id,
                    rt_service::SecretFor::Database,
                    rt_core::Secret::new(password.clone()),
                );
            }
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
        wait_for(&mut cx, "the connection", &|cx| {
            matches!(current(cx).state, State::Connected { .. })
        });
        let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_action(action, cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        let asked = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).confirming());
        // This connection's entries only: the log is the app's.
        let seen = cx.update(|cx| {
            let log = cx.global::<Backend>().service.log_since(0);
            log.last().map_or(0, |e| e.seq)
        });
        let log = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| {
                cx.global::<Backend>()
                    .service
                    .log_since(seen)
                    .into_iter()
                    .filter(|e| !e.internal)
                    .collect::<Vec<_>>()
            })
        };
        // Runs `sql`; the sheet shows exactly it; `run` answers it.
        let submit = |cx: &mut HeadlessAppContext, sql: &str, run: bool| -> Activity {
            let sql = sql.to_string();
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.run(&sql, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            wait_for(cx, "the sheet", &|cx| asked(cx).is_some());
            assert_eq!(asked(cx), Some(vec![sql.clone()]), "{engine:?}");
            // Nothing is sent while the sheet waits: no clock.
            assert!(
                matches!(
                    current(cx).activity().clone(),
                    Activity::Running {
                        phase: rt_app::model::workspace::Phase::Asking,
                        ..
                    }
                ),
                "{engine:?}: {sql}"
            );
            act(
                cx,
                if run {
                    Box::new(Confirm)
                } else {
                    Box::new(Cancel)
                },
            );
            assert_eq!(asked(cx), None, "the sheet closes");
            wait_for(cx, &sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            current(cx).activity().clone()
        };
        cx.update_window(handle, |_, _, cx| {
            w.update(cx, |w, cx| w.open_object(ObjectKind::Sql, None, "q", cx))
        })
        .unwrap();
        let t = if engine == Engine::MySql {
            "rt_ws_confirm.rt_confirm"
        } else {
            "rt_confirm"
        };
        let mut setup = Vec::new();
        if engine == Engine::MySql {
            setup.push("CREATE DATABASE IF NOT EXISTS rt_ws_confirm".to_string());
        }
        setup.push(format!("DROP TABLE IF EXISTS {t}"));
        setup.push(format!("CREATE TABLE {t} (id INT PRIMARY KEY)"));
        setup.push(format!("INSERT INTO {t} (id) VALUES (1), (2)"));
        for sql in &setup {
            let a = submit(&mut cx, sql, true);
            assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
        }
        // Analyze runs a read to time it: asked about, saying so.
        let d = current(&mut cx).dialect().unwrap();
        if let Some(sql) = rt_sql::classify::analyze_statement(&d, &format!("SELECT id FROM {t}")) {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.run(&sql, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            wait_for(&mut cx, "the sheet", &|cx| asked(cx).is_some());
            let note = cx
                .update(|cx| w.read(cx).confirm_note())
                .unwrap_or_default();
            assert!(note.contains("time each step"), "{engine:?}: {note}");
            act(&mut cx, Box::new(Cancel));
            wait_for(&mut cx, "the cancel", &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
        }
        let delete = format!("DELETE FROM {t} WHERE id = 1");
        if engine == Engine::Sqlite {
            // The sheet, over the SQL tab.
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.run(&delete, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            wait_for(&mut cx, "the sheet", &|cx| asked(cx).is_some());
            shots.extend(shot(&mut cx, handle, "confirm-sheet-film"));
            act(&mut cx, Box::new(Cancel));
            wait_for(&mut cx, "the cancel", &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
        } else {
            submit(&mut cx, &delete, false);
        }
        // Answered at the sheet: nothing ran, so no time (it once
        // read "Cancelled after 0 ms").
        assert!(
            matches!(
                current(&mut cx).activity().clone(),
                Activity::Cancelled { took: None }
            ),
            "{engine:?}: {:?}",
            current(&mut cx).activity().clone()
        );
        if engine == Engine::Sqlite {
            // Run from the editor and cancelled at the sheet: its Messages
            // line and the summary carry no time either.
            let e = cx.update(|cx| w.read(cx).editor()).unwrap();
            let text = delete.clone();
            cx.update_window(handle, |_, window, cx| {
                e.update(cx, |e, cx| e.set_value(text, window, cx))
            })
            .unwrap();
            act(&mut cx, Box::new(rt_app::shell::actions::RunStatement));
            wait_for(&mut cx, "the editor's sheet", &|cx| asked(cx).is_some());
            act(&mut cx, Box::new(Cancel));
            wait_for(&mut cx, "the editor's cancel", &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            assert_eq!(
                cx.update(|cx| w.read(cx).run_messages()),
                [format!("{delete} — Cancelled")]
            );
            assert_eq!(
                cx.update(|cx| w.read(cx).run_summary()).as_deref(),
                Some("1 statement")
            );
            assert!(!log(&mut cx).iter().any(|e| e.sql == delete));
        }
        assert!(
            !log(&mut cx).iter().any(|e| e.sql == delete),
            "{engine:?}: a cancelled statement was sent"
        );
        // One sheet at a time: a question raised while the
        // picker is up waits behind it, then comes up as the picker
        // closes; while it is up, ⌘P opens nothing.
        let picker =
            |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).picker_rows().is_some());
        let open_picker = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.open_picker_named(true, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        open_picker(&mut cx);
        assert!(picker(&mut cx), "{engine:?}: the picker");
        cx.update_window(handle, |_, window, cx| {
            w.update(cx, |w, cx| w.run(&delete, window, cx))
        })
        .unwrap();
        wait_for(&mut cx, "the question to wait", &|cx| {
            matches!(
                current(cx).activity().clone(),
                Activity::Running {
                    phase: rt_app::model::workspace::Phase::Asking,
                    ..
                }
            )
        });
        assert_eq!(
            asked(&mut cx),
            None,
            "{engine:?}: it waits behind the picker"
        );
        assert!(picker(&mut cx), "{engine:?}: the picker stays");
        act(&mut cx, Box::new(Cancel));
        wait_for(&mut cx, "the question", &|cx| asked(cx).is_some());
        assert!(!picker(&mut cx), "{engine:?}: the picker closed");
        assert_eq!(asked(&mut cx), Some(vec![delete.clone()]), "{engine:?}");
        open_picker(&mut cx);
        assert!(!picker(&mut cx), "{engine:?}: no picker over the question");
        act(&mut cx, Box::new(Cancel));
        wait_for(&mut cx, "the cancel", &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert!(
            !log(&mut cx).iter().any(|e| e.sql == delete),
            "{engine:?}: a cancelled statement was sent"
        );
        // Closing the tab while its question is up:
        // the job is cancelled with the session, its sheet goes, and the
        // statement is never sent.
        cx.update_window(handle, |_, window, cx| {
            w.update(cx, |w, cx| w.run(&delete, window, cx))
        })
        .unwrap();
        wait_for(&mut cx, "the question", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(CloseTab));
        wait_for(&mut cx, "its sheet to go with the tab", &|cx| {
            asked(cx).is_none()
        });
        assert!(
            !log(&mut cx).iter().any(|e| e.sql == delete),
            "{engine:?}: a closed tab's statement was sent"
        );
        cx.update_window(handle, |_, _, cx| {
            w.update(cx, |w, cx| w.open_object(ObjectKind::Sql, None, "q", cx))
        })
        .unwrap();
        // Run: the row is still there to delete, and the log has the
        // statement the sheet showed.
        let a = submit(&mut cx, &delete, true);
        assert!(matches!(a, Activity::Done { .. }), "{a:?}");
        let sent: Vec<_> = log(&mut cx)
            .into_iter()
            .filter(|e| e.sql == delete)
            .collect();
        assert_eq!(sent.len(), 1, "{engine:?}");
        assert_eq!(
            sent[0].affected,
            Some(1),
            "{engine:?}: the row was still there"
        );
        // Truncate and drop from the sidebar. This production
        // connection under Confirm writes asks for the name.
        let q = |name: &str| {
            if engine == Engine::MySql {
                format!("rt_ws_confirm.{name}")
            } else {
                name.to_string()
            }
        };
        for sql in [
            format!("DROP TABLE IF EXISTS {}", q("rt_child")),
            format!("DROP TABLE IF EXISTS {}", q("rt_parent")),
            format!("DROP TABLE IF EXISTS {}", q("rt_gone")),
            format!("CREATE TABLE {} (id INT PRIMARY KEY)", q("rt_gone")),
            format!("INSERT INTO {} (id) VALUES (1), (2)", q("rt_gone")),
            format!("CREATE TABLE {} (id INT PRIMARY KEY)", q("rt_parent")),
            format!(
                "CREATE TABLE {} (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES {} (id))",
                q("rt_child"),
                q("rt_parent")
            ),
        ] {
            let a = submit(&mut cx, &sql, true);
            assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
        }
        let in_window = |cx: &mut HeadlessAppContext,
                         f: &dyn Fn(
            &mut WorkspaceWindow,
            &mut gpui_kit::Window,
            &mut gpui_kit::Context<WorkspaceWindow>,
        )| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| f(w, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        if engine == Engine::MySql {
            in_window(&mut cx, &|w, window, cx| {
                w.open_picker_named(false, window, cx)
            });
            wait_for(&mut cx, "the databases", &|cx| {
                cx.update(|cx| w.read(cx).picker_rows())
                    .is_some_and(|rows| rows.iter().any(|r| r == "rt_ws_confirm"))
            });
            in_window(&mut cx, &|w, window, cx| {
                w.picker_filter("rt_ws_confirm", window, cx);
                w.choose(window, cx);
            });
        } else {
            act(&mut cx, Box::new(Refresh));
        }
        let listed = |cx: &mut HeadlessAppContext, name: &str| {
            let c = current(cx);
            c.catalog.objects().iter().any(|o| o.name == name)
        };
        wait_for(&mut cx, "rt_gone in the list", &|cx| listed(cx, "rt_gone"));
        let schema = (engine == Engine::Postgres).then(|| "public".to_string());
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_gone", cx)
        });
        let rows = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(_, _, d)| d)
                .map(|d| d.rows.len())
        };
        wait_for(&mut cx, "rt_gone's rows", &|cx| rows(cx) == Some(2));
        let typed = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).typed_name());
        // Asks for `name`'s truncate or drop: Run does nothing until the
        // name is typed exactly.
        let named = |cx: &mut HeadlessAppContext, name: &str, op: Box<dyn gpui_kit::Action>| {
            let name = name.to_string();
            in_window(cx, &|w, window, cx| {
                w.select_object(&name, cx);
                w.focus_sidebar(window, cx);
            });
            act(cx, op);
            wait_for(cx, "the sheet", &|cx| asked(cx).is_some());
            let statements = asked(cx).unwrap();
            assert_eq!(statements.len(), 1);
            assert!(statements[0].contains(&name), "{statements:?}");
            assert_eq!(typed(cx).as_deref(), Some(name.as_str()), "{engine:?}");
            for wrong in ["", &name[..name.len() - 1]] {
                let wrong = wrong.to_string();
                in_window(cx, &|w, window, cx| w.type_name(&wrong, window, cx));
                act(cx, Box::new(Confirm));
                assert!(asked(cx).is_some(), "{engine:?}: ran with {wrong:?} typed");
            }
            in_window(cx, &|w, window, cx| w.type_name(&name, window, cx));
            statements[0].clone()
        };
        let truncate = named(&mut cx, "rt_gone", Box::new(TruncateTable));
        let want = if engine == Engine::Sqlite {
            "DELETE FROM"
        } else {
            "TRUNCATE TABLE"
        };
        assert!(truncate.starts_with(want), "{truncate}");
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "drop-typed-film"));
        }
        assert!(
            !log(&mut cx).iter().any(|e| e.sql == truncate),
            "sent before Run"
        );
        act(&mut cx, Box::new(Confirm));
        assert_eq!(asked(&mut cx), None);
        // The open page is read again: empty.
        wait_for(&mut cx, "the page emptied", &|cx| rows(cx) == Some(0));
        let sent: Vec<_> = log(&mut cx)
            .into_iter()
            .filter(|e| e.sql == truncate)
            .collect();
        assert_eq!(sent.len(), 1, "{engine:?}");
        assert!(sent[0].error.is_none(), "{:?}", sent[0].error);
        // Drop, cancelled: nothing sent, still listed.
        in_window(&mut cx, &|w, window, cx| {
            w.select_object("rt_gone", cx);
            w.focus_sidebar(window, cx);
        });
        act(&mut cx, Box::new(DropObject));
        wait_for(&mut cx, "the sheet", &|cx| asked(cx).is_some());
        let drop = asked(&mut cx).unwrap()[0].clone();
        assert!(drop.starts_with("DROP TABLE"), "{drop}");
        act(&mut cx, Box::new(Cancel));
        assert_eq!(asked(&mut cx), None);
        assert!(
            !log(&mut cx).iter().any(|e| e.sql == drop),
            "a cancelled drop was sent"
        );
        // Drop: its tab closes and the list is read again.
        named(&mut cx, "rt_gone", Box::new(DropObject));
        act(&mut cx, Box::new(Confirm));
        // The list read again: rt_parent back, rt_gone not.
        wait_for(&mut cx, "rt_gone gone from the list", &|cx| {
            !listed(cx, "rt_gone") && listed(cx, "rt_parent")
        });
        assert!(
            !current(&mut cx).tabs.iter().any(|t| t.name == "rt_gone"),
            "{engine:?}: the dropped table's tab stays"
        );
        // A truncate the server refuses (a foreign key points at it;
        // SQLite doesn't enforce them by default): the notice says why.
        if engine != Engine::Sqlite {
            named(&mut cx, "rt_parent", Box::new(TruncateTable));
            act(&mut cx, Box::new(Confirm));
            let failed = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).failure());
            wait_for(&mut cx, "the failure notice", &|cx| failed(cx).is_some());
            let (title, _) = failed(&mut cx).unwrap();
            assert_eq!(title, "Couldn't truncate rt_parent");
            if engine == Engine::Postgres {
                shots.extend(shot(&mut cx, handle, "destroy-failed-film"));
            }
            act(&mut cx, Box::new(Cancel));
            assert!(failed(&mut cx).is_none(), "OK closes it");
            assert!(listed(&mut cx, "rt_parent"));
        }
        for sql in [
            format!("DROP TABLE {}", q("rt_child")),
            format!("DROP TABLE {}", q("rt_parent")),
        ] {
            submit(&mut cx, &sql, true);
        }
        // The SQL tab again, for the cleanup.
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "q", cx)
        });
        let cleanup = if engine == Engine::MySql {
            "DROP DATABASE rt_ws_confirm".to_string()
        } else {
            format!("DROP TABLE {t}")
        };
        submit(&mut cx, &cleanup, true);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// The cell editor on a real grid, driven by keys and clicks (the
/// rules behind it are tested in `cell_edit`; per engine in `cell_edits`).
pub(super) fn edit_flow() -> Vec<PathBuf> {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, point};
    use rt_app::components::data_grid::{self, DataGrid, Opened};
    use rt_core::Value;

    let mut shots = Vec::new();
    let mut cx = headless(Appearance::Film);
    let handle = cx
        .update(|cx| {
            views::open_window("edit", cx, None, move |window, cx| {
                // `orders` with a JSON column; `notes` narrowed so
                // it shows.
                let mut page = orders_page(20);
                let json = rt_core::ColumnType {
                    engine_name: "jsonb".into(),
                    category: rt_core::TypeCategory::Json,
                };
                page.columns
                    .push(rt_app::model::grid::GridColumn::from_meta(
                        &rt_core::ColumnMeta {
                            name: "meta".into(),
                            ty: json.clone(),
                            origin: None,
                            nullable: None,
                        },
                        false,
                    ));
                for row in &mut page.rows {
                    row.push(Value::text("{\"rush\": true}"));
                }
                let layout = rt_app::model::grid::Layout {
                    widths: [("notes".to_string(), 240.)].into(),
                    ..Default::default()
                };
                let table = DataGrid::state(page, layout, None, window, cx);
                let mut schema = orders_schema();
                let bytea = rt_core::ColumnType {
                    engine_name: "bytea".into(),
                    category: rt_core::TypeCategory::Binary,
                };
                for (name, ty) in [("label", bytea), ("meta", json)] {
                    schema.columns.push(rt_core::Column {
                        name: name.into(),
                        ty,
                        nullable: true,
                        default: None,
                        identity: None,
                        generated: false,
                        comment: None,
                        enum_labels: Vec::new(),
                    });
                }
                let columns = table
                    .read(cx)
                    .delegate()
                    .data()
                    .columns
                    .iter()
                    .map(|c| schema.column(&c.name).cloned())
                    .collect();
                let pg = rt_sql::Dialect::for_server(&rt_core::ServerInfo {
                    product: rt_core::Product::Postgres,
                    version: rt_core::Version::new(17, 0, 0),
                })
                .unwrap();
                data_grid::set_editable(&table, Some(pg), columns, vec![0], cx);
                cx.new(|_| GridShot { table, width: None }).into()
            })
        })
        .unwrap();
    cx.run_until_parked();
    let table = cx
        .update_window(handle, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            main.read(cx)
                .view
                .clone()
                .downcast::<GridShot>()
                .unwrap()
                .read(cx)
                .table
                .clone()
        })
        .unwrap();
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
    // A click (`count` 2: a double-click) in data column `col`, row `row`.
    let click = |cx: &mut HeadlessAppContext, col: usize, row: usize, count: usize| {
        let (left, w) = cx.update(|cx| {
            let t = table.read(cx);
            let w = |i| f32::from(t.col_width(i).unwrap());
            ((0..=col).map(w).sum::<f32>(), w(col + 1))
        });
        let at = point(px(left + w / 2.0), px(30.0 + 26.0 * row as f32 + 13.0));
        for n in 1..=count {
            for e in [
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: n,
                    first_mouse: false,
                }),
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: n,
                }),
            ] {
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.dispatch_event(e, cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        }
    };
    let editor = |cx: &mut HeadlessAppContext| cx.update(|cx| table.read(cx).delegate().editor());
    let active = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let a = table.read(cx).delegate().selection().active;
            (a.row, a.col)
        })
    };
    // What is staged for (row, column).
    let staged = |cx: &mut HeadlessAppContext, row: usize, col: usize| {
        cx.update(|cx| {
            let d = table.read(cx).delegate();
            let loaded = &d.data().rows[row];
            d.changes().unwrap().cell(loaded, col).cloned()
        })
    };
    let t = Value::text;
    // (id, customer, status, total, shipped_at, notes, label, meta)
    let (customer, status, total, shipped, notes, label, meta) = (1, 2, 3, 4, 5, 6, 7);
    let tag = |cx: &mut HeadlessAppContext| cx.update(|cx| table.read(cx).delegate().tag());
    let calendar =
        |cx: &mut HeadlessAppContext| cx.update(|cx| table.read(cx).delegate().calendar());
    let day = |y, m, d| jiff::civil::Date::new(y, m, d).unwrap();

    // ↵ opens the editor with the value selected; typing replaces it;
    // Space types a space; ↵ stages and moves down.
    click(&mut cx, customer, 0, 1);
    keys(&mut cx, "enter");
    assert_eq!(
        editor(&mut cx),
        Some((0, customer, Opened::Line { invalid: false }))
    );
    // ⇧Space too, though the grid binds it (to select the row).
    keys(&mut cx, "a space b shift-space c enter");
    assert_eq!(editor(&mut cx), None);
    assert_eq!(staged(&mut cx, 0, customer), Some(t("a b c")));
    assert_eq!(active(&mut cx), (1, customer), "↵ moves down");
    // A typed character starts the edit with it.
    keys(&mut cx, "x y z enter");
    assert_eq!(staged(&mut cx, 1, customer), Some(t("xyz")));
    // Esc stages nothing and gives the grid its keys back.
    keys(&mut cx, "q escape");
    assert_eq!(
        (editor(&mut cx), staged(&mut cx, 2, customer)),
        (None, None)
    );
    keys(&mut cx, "down");
    assert_eq!(active(&mut cx), (3, customer), "the grid has its keys");
    // ↵ on an unchanged value stages nothing.
    keys(&mut cx, "enter enter");
    assert_eq!(staged(&mut cx, 3, customer), None);

    // Not a number: the editor stays, ring in `err`, until fixed.
    click(&mut cx, total, 0, 1);
    keys(&mut cx, "enter a enter");
    assert_eq!(
        editor(&mut cx),
        Some((0, total, Opened::Line { invalid: true }))
    );
    shots.extend(shot(&mut cx, handle, "edit-not-a-number"));
    keys(&mut cx, "backspace");
    assert_eq!(
        editor(&mut cx),
        Some((0, total, Opened::Line { invalid: false })),
        "typing clears it"
    );
    keys(&mut cx, "1 2 . 5 tab");
    assert_eq!(staged(&mut cx, 0, total), Some(t("12.5")));
    assert_eq!(active(&mut cx), (0, shipped), "Tab moves right");
    click(&mut cx, total, 1, 1);
    keys(&mut cx, "enter 7 shift-tab");
    assert_eq!(staged(&mut cx, 1, total), Some(t("7")));
    assert_eq!(active(&mut cx), (1, status), "⇧Tab moves left");

    // A menu: the current value checked, ↑↓ and ↵ pick; Esc closes it.
    click(&mut cx, status, 0, 1);
    keys(&mut cx, "x");
    assert_eq!(editor(&mut cx), None, "typing doesn't open a menu");
    keys(&mut cx, "enter");
    assert_eq!(
        editor(&mut cx),
        Some((0, status, Opened::Menu { at: 1 })),
        "on `paid`"
    );
    keys(&mut cx, "down");
    shots.extend(shot(&mut cx, handle, "edit-menu"));
    keys(&mut cx, "enter");
    assert_eq!(staged(&mut cx, 0, status), Some(t("shipped")));
    keys(&mut cx, "enter up up up escape");
    assert_eq!(
        (editor(&mut cx), staged(&mut cx, 0, status)),
        (None, Some(t("shipped")))
    );
    // Picking the loaded value again undoes the edit.
    keys(&mut cx, "enter up enter");
    assert_eq!(staged(&mut cx, 0, status), None, "back to `paid`");

    // A double-click edits; cells that can't be edited don't open.
    click(&mut cx, customer, 5, 2);
    assert_eq!(
        editor(&mut cx),
        Some((5, customer, Opened::Line { invalid: false }))
    );
    keys(&mut cx, "escape");
    click(&mut cx, notes, 4, 1);
    keys(&mut cx, "enter");
    assert_eq!(editor(&mut cx), None, "a value cut for the grid");

    // A date edits as text, with a calendar: ⌥↓ opens it on the
    // text's day; arrows move the day, ↵ picks it and keeps the time.
    click(&mut cx, shipped, 0, 1);
    keys(&mut cx, "enter alt-down");
    assert_eq!(calendar(&mut cx), Some(day(2026, 12, 1)));
    keys(&mut cx, "right right down");
    assert_eq!(calendar(&mut cx), Some(day(2026, 12, 10)), "a day, a week");
    keys(&mut cx, "pagedown");
    assert_eq!(calendar(&mut cx), Some(day(2027, 1, 10)), "a month");
    keys(&mut cx, "pageup");
    assert_eq!(calendar(&mut cx), Some(day(2026, 12, 10)));
    shots.extend(shot(&mut cx, handle, "edit-calendar"));
    keys(&mut cx, "enter");
    assert_eq!(
        (calendar(&mut cx), editor(&mut cx)),
        (None, Some((0, shipped, Opened::Line { invalid: false }))),
        "picked: the editor stays to stage"
    );
    keys(&mut cx, "enter");
    assert_eq!(
        staged(&mut cx, 0, shipped),
        Some(t("2026-12-10 09:00:00+13"))
    );
    // Esc closes the calendar, then the editor; text with no date gets
    // the day at midnight.
    click(&mut cx, shipped, 2, 1);
    keys(&mut cx, "enter alt-down");
    let today = calendar(&mut cx).unwrap();
    keys(&mut cx, "escape");
    assert_eq!((calendar(&mut cx), editor(&mut cx).is_some()), (None, true));
    keys(&mut cx, "alt-down enter enter");
    assert_eq!(
        staged(&mut cx, 2, shipped),
        Some(t(&format!("{today} 00:00:00")))
    );

    // JSON edits in the box and stages only JSON, as typed.
    click(&mut cx, meta, 0, 1);
    keys(&mut cx, "enter");
    assert_eq!(
        editor(&mut cx),
        Some((0, meta, Opened::Box { invalid: false }))
    );
    keys(&mut cx, "{ x cmd-enter");
    assert_eq!(
        (editor(&mut cx), tag(&mut cx)),
        (
            Some((0, meta, Opened::Box { invalid: true })),
            Some("Not JSON: line 1, column 2".into())
        )
    );
    shots.extend(shot(&mut cx, handle, "edit-not-json"));
    keys(&mut cx, "backspace");
    assert_eq!(tag(&mut cx), None, "typing clears it");
    keys(&mut cx, "cmd-a [ 1 e 4 0 0 ] cmd-enter");
    assert_eq!(staged(&mut cx, 0, meta), Some(t("[1e400]")));

    // Binary: a menu with the size; typing doesn't open it.
    click(&mut cx, label, 0, 1);
    keys(&mut cx, "x");
    assert_eq!(editor(&mut cx), None);
    keys(&mut cx, "enter");
    assert_eq!(editor(&mut cx), Some((0, label, Opened::Binary { at: 0 })));
    shots.extend(shot(&mut cx, handle, "edit-binary"));
    keys(&mut cx, "down enter");
    assert_eq!(staged(&mut cx, 0, label), Some(Value::Null), "Set NULL");
    // A file's bytes stage; one over 64 MB says so under the cell until
    // the next key.
    let dir = std::env::temp_dir().join(format!("rt-edit-flow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let small = dir.join("small.bin");
    std::fs::write(&small, [1u8, 2, 3]).unwrap();
    let big = dir.join("big.bin");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(rt_app::model::grid::cell_edit::MAX_FILE_BYTES + 1)
        .unwrap();
    // The rows change while the file is read: the
    // bytes go to the row it was chosen on, wherever that is now.
    let order = cx.update(|cx| table.read(cx).delegate().data().clone());
    let set = |cx: &mut HeadlessAppContext, data: data_grid::GridData| {
        cx.update_window(handle, |_, window, cx| {
            data_grid::set_data(&table, data, window, cx)
        })
        .unwrap();
    };
    cx.update(|cx| data_grid::load_file(&table, 1, label, small, cx));
    let mut reversed = order.clone();
    reversed.rows.reverse();
    let moved_to = reversed.rows.len() - 2;
    set(&mut cx, reversed);
    cx.run_until_parked();
    assert_eq!(
        staged(&mut cx, moved_to, label),
        Some(Value::Bytes(vec![1u8, 2, 3].into()))
    );
    assert_eq!(staged(&mut cx, 1, label), None, "not the row now at 1");
    set(&mut cx, order);
    cx.run_until_parked();
    assert_eq!(
        staged(&mut cx, 1, label),
        Some(Value::Bytes(vec![1u8, 2, 3].into()))
    );
    cx.update(|cx| data_grid::load_file(&table, 2, label, big, cx));
    cx.run_until_parked();
    assert_eq!(tag(&mut cx), Some("File is over 64 MB".into()));
    assert_eq!(staged(&mut cx, 2, label), None);
    shots.extend(shot(&mut cx, handle, "edit-file-refused"));
    keys(&mut cx, "down");
    assert_eq!(tag(&mut cx), None);
    std::fs::remove_dir_all(&dir).unwrap();

    // A value with a line break edits in the box: ↵ adds a line, ⌘↵ stages.
    click(&mut cx, notes, 1, 1);
    keys(&mut cx, "enter");
    assert_eq!(
        editor(&mut cx),
        Some((1, notes, Opened::Box { invalid: false }))
    );
    keys(&mut cx, "cmd-right enter x cmd-enter");
    assert_eq!(
        staged(&mut cx, 1, notes),
        Some(t("Leave at depot\nGate code 4412\nx"))
    );
    // A paste with a line break moves the edit into the box, where the
    // selection was; lines are never joined.
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("p\nq".into())));
    click(&mut cx, notes, 0, 1);
    keys(&mut cx, "a b left");
    keys(&mut cx, "cmd-v");
    assert_eq!(
        editor(&mut cx),
        Some((0, notes, Opened::Box { invalid: false }))
    );
    keys(&mut cx, "c cmd-enter");
    assert_eq!(staged(&mut cx, 0, notes), Some(t("ap\nqcb")));

    // Clicking elsewhere stages what was typed.
    click(&mut cx, customer, 6, 1);
    keys(&mut cx, "n e w");
    click(&mut cx, customer, 8, 1);
    assert_eq!(
        (editor(&mut cx), staged(&mut cx, 6, customer)),
        (None, Some(t("new")))
    );
    shots.extend(shot(&mut cx, handle, "edit-staged"));

    // Row actions, by key and by action, on the selection.
    use rt_app::model::grid::Pos;
    use rt_app::shell::actions::{SetDefault, SetEmptyString};
    let act = |cx: &mut HeadlessAppContext, a: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.dispatch_action(a, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    let read = |cx: &mut HeadlessAppContext, f: &dyn Fn(&DataGrid) -> bool| {
        cx.update(|cx| f(table.read(cx).delegate()))
    };
    let value = |cx: &mut HeadlessAppContext, row: usize, col: usize| {
        cx.update(|cx| table.read(cx).delegate().value(row, col).cloned())
    };
    let pick = |cx: &mut HeadlessAppContext, row: usize, col: usize, rows: bool| {
        cx.update(|cx| {
            table.update(cx, |s, cx| {
                let sel = s.delegate_mut().selection_mut();
                if rows {
                    sel.click_row(row, false);
                } else {
                    sel.click_cell(Pos { row, col }, false);
                }
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let count = |cx: &mut HeadlessAppContext| cx.update(|cx| table.read(cx).delegate().row_count());
    // ⌘I: a new row after the 20, every cell DEFAULT, its first active.
    pick(&mut cx, 3, 0, false);
    keys(&mut cx, "cmd-i");
    assert_eq!((count(&mut cx), active(&mut cx)), (21, (20, 0)));
    assert!(read(&mut cx, &|d| d.is_new(20)
        && d.is_default(20, customer)
        && d.is_default(20, 0)));
    // Typing into it stages the value; DEFAULT is left for the rest.
    keys(&mut cx, "right z enter");
    assert_eq!(value(&mut cx, 20, customer), Some(t("z")));
    assert!(read(&mut cx, &|d| !d.is_default(20, customer)
        && d.is_default(20, status)));
    // ⌘⌫: NULL where the column takes it; `customer` is NOT NULL.
    pick(&mut cx, 8, customer, false);
    keys(
        &mut cx,
        "shift-right shift-right shift-right shift-right cmd-backspace",
    );
    assert_eq!(
        (value(&mut cx, 8, customer), value(&mut cx, 8, notes)),
        (
            Some(cx.update(|cx| table.read(cx).delegate().data().rows[8][customer].clone())),
            Some(Value::Null)
        ),
        "only the nullable cells"
    );
    // Set DEFAULT, then Set Empty String: only text takes "".
    pick(&mut cx, 8, total, false);
    act(&mut cx, Box::new(SetDefault));
    assert!(read(&mut cx, &|d| d.is_default(8, total)
        && d.staged(8, total).is_none()));
    act(&mut cx, Box::new(SetEmptyString));
    assert!(
        read(&mut cx, &|d| d.is_default(8, total)),
        "a number takes no empty string"
    );
    pick(&mut cx, 8, notes, false);
    act(&mut cx, Box::new(SetEmptyString));
    assert_eq!(value(&mut cx, 8, notes), Some(t("")));
    // ⌘D: row 9 again, its key left to DEFAULT.
    pick(&mut cx, 9, 0, true);
    keys(&mut cx, "cmd-d");
    assert_eq!(count(&mut cx), 22);
    assert_eq!(value(&mut cx, 21, customer), value(&mut cx, 9, customer));
    assert!(read(&mut cx, &|d| d.is_new(21)
        && d.is_default(21, 0)
        && d.selection().row_selected(21)));
    // ⌫: row 10 marked, then unmarked, then marked; a marked row isn't
    // edited and takes no NULL.
    pick(&mut cx, 10, 0, true);
    keys(&mut cx, "backspace");
    assert!(read(&mut cx, &|d| d.is_deleted(10) && d.all_deleted()));
    keys(&mut cx, "backspace");
    assert!(read(&mut cx, &|d| !d.is_deleted(10)), "restored");
    keys(&mut cx, "backspace");
    pick(&mut cx, 10, notes, false);
    keys(&mut cx, "enter cmd-backspace");
    assert_eq!(editor(&mut cx), None);
    assert!(read(&mut cx, &|d| !d
        .any_fill(rt_app::components::data_grid::Fill::Null)));
    // ⌫ on a new row drops it.
    pick(&mut cx, 21, 0, true);
    keys(&mut cx, "backspace");
    assert_eq!((count(&mut cx), active(&mut cx).0), (21, 20));
    keys(&mut cx, "cmd-d");
    shots.extend(shot(&mut cx, handle, "edit-rows"));
    // SQLite's UPDATE has no DEFAULT: only a new row takes it there.
    cx.update(|cx| {
        let columns = table
            .read(cx)
            .delegate()
            .editable()
            .map(|e| e.columns.clone())
            .unwrap();
        let lite = rt_sql::Dialect::for_server(&rt_core::ServerInfo {
            product: rt_core::Product::Sqlite,
            version: rt_core::Version::new(3, 45, 0),
        })
        .unwrap();
        // A key with no identity: Duplicate Row still leaves it DEFAULT.
        let mut columns: Vec<Option<rt_core::Column>> = columns;
        if let Some(Some(id)) = columns.first_mut() {
            id.identity = None;
        }
        data_grid::set_editable(&table, Some(lite), columns, vec![0], cx);
    });
    pick(&mut cx, 4, 0, true);
    keys(&mut cx, "cmd-d");
    assert!(read(&mut cx, &|d| d.row_count() == 23
        && d.is_default(22, 0)
        && !d.is_default(22, customer)));
    use rt_app::components::data_grid::Fill;
    let fills = cx.update(|cx| {
        let d = table.read(cx).delegate();
        (
            d.can_fill(3, total, Fill::Default),
            d.can_fill(21, total, Fill::Default),
            d.can_fill(3, total, Fill::Null),
        )
    });
    assert_eq!(
        fills,
        (false, true, false),
        "DEFAULT on SQLite: new rows only"
    );
    shots
}
