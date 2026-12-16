//! SQL tabs: running statements and the editor.

use super::*;

/// ⌘↩ in the SQL editor runs the statement at the caret (only that
/// one), or those selected; ⌘⇧↩ runs them all, stopping at a failure. The
/// running statement is marked, and ⌘. in the editor cancels a 60 s sleep,
/// after which the session answers. On SQLite, Postgres 17 and MySQL 8.4.
pub(super) fn run_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{Activity, State};
    use rt_app::shell::actions::NewSqlTab;
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-run-{}", std::process::id()));
    let configs = flow_configs(&dir, "run-flow", SafeMode::Off);
    let mut cx = headless(Appearance::Film);
    let history_dir = dir.join("app");
    let _ = std::fs::remove_dir_all(&history_dir);
    cx.update(|cx| {
        cx.set_global(rt_app::storage::history::History::open(&history_dir).unwrap());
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
        cfg.name = format!("run-{}", engine.info().name);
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
        cx.update_window(handle, |_, window, cx| {
            window.dispatch_action(Box::new(NewSqlTab), cx)
        })
        .unwrap();
        cx.run_until_parked();
        let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
        let seen = cx.update(|cx| {
            let log = cx.global::<Backend>().service.log_since(0);
            log.last().map_or(0, |e| e.seq)
        });
        // The statements sent since the last call.
        let mut mark = seen;
        let mut sent = |cx: &mut HeadlessAppContext| -> Vec<String> {
            cx.update(|cx| {
                let log = cx.global::<Backend>().service.log_since(mark);
                if let Some(e) = log.last() {
                    mark = e.seq;
                }
                log.into_iter()
                    .filter(|e| !e.internal)
                    .map(|e| e.sql)
                    .collect()
            })
        };
        // `text` in the editor, the caret or selection at `at`, then `keys`.
        let run =
            |cx: &mut HeadlessAppContext, text: &str, at: std::ops::Range<usize>, keys: &str| {
                let text = text.to_string();
                cx.update_window(handle, |_, window, cx| {
                    editor.update(cx, |e, cx| {
                        e.set_value(text, window, cx);
                        e.set_selected_range(at, cx);
                        e.focus(window, cx);
                    })
                })
                .unwrap();
                cx.run_until_parked();
                press(cx, handle, &[keys]);
                wait_for(cx, keys, &|cx| {
                    !matches!(current(cx).activity().clone(), Activity::Running { .. })
                });
            };
        let three = "SELECT 1 AS a;\nSELECT 2 AS b;\nSELECT 3 AS c;";
        sent(&mut cx);
        for (i, at) in [3, 18, 33].into_iter().enumerate() {
            run(&mut cx, three, at..at, "cmd-enter");
            let want = format!("SELECT {} AS {}", i + 1, ["a", "b", "c"][i]);
            assert_eq!(sent(&mut cx), [want], "{engine:?}: caret at {at}");
        }
        // Just after a `;`: the statement before it.
        run(&mut cx, three, 14..14, "cmd-enter");
        assert_eq!(sent(&mut cx), ["SELECT 1 AS a"], "{engine:?}");
        // A selection: the statements in it.
        run(&mut cx, three, 0..28, "cmd-enter");
        assert_eq!(
            sent(&mut cx),
            ["SELECT 1 AS a", "SELECT 2 AS b"],
            "{engine:?}"
        );
        // All, in order; a failure stops the rest.
        run(&mut cx, three, 0..0, "cmd-shift-enter");
        assert_eq!(
            sent(&mut cx),
            ["SELECT 1 AS a", "SELECT 2 AS b", "SELECT 3 AS c"],
            "{engine:?}"
        );
        // The toolbar's buttons:
        // Run current is the toolbar's last control, Run all just before it.
        let click = |cx: &mut HeadlessAppContext, x: f32| {
            use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
            let at = gpui_kit::point(px(x), px(63.));
            for e in [
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
            ] {
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.dispatch_event(e, cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
            wait_for(cx, "a click's run", &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
        };
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_value(three, window, cx);
                e.set_selected_range(18..18, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let width = cx
            .update_window(handle, |_, window, _| {
                f32::from(window.viewport_size().width)
            })
            .unwrap();
        click(&mut cx, width - 30.);
        assert_eq!(sent(&mut cx), ["SELECT 2 AS b"], "{engine:?}: Run current");
        click(&mut cx, width - 175.);
        assert_eq!(
            sent(&mut cx),
            ["SELECT 1 AS a", "SELECT 2 AS b", "SELECT 3 AS c"],
            "{engine:?}: Run all"
        );
        run(
            &mut cx,
            "SELECT 1;\nSELECT * FROM rt_nope;\nSELECT 3;",
            0..0,
            "cmd-shift-enter",
        );
        assert_eq!(
            sent(&mut cx),
            ["SELECT 1", "SELECT * FROM rt_nope"],
            "{engine:?}"
        );
        assert!(matches!(
            current(&mut cx).activity().clone(),
            Activity::Failed { .. }
        ));
        let failure = cx.update(|cx| w.read(cx).statement_failure(cx));
        // Postgres names where the unknown table is, so it is underlined;
        // the others give no position.
        let at = (engine == Engine::Postgres).then_some(24..31);
        assert!(
            matches!(&failure, Some((class, Some(_), a)) if class == "The statement failed." && *a == at),
            "{engine:?}: {failure:?}"
        );
        assert_eq!(
            cx.update(|cx| w.read(cx).result_tabs()),
            Some((
                vec!["Result 1 · 1 row".to_string(), "Messages".to_string()],
                None
            )),
            "{engine:?}: a failure shows Messages"
        );

        // ⌘Y lists what the editor ran, newest first, failures
        // included; words find by statement and by connection; ↵ opens the
        // statement in a new SQL tab, not run.
        let act = |cx: &mut HeadlessAppContext, a: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| {
                // Drawn first: an element focused since the last frame is
                // on the action's path.
                window.refresh();
                window.dispatch_action(a, cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        let rows = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).picker_rows());
        let filter = |cx: &mut HeadlessAppContext, text: &str| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.picker_filter(text, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        act(&mut cx, Box::new(rt_app::shell::actions::ShowHistory));
        let all = rows(&mut cx).expect("⌘Y opens the history");
        assert_eq!(
            all[..2],
            ["SELECT * FROM rt_nope".to_string(), "SELECT 1".to_string()],
            "{engine:?}: newest first"
        );
        let name = cfg.name.clone();
        filter(&mut cx, &name);
        assert_eq!(
            rows(&mut cx).map(|r| r.len()),
            Some(15),
            "{engine:?}: this connection's 15 statements (4 from the Run buttons)"
        );
        filter(&mut cx, &format!("RT_NOPE {name}"));
        assert_eq!(
            rows(&mut cx),
            Some(vec!["SELECT * FROM rt_nope".to_string()]),
            "{engine:?}: by text and connection"
        );
        let found = cx.update(|cx| {
            cx.global::<rt_app::storage::history::History>()
                .search(&format!("rt_nope {name}"))
                .unwrap()
        });
        assert!(
            found[0].entry.outcome == rt_app::storage::history::Outcome::Failed
                && found[0].entry.connection == cfg.id
        );
        let before = sent(&mut cx);
        assert!(before.is_empty());
        cx.update_window(handle, |_, window, cx| {
            w.update(cx, |w, cx| w.choose(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(rows(&mut cx), None, "↵ closes the list");
        let opened = cx.update(|cx| w.read(cx).editor()).unwrap();
        assert_ne!(opened, editor, "a new SQL tab");
        assert_eq!(
            cx.update(|cx| opened.read(cx).value().to_string()),
            "SELECT * FROM rt_nope"
        );
        assert!(sent(&mut cx).is_empty(), "{engine:?}: opened, not run");
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        assert_eq!(cx.update(|cx| w.read(cx).editor()), Some(editor.clone()));

        // Saved queries. Save a tab, save again, rename; no tab
        // takes a saved query's name; ⌘P opens one, or brings it forward;
        // delete keeps the tab.
        let tab = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| {
                let c = w.read(cx).workspace().current().unwrap().clone();
                (c.tabs.len(), c.tabs[c.active_tab.unwrap()].name.clone())
            })
        };
        let type_in = |cx: &mut HeadlessAppContext, text: &str| {
            let e = cx.update(|cx| w.read(cx).editor()).unwrap();
            let text = text.to_string();
            cx.update_window(handle, |_, window, cx| {
                e.update(cx, |e, cx| e.set_value(text, window, cx))
            })
            .unwrap();
        };
        let rename = |cx: &mut HeadlessAppContext, name: &str| {
            cx.update(|cx| w.update(cx, |w, cx| w.rename_tab(name, cx)))
        };
        let saved = |cx: &mut HeadlessAppContext| -> Vec<(String, String)> {
            cx.update(|cx| {
                cx.global::<rt_app::storage::history::History>()
                    .saved_queries(cfg.id)
                    .unwrap()
                    .into_iter()
                    .map(|q| (q.name, q.sql))
                    .collect()
            })
        };
        let is_saved = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).is_saved_query(cx));
        let (tabs, _) = tab(&mut cx);
        // A SQL tab shown with Ctrl-Tab gets the caret, as ⌘E's does.
        let editor_focused = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                use gpui_kit::Focusable as _;
                w.read(cx)
                    .editor()
                    .is_some_and(|e| e.read(cx).focus_handle(cx).is_focused(window))
            })
            .unwrap()
        };
        act(&mut cx, Box::new(NewSqlTab));
        let first = tab(&mut cx).1;
        act(&mut cx, Box::new(NewSqlTab));
        act(&mut cx, Box::new(rt_app::shell::actions::PreviousTab));
        assert_eq!(tab(&mut cx).1, first);
        assert!(
            editor_focused(&mut cx),
            "{engine:?}: the shown tab's editor has the caret"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        assert_eq!(tab(&mut cx).0, tabs);
        act(&mut cx, Box::new(NewSqlTab));
        type_in(&mut cx, "SELECT 7");
        assert!(rename(&mut cx, "Scratch/Seven"));
        assert!(!is_saved(&mut cx));
        act(&mut cx, Box::new(rt_app::shell::actions::SaveQuery));
        assert!(is_saved(&mut cx), "{engine:?}: ⌘⇧S saves");
        type_in(&mut cx, "SELECT 8");
        act(&mut cx, Box::new(rt_app::shell::actions::SaveQuery));
        assert!(rename(&mut cx, "Scratch/Eight"));
        assert_eq!(
            saved(&mut cx),
            [("Scratch/Eight".to_string(), "SELECT 8".to_string())],
            "{engine:?}: saved again, then renamed"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        act(&mut cx, Box::new(NewSqlTab));
        assert!(
            !rename(&mut cx, "Scratch/Eight"),
            "a saved query's name isn't taken"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        assert_eq!(tab(&mut cx).0, tabs);
        let open_saved = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| {
                    w.open_picker_named(true, window, cx);
                    w.picker_filter("Eight", window, cx);
                })
            })
            .unwrap();
            assert_eq!(rows(cx), Some(vec!["Eight".to_string()]), "⌘P lists it");
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.choose(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        open_saved(&mut cx);
        assert_eq!(tab(&mut cx), (tabs + 1, "Scratch/Eight".to_string()));
        let opened = cx.update(|cx| w.read(cx).editor()).unwrap();
        assert_eq!(
            cx.update(|cx| opened.read(cx).value().to_string()),
            "SELECT 8"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::NextTab));
        open_saved(&mut cx);
        assert_eq!(
            tab(&mut cx),
            (tabs + 1, "Scratch/Eight".to_string()),
            "brought forward, not opened twice"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::DeleteSavedQuery));
        assert!(saved(&mut cx).is_empty() && !is_saved(&mut cx));
        assert_eq!(tab(&mut cx).1, "Scratch/Eight", "the tab stays");
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        assert_eq!(cx.update(|cx| w.read(cx).editor()), Some(editor.clone()));
        assert_eq!(
            cx.update(|cx| w.read(cx).run_messages()),
            [
                "SELECT 1 — 1 row",
                "SELECT * FROM rt_nope — The statement failed."
            ],
            "{engine:?}"
        );

        // SELECT, UPDATE, SELECT: two result tabs and Messages.
        let t = format!("rt_m208_{}", std::process::id());
        // The MySQL connection names no database.
        let pick = match engine {
            Engine::MySql => "CREATE DATABASE IF NOT EXISTS rt_flow;\nUSE rt_flow;\n",
            _ => "",
        };
        run(
            &mut cx,
            &format!(
                "{pick}DROP TABLE IF EXISTS {t};\nCREATE TABLE {t} (id INT);\nINSERT INTO {t} VALUES (1), (2);"
            ),
            0..0,
            "cmd-shift-enter",
        );
        let script = format!(
            "SELECT id FROM {t} ORDER BY id;\nUPDATE {t} SET id = id + 10;\nSELECT id FROM {t} ORDER BY id;"
        );
        run(&mut cx, &script, 0..0, "cmd-shift-enter");
        let tabs = cx.update(|cx| w.read(cx).result_tabs());
        assert_eq!(
            tabs,
            Some((
                vec![
                    "Result 1 · 2 rows".to_string(),
                    "Result 2 · 2 rows".to_string(),
                    "Messages".to_string()
                ],
                Some(0)
            )),
            "{engine:?}"
        );
        let texts = |cx: &mut HeadlessAppContext, i: usize| -> Vec<String> {
            cx.update(|cx| w.read(cx).result_rows(i, cx))
                .into_iter()
                .map(|r| match r.first() {
                    Some(rt_core::Value::Text(t)) => t.to_string(),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(texts(&mut cx, 0), ["1", "2"], "{engine:?}");
        assert_eq!(texts(&mut cx, 1), ["11", "12"], "{engine:?}");
        assert_eq!(
            cx.update(|cx| w.read(cx).run_messages()),
            [
                format!("SELECT id FROM {t} ORDER BY id — 2 rows"),
                format!("UPDATE {t} SET id = id + 10 — 2 rows affected"),
                format!("SELECT id FROM {t} ORDER BY id — 2 rows"),
            ],
            "{engine:?}"
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "sql-editor-results-film"));
            cx.update_window(handle, |_, window, cx| {
                window.dispatch_action(
                    Box::new(rt_app::shell::actions::ShowResult { index: None }),
                    cx,
                )
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(
                cx.update(|cx| w.read(cx).result_tabs()).map(|t| t.1),
                Some(None)
            );
            shots.extend(shot(&mut cx, handle, "sql-editor-messages-film"));
        }
        // ⌘⌥E shows the plan as text and never runs the statement,
        // a write included; ⌘⌥F formats, ⌘Z undoes it.
        let delete = format!("DELETE FROM {t} WHERE id = 11");
        run(&mut cx, &delete, 0..0, "cmd-alt-e");
        assert_eq!(
            cx.update(|cx| w.read(cx).result_tabs()),
            Some((vec!["Plan 1".to_string(), "Messages".to_string()], Some(0))),
            "{engine:?}"
        );
        let plan = cx.update(|cx| w.read(cx).plan_shown(0)).unwrap_or_default();
        // The plan names the table (SQLite: "SEARCH rt_m208_… USING …").
        assert!(plan.contains(&t), "{engine:?}: {plan}");
        // It is read into steps, one of them on the table.
        let explained = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).plan_explained());
        let steps = explained(&mut cx).expect("the plan is read");
        assert!(
            steps
                .plan
                .steps
                .iter()
                .any(|s| rt_app::model::explain::step_name(s).contains(&t)),
            "{engine:?}: {:?}",
            steps.plan
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "sql-editor-plan"));
        }
        // A read's plan: ↓ in the tree moves to the next step; Raw shows
        // the server's text, Tree the steps again.
        let read = format!("SELECT id FROM {t} WHERE id > 0 ORDER BY id");
        run(&mut cx, &read, 0..0, "cmd-alt-e");
        let steps = explained(&mut cx).expect("the read's plan is read");
        assert!(!steps.plan.analyzed, "{engine:?}: ⌘⌥E runs nothing");
        if steps.len() > 1 {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.focus_plan(window, cx))
            })
            .unwrap();
            let before = cx.update(|cx| w.read(cx).plan_selected()).unwrap();
            press(
                &mut cx,
                handle,
                &[if before + 1 < steps.len() {
                    "down"
                } else {
                    "up"
                }],
            );
            assert_ne!(
                cx.update(|cx| w.read(cx).plan_selected()),
                Some(before),
                "{engine:?}: the arrow keys move along the tree"
            );
        }
        act(&mut cx, Box::new(rt_app::shell::actions::ShowPlanRaw));
        assert_eq!(cx.update(|cx| w.read(cx).plan_is_raw()), Some(true));
        act(&mut cx, Box::new(rt_app::shell::actions::ShowPlanTree));
        assert_eq!(cx.update(|cx| w.read(cx).plan_is_raw()), Some(false));
        // Analyze times it, running the read (safe mode Off: unasked; the
        // confirm flow asks). SQLite has none: the plan stays as it is.
        act(&mut cx, Box::new(rt_app::shell::actions::AnalyzePlan));
        if engine != Engine::Sqlite {
            wait_for(&mut cx, "the timed plan", &|cx| {
                explained(cx).is_some_and(|e| e.plan.analyzed)
            });
        }
        let timed = explained(&mut cx).expect("a plan is read");
        assert_eq!(timed.plan.analyzed, engine != Engine::Sqlite, "{engine:?}");
        if engine != Engine::Sqlite {
            assert!(timed.summary().starts_with("Ran"), "{engine:?}");
        }
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "sql-editor-plan-analyzed"));
            cx.update(|cx| rt_app::shell::theme::install(Appearance::Print, cx));
            shots.extend(shot(&mut cx, handle, "sql-editor-plan-analyzed-print"));
            cx.update(|cx| rt_app::shell::theme::install(Appearance::Film, cx));
        }
        run(
            &mut cx,
            &format!("SELECT id FROM {t} ORDER BY id"),
            0..0,
            "cmd-enter",
        );
        assert_eq!(texts(&mut cx, 0), ["11", "12"], "{engine:?}: not run");
        // A write's RETURNING rows get a result tab.
        if engine != Engine::MySql {
            let returning = format!("UPDATE {t} SET id = id WHERE id = 11 RETURNING id");
            run(&mut cx, &returning, 0..0, "cmd-enter");
            assert_eq!(
                cx.update(|cx| w.read(cx).result_tabs()),
                Some((
                    vec!["Result 1 · 1 row".to_string(), "Messages".to_string()],
                    Some(0)
                )),
                "{engine:?}"
            );
            assert_eq!(texts(&mut cx, 0), ["11"], "{engine:?}");
            assert_eq!(
                cx.update(|cx| w.read(cx).run_messages()),
                [format!("{returning} — 1 row affected")],
                "{engine:?}"
            );
        }
        run(&mut cx, "select id,2 from t where id>1", 0..0, "cmd-alt-f");
        let value =
            |cx: &mut HeadlessAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        assert_eq!(
            value(&mut cx),
            "select\n  id,\n  2\nfrom\n  t\nwhere\n  id > 1",
            "{engine:?}"
        );
        press(&mut cx, handle, &["cmd-z"]);
        assert_eq!(
            value(&mut cx),
            "select id,2 from t where id>1",
            "{engine:?}: undone"
        );
        // A selection: only its statements.
        let two = "select 1,2;\nselect 3,4";
        run(&mut cx, two, 12..two.len(), "cmd-alt-f");
        assert_eq!(
            value(&mut cx),
            "select 1,2;\nselect\n  3,\n  4",
            "{engine:?}"
        );

        // A read with no rows is still a tab; with nothing to run,
        // nothing changes.
        run(
            &mut cx,
            "SELECT 1 AS n FROM (SELECT 1 AS x) t WHERE 1 = 0",
            0..0,
            "cmd-enter",
        );
        let empty = Some((
            vec!["Result 1 · 0 rows".to_string(), "Messages".to_string()],
            Some(0),
        ));
        assert_eq!(
            cx.update(|cx| w.read(cx).result_tabs()),
            empty,
            "{engine:?}"
        );
        for (text, keys) in [
            ("", "cmd-enter"),
            ("-- a note\n", "cmd-enter"),
            ("  \n ", "cmd-alt-e"),
        ] {
            run(&mut cx, text, 0..0, keys);
            assert_eq!(
                cx.update(|cx| w.read(cx).result_tabs()),
                empty,
                "{engine:?}: {text:?} {keys}"
            );
        }

        // ⌘⇧L's query log lists the editor's statements and the
        // app's own (marked), newest first; the app's hide; Copy copies.
        press(&mut cx, handle, &["cmd-shift-l"]);
        run(&mut cx, "SELECT   42 AS logged", 0..0, "cmd-enter");
        let rows = cx.update(|cx| w.read(cx).log_rows()).unwrap_or_default();
        // Newest first among the editor's statements: the app's own lookup
        // for the result (its read-only check) may land just after it.
        assert_eq!(
            rows.iter()
                .find(|r| !r.starts_with("app "))
                .map(String::as_str),
            Some("SELECT 42 AS logged — 1 row"),
            "{engine:?}: {rows:?}"
        );
        assert_eq!(
            rows.iter().filter(|r| r.contains("42 AS logged")).count(),
            1,
            "{engine:?}: listed once"
        );
        assert!(
            rows.iter().any(|r| r.starts_with("app ")),
            "{engine:?}: {rows:?}"
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "query-log"));
        }
        act(
            &mut cx,
            Box::new(rt_app::shell::actions::ToggleAppStatements),
        );
        let rows = cx.update(|cx| w.read(cx).log_rows()).unwrap_or_default();
        assert!(
            !rows.is_empty() && rows.iter().all(|r| !r.starts_with("app ")),
            "{engine:?}: {rows:?}"
        );
        cx.update(|cx| w.update(cx, |w, _| w.select_log_row(0)));
        act(&mut cx, Box::new(rt_app::shell::actions::CopyLogStatement));
        assert_eq!(
            cx.update(|cx| cx.read_from_clipboard())
                .and_then(|c| c.text()),
            Some("SELECT   42 AS logged".to_string()),
            "{engine:?}: copied as sent"
        );
        press(&mut cx, handle, &["cmd-shift-l"]);
        assert_eq!(
            cx.update(|cx| w.read(cx).log_rows()),
            None,
            "{engine:?}: hidden"
        );

        run(&mut cx, &format!("DROP TABLE {t}"), 0..0, "cmd-enter");
        if engine == Engine::Postgres {
            run(
                &mut cx,
                "DO $$ BEGIN RAISE NOTICE 'rt says hi'; END $$",
                0..0,
                "cmd-enter",
            );
            let m = cx.update(|cx| w.read(cx).run_messages());
            assert_eq!(m.len(), 2, "{m:?}");
            assert!(m[1].contains("rt says hi"), "{m:?}");
        }

        // The row cap (1,000 here). The grid fills to the cap and
        // the run pauses; Load more reads the next 1,000; another run drops
        // the rest; Load all reads to the end; ⌘. while paused cancels.
        const ROWS: &str = "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 \
             UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 \
             UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) \
             SELECT a.n + 10 * b.n + 100 * c.n + 1000 * e.n + 10000 * f.n AS x \
             FROM d a, d b, d c, d e, d f";
        cx.update(|cx| rt_app::storage::settings::update(cx, |s| s.row_cap = 1_000));
        let paused_at = |cx: &mut HeadlessAppContext| match current(cx).activity().clone() {
            Activity::Running {
                phase: rt_app::model::workspace::Phase::Paused { rows, .. },
                ..
            } => Some(rows),
            _ => None,
        };
        let shown =
            |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).result_rows(0, cx).len());
        let action = |cx: &mut HeadlessAppContext, a: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| window.dispatch_action(a, cx))
                .unwrap();
            cx.run_until_parked();
        };
        let start_paused = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |e, cx| {
                    e.set_value(ROWS, window, cx);
                    e.set_selected_range(0..0, cx);
                    e.focus(window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            // The pause of this run, not of one already paused.
            let before = match current(cx).activity().clone() {
                Activity::Running { job, .. } => Some(job),
                _ => None,
            };
            press(cx, handle, &["cmd-enter"]);
            wait_for(cx, "the pause", &|cx| {
                matches!(
                    current(cx).activity().clone(),
                    Activity::Running { job, phase: rt_app::model::workspace::Phase::Paused { rows: 1_000, .. }, .. }
                        if Some(job) != before
                )
            });
        };
        start_paused(&mut cx);
        wait_for(&mut cx, "the first rows", &|cx| shown(cx) == 1_000);
        assert_eq!(
            cx.update(|cx| w.read(cx).result_tabs()),
            Some((
                vec!["Result 1 · 1,000 rows".to_string(), "Messages".to_string()],
                Some(0)
            )),
            "{engine:?}"
        );
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "sql-editor-row-cap-film"));
        }
        action(&mut cx, Box::new(rt_app::shell::actions::LoadMoreRows));
        wait_for(&mut cx, "the next pause", &|cx| {
            paused_at(cx) == Some(2_000)
        });
        wait_for(&mut cx, "the next rows", &|cx| shown(cx) == 2_000);
        // Another run drops the paused one: the session answers it.
        sent(&mut cx);
        run(&mut cx, "SELECT 7", 0..0, "cmd-enter");
        assert!(
            matches!(current(&mut cx).activity().clone(), Activity::Done { .. }),
            "{engine:?}"
        );
        assert_eq!(
            cx.update(|cx| w.read(cx).run_messages()),
            ["SELECT 7 — 1 row"]
        );
        // Paused, the toolbar keeps Run current:
        // a click runs the caret's statement and drops the paused run.
        start_paused(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_value("SELECT 8", window, cx);
                e.set_selected_range(0..0, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        sent(&mut cx);
        click(&mut cx, width - 30.);
        // The log keeps a statement when it ends: the paused one, dropped
        // by the click, then the new one.
        assert_eq!(
            sent(&mut cx),
            [ROWS, "SELECT 8"],
            "{engine:?}: Run current while paused"
        );
        assert_eq!(
            cx.update(|cx| w.read(cx).run_messages()),
            ["SELECT 8 — 1 row"],
            "{engine:?}"
        );
        // A run started while another is paused: the dropped run's end
        // leaves the new run's statement marked as running.
        start_paused(&mut cx);
        start_paused(&mut cx);
        assert_eq!(
            cx.update(|cx| w.read(cx).running_range()),
            Some(0..ROWS.len()),
            "{engine:?}"
        );
        // Load all: to the end.
        action(&mut cx, Box::new(rt_app::shell::actions::LoadAllRows));
        wait_for(&mut cx, "all rows", &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert_eq!(shown(&mut cx), 100_000, "{engine:?}");
        // Six digits: the gutter widens to fit "100000", which 46px cut
        // to "00000".
        let gutter = cx.update(|cx| {
            let grid = w.read(cx).result_grid(0).unwrap();
            let g = grid.read(cx);
            (g.delegate().gutter_width(cx), g.col_width(0).map(f32::from))
        });
        assert!(
            gutter.0 > 46.0 && gutter.1 == Some(gutter.0),
            "{engine:?}: {gutter:?}"
        );
        let m = cx.update(|cx| w.read(cx).run_messages());
        assert!(
            m.len() == 1 && m[0].ends_with("— 100,000 rows"),
            "{engine:?}: {m:?}"
        );
        // ⌘. while paused: cancelled, the rows shown stay.
        start_paused(&mut cx);
        press(&mut cx, handle, &["cmd-."]);
        wait_for(&mut cx, "the cancel", &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert!(matches!(
            current(&mut cx).activity().clone(),
            Activity::Cancelled { .. }
        ));
        assert_eq!(shown(&mut cx), 1_000, "{engine:?}");
        let m = cx.update(|cx| w.read(cx).run_messages());
        assert!(
            m.len() == 1 && m[0].ends_with("— Cancelled"),
            "{engine:?}: {m:?}"
        );
        // ⌘Y lists it as cancelled, not failed.
        let found = cx.update(|cx| {
            cx.global::<rt_app::storage::history::History>()
                .search(&name)
                .unwrap()
        });
        assert_eq!(
            found[0].entry.outcome,
            rt_app::storage::history::Outcome::Cancelled,
            "{engine:?}: {:?}",
            found[0].entry.sql
        );
        cx.update(|cx| rt_app::storage::settings::update(cx, |s| s.row_cap = 10_000));

        // Completion. A table in the database the sidebar lists.
        let ac = format!("rt_ac_{}", std::process::id());
        let listed = current(&mut cx).catalog.database.clone();
        let made = match engine {
            Engine::MySql => format!("{}.{ac}", listed.clone().unwrap()),
            _ => ac.clone(),
        };
        run(
            &mut cx,
            &format!(
                "DROP TABLE IF EXISTS {made};\nCREATE TABLE {made} (id INT, full_name VARCHAR(40));"
            ),
            0..0,
            "cmd-shift-enter",
        );
        action(&mut cx, Box::new(rt_app::shell::actions::Refresh));
        wait_for(&mut cx, "the new table listed", &|cx| {
            current(cx).catalog.objects().iter().any(|o| o.name == ac)
        });
        let menu = |cx: &mut HeadlessAppContext| -> Option<Vec<(String, String)>> {
            cx.update(|cx| {
                let m = editor.read(cx).completion_menu_state();
                m.open.then(|| {
                    m.items
                        .iter()
                        .map(|i| (i.label.clone(), i.detail.clone().unwrap_or_default()))
                        .collect()
                })
            })
        };
        let text =
            |cx: &mut HeadlessAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let put = |cx: &mut HeadlessAppContext, text: &str, at: usize| {
            let text = text.to_string();
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |e, cx| {
                    e.set_value(text, window, cx);
                    e.set_selected_range(at..at, cx);
                    e.focus(window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
        };
        // After FROM, ⌃Space with the caret inside a name: tables starting
        // with what is before it; ⇥ puts the highlighted one in place of the
        // whole word.
        let typed = format!("SELECT * FROM {ac}");
        put(&mut cx, &typed, "SELECT * FROM rt_".len());
        press(&mut cx, handle, &["ctrl-space"]);
        wait_for(&mut cx, "the table list", &|cx| menu(cx).is_some());
        let tables = menu(&mut cx).unwrap();
        assert!(
            tables.iter().any(|(l, d)| *l == ac && d.ends_with("table")),
            "{engine:?}: {tables:?}"
        );
        press(&mut cx, handle, &["tab"]);
        assert_eq!(
            text(&mut cx),
            format!("SELECT * FROM {}", tables[0].0),
            "{engine:?}"
        );
        assert_eq!(menu(&mut cx), None, "{engine:?}");
        // `a.` after an alias: that table's columns, read on first use;
        // typing opens the list, ↵ takes the highlighted one.
        let typed = format!("SELECT a. FROM {ac} a");
        put(&mut cx, &typed, "SELECT a.".len());
        press(&mut cx, handle, &["f"]);
        wait_for(&mut cx, "the column list", &|cx| menu(cx).is_some());
        assert_eq!(
            menu(&mut cx).unwrap(),
            [("full_name".to_string(), format!("{ac} · column"))],
            "{engine:?}"
        );
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "sql-editor-autocomplete-film"));
        }
        press(&mut cx, handle, &["enter"]);
        assert_eq!(
            text(&mut cx),
            format!("SELECT a.full_name FROM {ac} a"),
            "{engine:?}"
        );
        // ⌥⎋ with nothing typed: every column, in order.
        put(&mut cx, &typed, "SELECT a.".len());
        press(&mut cx, handle, &["alt-escape"]);
        wait_for(&mut cx, "the full column list", &|cx| menu(cx).is_some());
        let labels: Vec<String> = menu(&mut cx).unwrap().into_iter().map(|(l, _)| l).collect();
        assert_eq!(labels, ["id", "full_name"], "{engine:?}");
        press(&mut cx, handle, &["escape"]);
        assert_eq!(menu(&mut cx), None, "{engine:?}");
        // A run closes the list: it stayed over the editor, and the next ↵
        // took its name.
        let typed = format!("SELECT * FROM {ac}");
        put(&mut cx, &typed, typed.len());
        press(&mut cx, handle, &["ctrl-space"]);
        wait_for(&mut cx, "the list before a run", &|cx| menu(cx).is_some());
        press(&mut cx, handle, &["cmd-enter"]);
        wait_for(&mut cx, "the run", &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert_eq!(menu(&mut cx), None, "{engine:?}");
        // With the list closed, ⇥ indents.
        put(&mut cx, "SELECT 1", 0);
        press(&mut cx, handle, &["tab"]);
        let indented = text(&mut cx);
        assert!(
            indented.len() > "SELECT 1".len() && indented.trim_start() == "SELECT 1",
            "{engine:?}: {indented:?}"
        );
        // And ↵ starts a line.
        put(&mut cx, "SELECT 1", "SELECT 1".len());
        press(&mut cx, handle, &["enter"]);
        assert_eq!(
            text(&mut cx).trim_end_matches(' '),
            "SELECT 1\n",
            "{engine:?}"
        );
        run(
            &mut cx,
            &format!("DROP TABLE {made};"),
            0..0,
            "cmd-shift-enter",
        );

        // A syntax error underlines the token the server points at,
        // in the editor's text (here on line 3); at the end, the last token.
        let code = match engine {
            Engine::Postgres => "42601",
            Engine::MySql => "1064",
            _ => "SQLITE_ERROR",
        };
        // ⌘⌥E's failure points into the statement as typed, past the
        // EXPLAIN put before it.
        for (text, token, keys) in [
            (
                "SELECT 1;\nSELECT 2;\nSELECT *\n  FORM k;",
                "FORM",
                "cmd-enter",
            ),
            ("SELECT 1;\nSELECT 1 +", "+", "cmd-enter"),
            (
                "SELECT 1;\nSELECT 2;\nSELECT *\n  FORM k;",
                "FORM",
                "cmd-alt-e",
            ),
        ] {
            let at = text.len() - 1;
            run(&mut cx, text, at..at, keys);
            let start = text.rfind(token).unwrap();
            let failure = cx.update(|cx| w.read(cx).statement_failure(cx));
            assert_eq!(
                failure,
                Some((
                    "Syntax error.".to_string(),
                    Some(code.to_string()),
                    Some(start..start + token.len())
                )),
                "{engine:?}: {text:?} {keys}"
            );
            if engine == Engine::Postgres && token == "FORM" && keys == "cmd-enter" {
                shots.extend(shot(&mut cx, handle, "sql-editor-syntax-error-film"));
            }
        }

        // A 60 s sleep: marked while it runs, ⌘. in the editor cancels it.
        let sleep = match engine {
            Engine::Postgres => "SELECT pg_sleep(60);",
            Engine::MySql => "SELECT SLEEP(60);",
            _ => {
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c)\nSELECT count(*) FROM c;"
            }
        };
        let text = format!("SELECT 0;\n{sleep}");
        let at = text.len() - 3;
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_value(text.clone(), window, cx);
                e.set_selected_range(at..at, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let started = std::time::Instant::now();
        press(&mut cx, handle, &["cmd-enter"]);
        wait_for(&mut cx, "the sleep", &|cx| {
            matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert_eq!(
            cx.update(|cx| w.read(cx).running_range()),
            Some(10..text.len() - 1),
            "{engine:?}"
        );
        // Loading: nothing in Messages yet ("Running…"); Messages
        // alone until the server names the result's columns (SQLite does
        // before counting).
        let tabs = cx.update(|cx| w.read(cx).result_tabs());
        let alone = Some((vec!["Messages".to_string()], None));
        if engine == Engine::Sqlite {
            assert!(
                tabs == alone || tabs.as_ref().is_some_and(|t| t.0[0] == "Result 1 · 0 rows"),
                "{tabs:?}"
            );
        } else {
            assert_eq!(tabs, alone, "{engine:?}");
        }
        assert!(cx.update(|cx| w.read(cx).run_messages()).is_empty());
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "sql-editor-running-film"));
        }
        // M2 exit: a running query in one tab never holds up another. A
        // second SQL tab runs and finishes while the sleep goes on; back in
        // the first, the sleep still runs.
        act(&mut cx, Box::new(rt_app::shell::actions::NewSqlTab));
        let other = cx.update(|cx| w.read(cx).editor()).unwrap();
        assert_ne!(other, editor);
        cx.update_window(handle, |_, window, cx| {
            other.update(cx, |e, cx| {
                e.set_value("SELECT 5 AS meanwhile", window, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        press(&mut cx, handle, &["cmd-enter"]);
        wait_for(&mut cx, "the other tab", &|cx| {
            matches!(current(cx).activity(), Activity::Done { .. })
        });
        assert_eq!(
            cx.update(|cx| w.read(cx).result_tabs()).map(|t| t.0),
            Some(vec!["Result 1 · 1 row".to_string(), "Messages".to_string()]),
            "{engine:?}"
        );
        act(&mut cx, Box::new(rt_app::shell::actions::CloseTab));
        assert_eq!(cx.update(|cx| w.read(cx).editor()), Some(editor.clone()));
        assert!(
            matches!(current(&mut cx).activity(), Activity::Running { .. }),
            "{engine:?}: the sleep runs on"
        );
        press(&mut cx, handle, &["cmd-."]);
        wait_for(&mut cx, "the cancel", &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        let a = current(&mut cx).activity().clone();
        assert!(matches!(a, Activity::Cancelled { .. }), "{engine:?}: {a:?}");
        assert_eq!(cx.update(|cx| w.read(cx).running_range()), None);
        // Cancelled: its Messages line says so.
        let m = cx.update(|cx| w.read(cx).run_messages());
        assert!(
            m.len() == 1 && m[0].ends_with("— Cancelled"),
            "{engine:?}: {m:?}"
        );
        sent(&mut cx);
        run(&mut cx, "SELECT 7", 0..0, "cmd-enter");
        assert_eq!(
            sent(&mut cx),
            ["SELECT 7"],
            "{engine:?}: the session answers"
        );
        assert_eq!(cx.update(|cx| w.read(cx).statement_failure(cx)), None);
        assert!(matches!(
            current(&mut cx).activity().clone(),
            Activity::Done { .. }
        ));

        drop(editor);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// SQL tabs on a SQLite connection. ⌘E opens "SQL Query 1" with
/// the caret in its editor; typing, undo and redo, and ⌘F (the editor's own
/// find) work there. A tab renamed through its name field keeps its new
/// name; an empty or taken name isn't taken. The text is saved as you type
/// and comes back when the connection opens again; closing the tab discards
/// it. A 10k-line text opens and takes keys: each key, drawn, is timed.
pub(super) fn sql_editor_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::State;
    use rt_app::shell::actions::{CloseTab, NewSqlTab};
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-sqltabs-{}", std::process::id()));
    let mut configs = flow_configs(&dir, "sql-editor-flow", SafeMode::Off);
    configs.truncate(1);
    let (mut cfg, _) = configs.remove(0);
    cfg.id = ConnectionId::new();
    cfg.name = "sql-tabs".into();
    let store = Store::new(dir.join("store"));
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        cx.set_global(store.clone());
        Backend::install(cx, rt_service::Drivers::default(), |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap()
    });
    let open = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| rt_app::views::connect(cfg.clone(), cx));
        cx.run_until_parked();
        let handle = *cx.update(|cx| cx.windows()).last().unwrap();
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
        wait_for(cx, "the connection", &|cx| {
            cx.update(|cx| {
                matches!(
                    w.read(cx).workspace().current().unwrap().state,
                    State::Connected { .. }
                )
            })
        });
        (handle, w)
    };
    fn keys(cx: &mut HeadlessAppContext, handle: gpui_kit::AnyWindowHandle, keys: &[&str]) {
        for k in keys {
            // `parse` takes a `&'static str`.
            let k: &'static str = Box::leak(k.to_string().into_boxed_str());
            let k = gpui_kit::Keystroke::parse(k).unwrap();
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_keystroke(k, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    }
    let typed = |text: &str| -> Vec<String> {
        text.chars()
            .map(|c| match c {
                ' ' => "space".to_string(),
                c if c.is_ascii_uppercase() => format!("shift-{}", c.to_ascii_lowercase()),
                c => c.to_string(),
            })
            .collect()
    };
    let type_in = |cx: &mut HeadlessAppContext, handle, text: &str| {
        let t = typed(text);
        keys(
            cx,
            handle,
            &t.iter().map(String::as_str).collect::<Vec<_>>(),
        );
    };
    let act = |cx: &mut HeadlessAppContext,
               handle: gpui_kit::AnyWindowHandle,
               action: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.dispatch_action(action, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    let tab_names = |cx: &mut HeadlessAppContext, w: &gpui_kit::Entity<WorkspaceWindow>| {
        cx.update(|cx| {
            let c = w.read(cx).workspace().current().unwrap().clone();
            c.tabs.iter().map(|t| t.name.clone()).collect::<Vec<_>>()
        })
    };
    let text = |cx: &mut HeadlessAppContext, w: &gpui_kit::Entity<WorkspaceWindow>, name: &str| {
        cx.update(|cx| w.read(cx).sql_text(name, cx))
    };
    let saved = |name: &str| -> Option<String> {
        let state = store.load_state().unwrap().value;
        let tabs = state.sql_tabs(cfg.id);
        tabs.iter().find(|t| t.name == name).map(|t| t.text.clone())
    };
    let mut shots = Vec::new();

    let (handle, w) = open(&mut cx);
    act(&mut cx, handle, Box::new(NewSqlTab));
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1"]);
    type_in(&mut cx, handle, "SELECT 1");
    assert_eq!(
        text(&mut cx, &w, "SQL Query 1").as_deref(),
        Some("SELECT 1")
    );
    // Undo and redo, the editor's own.
    keys(&mut cx, handle, &["cmd-z"]);
    assert_ne!(
        text(&mut cx, &w, "SQL Query 1").as_deref(),
        Some("SELECT 1")
    );
    keys(&mut cx, handle, &["cmd-shift-z"]);
    assert_eq!(
        text(&mut cx, &w, "SQL Query 1").as_deref(),
        Some("SELECT 1")
    );
    // ⌘F in the editor: its find bar.
    let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
    keys(&mut cx, handle, &["cmd-f"]);
    assert!(cx.update(|cx| editor.read(cx).search_session().is_active()));
    shots.extend(shot(&mut cx, handle, "sql-editor-find-film"));
    keys(&mut cx, handle, &["escape"]);

    // A second tab, renamed in its field.
    act(&mut cx, handle, Box::new(NewSqlTab));
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1", "SQL Query 2"]);
    type_in(&mut cx, handle, "SELECT 2");
    cx.update_window(handle, |_, window, cx| {
        w.update(cx, |w, cx| w.start_rename(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    type_in(&mut cx, handle, "report");
    shots.extend(shot(&mut cx, handle, "sql-tab-rename-film"));
    keys(&mut cx, handle, &["enter"]);
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1", "report"]);
    // Esc puts the old name back; empty and taken names aren't taken.
    cx.update_window(handle, |_, window, cx| {
        w.update(cx, |w, cx| w.start_rename(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    type_in(&mut cx, handle, "other");
    keys(&mut cx, handle, &["escape"]);
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1", "report"]);
    for name in ["", "  ", "SQL Query 1"] {
        assert!(!cx.update(|cx| w.update(cx, |w, cx| w.rename_tab(name, cx))));
    }
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1", "report"]);
    assert_eq!(text(&mut cx, &w, "report").as_deref(), Some("SELECT 2"));
    shots.extend(shot(&mut cx, handle, "sql-editor-film"));
    // Saved half a second after the last key.
    wait_for(&mut cx, "the save", &|_| {
        saved("SQL Query 1").as_deref() == Some("SELECT 1")
            && saved("report").as_deref() == Some("SELECT 2")
    });

    // Restart: the window goes, the connection opens again. (Held here,
    // its view would stay the app's workspace.)
    drop((w, editor));
    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let (handle, w) = open(&mut cx);
    assert_eq!(tab_names(&mut cx, &w), ["SQL Query 1", "report"]);
    assert_eq!(
        text(&mut cx, &w, "SQL Query 1").as_deref(),
        Some("SELECT 1")
    );
    assert_eq!(text(&mut cx, &w, "report").as_deref(), Some("SELECT 2"));
    // Closing a SQL tab discards it.
    cx.update(|cx| {
        w.update(cx, |w, cx| {
            w.open_object(
                rt_app::model::workspace::ObjectKind::Sql,
                None,
                "SQL Query 1",
                cx,
            )
        })
    });
    act(&mut cx, handle, Box::new(CloseTab));
    assert_eq!(tab_names(&mut cx, &w), ["report"]);
    assert_eq!(saved("SQL Query 1"), None);
    assert_eq!(saved("report").as_deref(), Some("SELECT 2"));
    // Typing alone saves, half a second after the last key.
    let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |e, cx| e.focus(window, cx))
    })
    .unwrap();
    type_in(&mut cx, handle, "0");
    let now = text(&mut cx, &w, "report").unwrap();
    assert_ne!(now, "SELECT 2");
    // Not before the pause (the clock here is simulated).
    cx.advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(saved("report").as_deref(), Some("SELECT 2"));
    cx.advance_clock(std::time::Duration::from_millis(300));
    wait_for(&mut cx, "the typing's save", &|_| {
        saved("report").as_deref() == Some(now.as_str())
    });
    // A new tab may take a closed one's name; it starts empty.
    act(&mut cx, handle, Box::new(NewSqlTab));
    assert_eq!(tab_names(&mut cx, &w), ["report", "SQL Query 1"]);
    assert_eq!(text(&mut cx, &w, "SQL Query 1").as_deref(), Some(""));
    act(&mut cx, handle, Box::new(CloseTab));

    // 10k lines: opened, then typed into; each key with its frame, timed.
    act(&mut cx, handle, Box::new(NewSqlTab));
    let big: String = (0..10_000)
        .map(|n| format!("SELECT c.id, c.name, sum(o.total) FROM customers c JOIN orders o ON o.c = c.id WHERE c.n = {n};\n"))
        .collect();
    let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
    let started = std::time::Instant::now();
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |e, cx| e.set_value(big.clone(), window, cx))
    })
    .unwrap();
    shot(&mut cx, handle, "sql-editor-10k");
    let opened = started.elapsed();
    let mut frames = Vec::new();
    for k in typed("SELECT now() AS t") {
        let started = std::time::Instant::now();
        keys(&mut cx, handle, &[k.as_str()]);
        cx.update_window(handle, |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
        frames.push(started.elapsed());
    }
    frames.sort();
    let p50 = frames[frames.len() / 2];
    let max = frames[frames.len() - 1];
    println!(
        "sql-editor-flow: 10k lines opened and drawn in {opened:?}; a key and its frame: p50 {p50:?}, max {max:?}"
    );
    let value = cx.update(|cx| editor.read(cx).value().to_string());
    assert_eq!(value.lines().count(), 10_000);
    assert!(
        value.contains("SELECT now() AS t"),
        "the keys reached the editor"
    );
    // Headless debug builds are slow; this catches a cost that grows with
    // the text, not a dropped frame.
    assert!(max < std::time::Duration::from_millis(500), "{max:?}");

    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let _ = std::fs::remove_dir_all(&dir);
    shots
}
