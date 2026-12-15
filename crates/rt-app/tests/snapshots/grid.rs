//! Browsing a table: pages and the grid.

use super::*;

pub(super) fn paging_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::grid::Move;
    use rt_app::model::grid::cell_view::Body;
    use rt_app::model::grid::pager::Count;
    use rt_app::model::workspace::{Activity, Loaded, ObjectKind, State};
    use rt_app::shell::actions::{
        AddFilter, ApplyFilters, Cancel, ClearFilters, CloseFilters, Confirm, CountRows,
        EditRowValue, FilterByCell, HideColumn, LoadFullValue, MoveSelection, NextPage,
        PreviousPage, Refresh, ShowAllColumns, ShowData, ShowFilters, ShowStructure, SortColumn,
        ToggleRawFilter, ViewCell, ViewRowValue,
    };
    use rt_app::views::workspace::WorkspaceWindow;
    use rt_core::Value;
    use rt_sql::filter::Op;

    let dir = std::env::temp_dir().join(format!("rt-pages-{}", std::process::id()));
    // Setup statements on throwaway databases: no safety gate.
    let configs = flow_configs(&dir, "paging-flow", SafeMode::Off);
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
        .unwrap()
    });
    for (mut cfg, password) in configs {
        let engine = cfg.engine;
        cfg.id = ConnectionId::new();
        cfg.name = format!("pages-{}", engine.info().name);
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
        // A new SQLite file has no objects.
        if engine == Engine::Sqlite {
            wait_for(
                &mut cx,
                "the empty schema",
                &|cx| matches!(&current(cx).catalog.objects, Loaded::Ready(v) if v.is_empty()),
            );
        }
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
        let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_action(action, cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        let run = |cx: &mut HeadlessAppContext, sql: &'static str| {
            in_window(cx, &|w, window, cx| w.run(sql, window, cx));
            wait_for(cx, sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            let a = current(cx).activity().clone();
            assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
        };

        // 700 rows, inserted from id 700 down to 1.
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "setup", cx)
        });
        let mysql = engine == Engine::MySql;
        let setup: &[&'static str] = if mysql {
            &[
                "CREATE DATABASE IF NOT EXISTS rt_ws_pages",
                "DROP TABLE IF EXISTS rt_ws_pages.rt_pages",
                "CREATE TABLE rt_ws_pages.rt_pages (id INT PRIMARY KEY, label TEXT, doc JSON, bin VARBINARY(16), big LONGTEXT)",
                "INSERT INTO rt_ws_pages.rt_pages (id, label) WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 700) SELECT 701 - x, CONCAT('row ', 701 - x) FROM n",
                "UPDATE rt_ws_pages.rt_pages SET doc = '{\"n\": 12345678901234567890.12345678901234567890, \"n\": 2, \"deep\": {\"a\": [1, {\"b\": null}]}}', bin = 0xDEAD00FF WHERE id = 1",
                "UPDATE rt_ws_pages.rt_pages SET big = CONCAT(REPEAT('ab', 2621440), 'END') WHERE id = 2",
                "CREATE OR REPLACE VIEW rt_ws_pages.rt_pages_v AS SELECT id, label FROM rt_ws_pages.rt_pages",
                "DROP TABLE IF EXISTS rt_ws_pages.rt_nokey",
                "CREATE TABLE rt_ws_pages.rt_nokey (n INT)",
            ]
        } else {
            &[
                "DROP VIEW IF EXISTS rt_pages_v",
                "DROP TABLE IF EXISTS rt_pages",
                if engine == Engine::Postgres {
                    "CREATE TABLE rt_pages (id INT PRIMARY KEY, label TEXT, doc JSON, bin BYTEA, big TEXT)"
                } else {
                    "CREATE TABLE rt_pages (id INT PRIMARY KEY, label TEXT, doc TEXT, bin BLOB, big TEXT)"
                },
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 700) INSERT INTO rt_pages (id, label) SELECT 701 - x, 'row ' || (701 - x) FROM n",
                if engine == Engine::Postgres {
                    "UPDATE rt_pages SET doc = '{\"n\": 12345678901234567890.12345678901234567890, \"n\": 2, \"deep\": {\"a\": [1, {\"b\": null}]}}', bin = '\\xDEAD00FF'::bytea WHERE id = 1"
                } else {
                    "UPDATE rt_pages SET doc = '{\"n\": 12345678901234567890.12345678901234567890, \"n\": 2, \"deep\": {\"a\": [1, {\"b\": null}]}}', bin = X'DEAD00FF' WHERE id = 1"
                },
                if engine == Engine::Postgres {
                    "UPDATE rt_pages SET big = repeat('ab', 2621440) || 'END' WHERE id = 2"
                } else {
                    "UPDATE rt_pages SET big = replace(hex(zeroblob(2621440)), '00', 'ab') || 'END' WHERE id = 2"
                },
                "CREATE VIEW rt_pages_v AS SELECT id, label FROM rt_pages",
                "DROP TABLE IF EXISTS rt_nokey",
                "CREATE TABLE rt_nokey (n INT)",
            ]
        };
        for sql in setup {
            run(&mut cx, sql);
        }
        if mysql {
            in_window(&mut cx, &|w, window, cx| {
                w.open_picker_named(false, window, cx)
            });
            wait_for(&mut cx, "the databases", &|cx| {
                cx.update(|cx| w.read(cx).picker_rows())
                    .is_some_and(|rows| rows.iter().any(|r| r == "rt_ws_pages"))
            });
            in_window(&mut cx, &|w, window, cx| {
                w.picker_filter("rt_ws_pages", window, cx);
                w.choose(window, cx);
            });
        } else {
            act(&mut cx, Box::new(Refresh));
        }
        wait_for(&mut cx, "the table in the list", &|cx| {
            let c = current(cx);
            matches!(c.catalog.objects, Loaded::Ready(_))
                && c.catalog.objects().iter().any(|o| o.name == "rt_pages")
        });
        let schema = (engine == Engine::Postgres).then(|| "public".to_string());
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_pages", cx)
        });

        let page = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).table_page(cx));
        // (first id, last id, rows) of the page shown, once it is in.
        let shown = |cx: &mut HeadlessAppContext, first: &str| {
            wait_for(cx, first, &|cx| {
                page(cx).and_then(|(_, _, d)| d).is_some_and(|d| {
                    d.rows.first().and_then(|r| r.first()) == Some(&Value::text(first))
                })
            });
            let (_, pager, data) = page(cx).unwrap();
            let rows = data.unwrap().rows;
            (pager, rows.len(), rows.last().unwrap()[0].clone())
        };
        let (p, n, last) = shown(&mut cx, "1");
        assert_eq!(
            (n, last),
            (300, Value::text("300")),
            "{engine:?}: key order"
        );
        assert!(p.text().starts_with("Rows 1 to 300"), "{}", p.text());
        assert!(p.can_next() && !p.can_previous());
        let (_, _, data) = page(&mut cx).unwrap();
        let data = data.unwrap();
        let cols = &data.columns;
        assert!(cols[0].key && !cols[1].key, "the row key is marked");

        // The cell viewer on row 1's JSON: re-indented, every token
        // as the server sent it (MySQL's JSON type keeps the last duplicate
        // and a double; Postgres' json and SQLite's text keep both and every
        // digit).
        let stored = data.rows[0][2].grid_text().unwrap().into_owned();
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 2)), cx)
        });
        act(&mut cx, Box::new(ViewCell));
        let body = cx.update(|cx| w.read(cx).viewer().map(|(c, b)| (c.to_string(), b.clone())));
        let Some((column, Body::Text(text))) = body else {
            panic!("{engine:?}: no JSON viewer: {body:?}")
        };
        assert_eq!(column, "doc");
        assert!(
            text.starts_with("{\n  \""),
            "{engine:?}: re-indented: {text}"
        );
        assert_eq!(squeeze(&text), squeeze(&stored), "{engine:?}");
        if !mysql {
            assert_eq!(
                squeeze(&text),
                r#"{"n":12345678901234567890.12345678901234567890,"n":2,"deep":{"a":[1,{"b":null}]}}"#
            );
        }
        act(&mut cx, Box::new(Cancel));
        assert!(
            cx.update(|cx| w.read(cx).viewer().is_none()),
            "Esc closes it"
        );
        act(&mut cx, Box::new(ViewRowValue { column: 3 }));
        let body = cx.update(|cx| w.read(cx).viewer().map(|(_, b)| b.clone()));
        let Some(Body::Hex(lines)) = body else {
            panic!("{engine:?}: no hex: {body:?}")
        };
        assert_eq!(lines[0].hex, "DE AD 00 FF", "{engine:?}");
        act(&mut cx, Box::new(Confirm));

        // The panel edits the active row with the grid's editors,
        // into the grid's pending changes.
        let keys = |cx: &mut HeadlessAppContext, keys: &[&str]| {
            for k in keys {
                let k: &'static str = Box::leak(k.to_string().into_boxed_str());
                let k = gpui_kit::Keystroke::parse(k).unwrap();
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.dispatch_keystroke(k, cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        };
        let grid = cx.update(|cx| w.read(cx).active_grid()).unwrap();
        let open =
            |cx: &mut HeadlessAppContext| cx.update(|cx| grid.read(cx).delegate().detail_column());
        let staged = |cx: &mut HeadlessAppContext, col: usize| {
            cx.update(|cx| grid.read(cx).delegate().staged(0, col).cloned())
        };
        let label = data.rows[0][1].grid_text().unwrap().into_owned();
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });
        assert!(
            cx.update(|cx| grid.read(cx).delegate().is_editable()),
            "{engine:?}: the table has a key"
        );
        act(&mut cx, Box::new(EditRowValue { column: 1 }));
        assert_eq!(
            open(&mut cx),
            Some(1),
            "{engine:?}: label edits in the panel"
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "workspace-row-detail-edit"));
        }
        keys(&mut cx, &["cmd-a", "x", "enter"]);
        assert_eq!(
            (open(&mut cx), staged(&mut cx, 1)),
            (None, Some(Value::text("x"))),
            "{engine:?}: ↵ stages into the grid's changes"
        );
        // ↵ gave the grid its keys back: ↓ moves the active cell.
        keys(&mut cx, &["down"]);
        assert_eq!(
            cx.update(|cx| grid.read(cx).delegate().active_cell()),
            Some((1, 0)),
            "{engine:?}"
        );
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });
        // Tab stages and edits the next field; Esc puts that one back.
        act(&mut cx, Box::new(EditRowValue { column: 1 }));
        keys(&mut cx, &["cmd-a", "y", "tab"]);
        assert_eq!(
            (open(&mut cx), staged(&mut cx, 1)),
            (Some(2), Some(Value::text("y"))),
            "{engine:?}: Tab"
        );
        keys(&mut cx, &["escape"]);
        assert_eq!(
            (open(&mut cx), staged(&mut cx, 2)),
            (None, None),
            "{engine:?}: Esc"
        );
        // ⇧Tab goes back.
        act(&mut cx, Box::new(EditRowValue { column: 4 }));
        keys(&mut cx, &["shift-tab"]);
        assert_eq!(open(&mut cx), Some(3), "{engine:?}: ⇧Tab");
        // Binary: the menu opens in the panel; Esc closes it.
        assert!(
            cx.update(|cx| matches!(
                grid.read(cx).delegate().editor(),
                Some((0, 3, rt_app::components::data_grid::Opened::Binary { .. }))
            )),
            "{engine:?}"
        );
        keys(&mut cx, &["escape"]);
        assert_eq!(open(&mut cx), None, "{engine:?}");
        // Typing the loaded value back undoes the edit.
        act(&mut cx, Box::new(EditRowValue { column: 1 }));
        let mut back = vec!["cmd-a".to_string()];
        back.extend(label.chars().map(|c| match c {
            ' ' => "space".to_string(),
            c => c.to_string(),
        }));
        back.push("enter".into());
        let back: Vec<&str> = back.iter().map(String::as_str).collect();
        keys(&mut cx, &back);
        assert_eq!(staged(&mut cx, 1), None, "{engine:?}: nothing pending");
        // A value that can't be edited (row 2's cut text) opens the viewer.
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((1, 0)), cx)
        });
        act(&mut cx, Box::new(EditRowValue { column: 4 }));
        assert_eq!(open(&mut cx), None, "{engine:?}");
        assert!(
            cx.update(|cx| w.read(cx).viewer().is_some()),
            "{engine:?}: the viewer instead"
        );
        act(&mut cx, Box::new(Cancel));

        // Pending lines are counted, listed and numbered; going to
        // another page, filtering or closing the tab asks first.
        use rt_app::shell::actions::{CloseTab, ShowRevisionLine};
        let pending = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).pending_lines(cx));
        let focused = |cx: &mut HeadlessAppContext, at: &str| {
            let f = cx
                .update_window(handle, |_, window, cx| {
                    use gpui_kit::Focusable as _;
                    grid.read(cx).focus_handle(cx).contains_focused(window, cx)
                })
                .unwrap();
            assert!(f, "{engine:?}: the grid has the focus {at}");
        };

        let guard = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).guard_title());
        let applied_now = |cx: &mut HeadlessAppContext| {
            let b = cx
                .update_window(handle, |_, window, cx| {
                    w.update(cx, |w, cx| w.filter_bar(window, cx))
                })
                .unwrap()
                .unwrap();
            cx.update(|cx| b.read(cx).applied().clone())
        };
        let stage_label = |cx: &mut HeadlessAppContext, text: &str| {
            in_window(cx, &|w, _, cx| w.set_row_detail(true, Some((0, 0)), cx));
            act(cx, Box::new(EditRowValue { column: 1 }));
            let mut k = vec!["cmd-a".to_string()];
            k.extend(text.chars().map(|c| c.to_string()));
            k.push("enter".into());
            let k: Vec<&str> = k.iter().map(String::as_str).collect();
            keys(cx, &k);
            // The revision table shows with the row detail off.
            in_window(cx, &|w, _, cx| w.set_row_detail(false, Some((0, 0)), cx));
        };
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        stage_label(&mut cx, "q");
        assert_eq!(
            cx.update(|cx| grid.read(cx).delegate().line_number(0, Some(1))),
            Some(1),
            "{engine:?}: numbered as soon as staged"
        );
        // A second line: row 3 to delete.
        cx.update(|cx| {
            grid.update(cx, |s, cx| {
                s.delegate_mut().selection_mut().click_row(3, false);
                cx.notify();
            })
        });
        keys(&mut cx, &["backspace"]);
        assert_eq!(pending(&mut cx), 2, "{engine:?}");
        assert_eq!(
            cx.update(|cx| grid.read(cx).delegate().line_number(3, None)),
            Some(1),
            "{engine:?}: deletes run first"
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "workspace-revision"));
        }
        // A line of the table selects its cell.
        act(&mut cx, Box::new(ShowRevisionLine { line: 2 }));
        assert_eq!(
            cx.update(|cx| grid.read(cx).delegate().active_cell()),
            Some((0, 1)),
            "{engine:?}"
        );
        // The next page asks; Cancel stays on page 1 with the lines.
        act(&mut cx, Box::new(NextPage));
        assert_eq!(
            guard(&mut cx).as_deref(),
            Some("Revision 1 has 2 pending lines")
        );
        act(&mut cx, Box::new(Cancel));
        assert_eq!((guard(&mut cx), pending(&mut cx)), (None, 2), "{engine:?}");
        focused(&mut cx, "after page cancel");
        assert_eq!(page(&mut cx).unwrap().1.page, 0);
        // A quick filter asks; Cancel puts the bar back as the rows are.
        let before = applied_now(&mut cx);
        act(&mut cx, Box::new(FilterByCell { row: 0, column: 0 }));
        assert!(guard(&mut cx).is_some(), "{engine:?}: filtering asks");
        act(&mut cx, Box::new(Cancel));
        assert_eq!(
            applied_now(&mut cx),
            before,
            "{engine:?}: the bar as it was"
        );
        // Closing the tab asks, and Cancel keeps it.
        act(&mut cx, Box::new(CloseTab));
        assert!(guard(&mut cx).is_some(), "{engine:?}: closing asks");
        act(&mut cx, Box::new(Cancel));
        assert!(page(&mut cx).is_some(), "{engine:?}: still open");
        focused(&mut cx, "after close cancel");
        // A click on blank space (the table's footer, between Count and the pager) leaves the
        // grid its focus (the window's root once took it).
        {
            use gpui_kit::{
                Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, point,
            };
            let at = point(px(640.), px(774.));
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
        }
        focused(&mut cx, "after a click on blank space");
        // A double-click on a cell edits it in the workspace too (the real
        // app once selected the cell and opened nothing). Row 6's label.
        {
            use gpui_kit::{
                Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, point,
            };
            let at = point(px(421.), px(291.));
            for n in 1..=2 {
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
        }
        assert!(
            cx.update(|cx| grid.read(cx).delegate().editor()).is_some(),
            "{engine:?}: a double-click edits"
        );
        let grid_itself = cx
            .update_window(handle, |_, window, cx| {
                use gpui_kit::Focusable as _;
                grid.read(cx).focus_handle(cx).is_focused(window)
            })
            .unwrap();
        assert!(
            !grid_itself,
            "{engine:?}: the editor has the keys, not the grid"
        );
        keys(&mut cx, &["escape"]);
        assert!(cx.update(|cx| grid.read(cx).delegate().editor()).is_none());
        focused(&mut cx, "after the editor closes");
        // Discard drops the lines and goes on to page 2.
        act(&mut cx, Box::new(NextPage));
        act(&mut cx, Box::new(Confirm));
        assert_eq!((guard(&mut cx), pending(&mut cx)), (None, 0), "{engine:?}");
        shown(&mut cx, "301");
        focused(&mut cx, "after discard");
        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "1");
        // A new row's line number follows it when rows arrive after it
        // (the cached marks once kept the old place).
        let loaded = cx.update(|cx| grid.read(cx).delegate().data().rows.len());
        let line = |cx: &mut HeadlessAppContext, row| {
            cx.update(|cx| grid.read(cx).delegate().line_number(row, None))
        };
        cx.update(|cx| grid.update(cx, |s, _| s.delegate_mut().insert_row()));
        assert_eq!(line(&mut cx, loaded), Some(1), "{engine:?}");
        let more = cx.update(|cx| grid.read(cx).delegate().data().rows[..1].to_vec());
        cx.update(|cx| rt_app::components::data_grid::append_rows(&grid, more, cx));
        assert_eq!(
            (line(&mut cx, loaded), line(&mut cx, loaded + 1)),
            (None, Some(1)),
            "{engine:?}: the new row moved down one"
        );
        // Discard it: away and back reloads page 1.
        act(&mut cx, Box::new(NextPage));
        act(&mut cx, Box::new(Confirm));
        shown(&mut cx, "301");
        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "1");
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        // A staged line keeps the revision panel where it was scrolled
        // (the panel draws only the lines in view).
        cx.update(|cx| {
            grid.update(cx, |s, cx| {
                s.delegate_mut().selection_mut().click_row(0, false);
                s.delegate_mut().selection_mut().click_row(59, true);
                cx.notify();
            })
        });
        keys(&mut cx, &["backspace"]);
        assert_eq!(pending(&mut cx), 60, "{engine:?}");
        shot(&mut cx, handle, "revision-scroll");
        cx.update(|cx| w.read(cx).revision_scroll(Some(40)));
        shot(&mut cx, handle, "revision-scroll");
        assert_eq!(cx.update(|cx| w.read(cx).revision_scroll(None)), 40);
        cx.update(|cx| {
            grid.update(cx, |s, cx| {
                s.delegate_mut().selection_mut().click_row(100, false);
                cx.notify();
            })
        });
        keys(&mut cx, &["backspace"]);
        assert_eq!(pending(&mut cx), 61, "{engine:?}");
        shot(&mut cx, handle, "revision-scroll");
        assert_eq!(
            cx.update(|cx| w.read(cx).revision_scroll(None)),
            40,
            "{engine:?}: still at line 41"
        );
        act(&mut cx, Box::new(NextPage));
        act(&mut cx, Box::new(Confirm));
        shown(&mut cx, "301");
        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "1");
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });

        // ⌘S sends the revision; the gate's review sheet shows the
        // statements, and what runs (the query log) is exactly them.
        use rt_app::shell::actions::{IssueRevision, ToggleOnlyIfUnchanged};
        let asked = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).confirming());
        let logged = |cx: &mut HeadlessAppContext| -> Vec<String> {
            cx.update(|cx| {
                cx.global::<rt_app::backend::Backend>()
                    .service
                    .log_since(0)
                    .into_iter()
                    .map(|e| e.sql)
                    .collect()
            })
        };
        let label = |cx: &mut HeadlessAppContext| page(cx).unwrap().2.unwrap().rows[0][1].clone();
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(false, Some((0, 0)), cx)
        });
        stage_label(&mut cx, "r1");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        assert!(cx.update(|cx| w.read(cx).reviewing()), "{engine:?}");
        let checked = asked(&mut cx).unwrap();
        assert_eq!(checked.len(), 1, "{engine:?}: one row, one statement");
        assert!(
            checked[0].starts_with("UPDATE "),
            "{engine:?}: {}",
            checked[0]
        );
        // Cancel sends nothing; the line stays.
        let before = logged(&mut cx).len();
        act(&mut cx, Box::new(Cancel));
        wait_for(&mut cx, "the sheet to close", &|cx| asked(cx).is_none());
        assert_eq!(pending(&mut cx), 1, "{engine:?}");
        assert!(
            !logged(&mut cx)[before..]
                .iter()
                .any(|q| q.starts_with("UPDATE ")),
            "{engine:?}: cancelled, nothing sent"
        );
        // The checkbox asks again for the key-only statement, and back.
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(ToggleOnlyIfUnchanged));
        wait_for(&mut cx, "the key-only statement", &|cx| {
            asked(cx).is_some_and(|q| q != checked)
        });
        let key_only = asked(&mut cx).unwrap();
        assert!(
            key_only[0].len() < checked[0].len(),
            "{engine:?}: {key_only:?}"
        );
        act(&mut cx, Box::new(ToggleOnlyIfUnchanged));
        wait_for(&mut cx, "the checked statement", &|cx| {
            asked(cx).as_ref() == Some(&checked)
        });
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "review-sheet"));
        }
        act(&mut cx, Box::new(rt_app::shell::actions::CopyRevisionSql));
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(
            copied,
            Some(format!("{};", checked[0])),
            "{engine:?}: Copy SQL"
        );
        // Issue: the statement runs as shown, the line goes, the page is read again.
        let before = logged(&mut cx).len();
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the commit", &|cx| {
            pending(cx) == 0 && label(cx) == Value::text("r1")
        });
        let ran = logged(&mut cx);
        assert_eq!(
            ran[before..].iter().filter(|q| **q == checked[0]).count(),
            1,
            "{engine:?}: ran exactly as previewed: {:?}",
            &ran[before..]
        );
        // Revision 2, issued from the guard: it commits, then the page turns.
        stage_label(&mut cx, "row 1");
        act(&mut cx, Box::new(NextPage));
        assert_eq!(
            guard(&mut cx).as_deref(),
            Some("Revision 2 has 1 pending line")
        );
        act(&mut cx, Box::new(IssueRevision));
        assert_eq!(guard(&mut cx), None);
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        shown(&mut cx, "301");
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "1");
        assert_eq!(label(&mut cx), Value::text("row 1"), "{engine:?}: put back");
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });

        // ⌘S while a value is still being typed sends it
        // too, and committing leaves nothing staged behind (it used to drop
        // the typed value with the rest).
        let label_at = |cx: &mut HeadlessAppContext, row: usize| {
            page(cx).unwrap().2.unwrap().rows[row][1].clone()
        };
        let type_at = |cx: &mut HeadlessAppContext, row: usize, text: &str, enter: bool| {
            in_window(cx, &|w, _, cx| w.set_row_detail(true, Some((row, 0)), cx));
            act(cx, Box::new(EditRowValue { column: 1 }));
            let mut k = vec!["cmd-a".to_string()];
            k.extend(text.chars().map(|c| c.to_string()));
            if enter {
                k.push("enter".into());
            }
            let k: Vec<&str> = k.iter().map(String::as_str).collect();
            keys(cx, &k);
        };
        let (was0, was1) = (label_at(&mut cx, 0), label_at(&mut cx, 1));
        type_at(&mut cx, 0, "y0", true);
        type_at(&mut cx, 1, "y1", false);
        assert_eq!(
            pending(&mut cx),
            1,
            "{engine:?}: row 2 is still being typed"
        );
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        assert_eq!(
            asked(&mut cx).map(|q| q.len()),
            Some(2),
            "{engine:?}: the typed value is in the revision"
        );
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the commit", &|cx| {
            pending(cx) == 0 && label_at(cx, 1) == Value::text("y1")
        });
        assert_eq!(label_at(&mut cx, 0), Value::text("y0"), "{engine:?}");
        // Put both back.
        let back = |v: &Value| v.as_text().unwrap_or_default().to_string();
        type_at(&mut cx, 0, &back(&was0), true);
        type_at(&mut cx, 1, &back(&was1), true);
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(false, Some((1, 0)), cx)
        });
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the labels back", &|cx| {
            pending(cx) == 0 && label_at(cx, 1) == was1
        });
        assert_eq!(label_at(&mut cx, 0), was0, "{engine:?}");
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });

        // A key violation at row 3 of 5 rolls the whole revision
        // back and marks row 3; Discard asks first, then drops the lines.
        use rt_app::shell::actions::DiscardRevision;
        let grid = cx.update(|cx| w.read(cx).active_grid()).unwrap();
        let stage_at = |cx: &mut HeadlessAppContext, row: usize, column: usize, text: &str| {
            in_window(cx, &|w, _, cx| w.set_row_detail(true, Some((row, 0)), cx));
            act(cx, Box::new(EditRowValue { column }));
            let mut k = vec!["cmd-a".to_string()];
            k.extend(text.chars().map(|c| c.to_string()));
            k.push("enter".into());
            let k: Vec<&str> = k.iter().map(String::as_str).collect();
            keys(cx, &k);
            in_window(cx, &|w, _, cx| w.set_row_detail(false, Some((row, 0)), cx));
        };
        stage_at(&mut cx, 0, 1, "x0");
        stage_at(&mut cx, 1, 1, "x1");
        // Row 3's id to 4, which row 4 has.
        stage_at(&mut cx, 2, 0, "4");
        stage_at(&mut cx, 3, 1, "x3");
        stage_at(&mut cx, 4, 1, "x4");
        assert_eq!(pending(&mut cx), 5, "{engine:?}");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        assert_eq!(asked(&mut cx).unwrap().len(), 5, "{engine:?}");
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the failure", &|cx| {
            cx.update(|cx| grid.read(cx).delegate().failed().is_some())
        });
        let rows: Vec<bool> = cx.update(|cx| {
            let d = grid.read(cx).delegate();
            (0..5).map(|r| d.is_failed_row(r)).collect()
        });
        assert_eq!(
            rows,
            [false, false, true, false, false],
            "{engine:?}: row 3 marked"
        );
        assert_eq!(pending(&mut cx), 5, "{engine:?}: the lines stay");
        let (lines, note) = cx.update(|cx| w.read(cx).failed_lines(cx)).unwrap();
        assert_eq!(lines, [3], "{engine:?}");
        assert!(
            !note.is_empty() && !note.contains("expected 1"),
            "{engine:?}: {note}"
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "revision-failed"));
        }
        // Discard asks; Cancel keeps the lines; Discard drops them and the marks.
        act(&mut cx, Box::new(DiscardRevision));
        assert_eq!(guard(&mut cx).as_deref(), Some("Discard revision 5?"));
        act(&mut cx, Box::new(Cancel));
        assert_eq!(pending(&mut cx), 5, "{engine:?}");
        act(&mut cx, Box::new(DiscardRevision));
        act(&mut cx, Box::new(Confirm));
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        assert!(cx.update(|cx| grid.read(cx).delegate().failed().is_none()));
        // With nothing pending, ⌥⌘Z asks nothing.
        act(&mut cx, Box::new(DiscardRevision));
        assert_eq!(guard(&mut cx), None, "{engine:?}");
        // Nothing changed on the server: read again, rows 1 to 5 as they were.
        act(&mut cx, Box::new(NextPage));
        shown(&mut cx, "301");
        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "1");
        let first: Vec<(Value, Value)> = page(&mut cx).unwrap().2.unwrap().rows[..5]
            .iter()
            .map(|r| (r[0].clone(), r[1].clone()))
            .collect();
        let want: Vec<(Value, Value)> = (1..=5)
            .map(|i| {
                (
                    Value::text(&i.to_string()),
                    Value::text(&format!("row {i}")),
                )
            })
            .collect();
        assert_eq!(first, want, "{engine:?}: unchanged");
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((0, 0)), cx)
        });

        // A keyed SELECT's result edits and commits through the same
        // revision; a join's stays read-only with its reason.
        use rt_app::shell::actions::{NewSqlTab, RunStatement};
        act(&mut cx, Box::new(NewSqlTab));
        let sql_editor = cx.update(|cx| w.read(cx).editor()).unwrap();
        let run_sql = |cx: &mut HeadlessAppContext, sql: &str| {
            cx.update_window(handle, |_, window, cx| {
                sql_editor.update(cx, |e, cx| {
                    e.set_value(sql, window, cx);
                    e.focus(window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            act(cx, Box::new(RunStatement));
        };
        let result = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).result_grid(0));
        let edit_result = |cx: &mut HeadlessAppContext, row: usize, col: usize, text: &str| {
            let g = result(cx).unwrap();
            cx.update_window(handle, |_, window, cx| {
                g.update(cx, |s, cx| {
                    s.delegate_mut()
                        .selection_mut()
                        .click_cell(rt_app::model::grid::Pos { row, col }, false);
                    gpui_kit::Focusable::focus_handle(s, cx).focus(window, cx);
                    cx.notify();
                })
            })
            .unwrap();
            let mut k: Vec<String> = text.chars().map(|c| c.to_string()).collect();
            k.push("enter".into());
            let k: Vec<&str> = k.iter().map(String::as_str).collect();
            keys(cx, &k);
        };
        // MySQL's table is in another database than the connection's.
        let table = match engine {
            Engine::Postgres | Engine::Sqlite => "rt_pages",
            _ => "rt_ws_pages.rt_pages",
        };
        let sql = format!("SELECT id, label FROM {table} WHERE id <= 3 ORDER BY id");
        let sql = sql.as_str();
        run_sql(&mut cx, sql);
        wait_for(&mut cx, "the result to be editable", &|cx| {
            result(cx).is_some_and(|g| cx.update(|cx| g.read(cx).delegate().is_editable()))
        });
        assert_eq!(cx.update(|cx| w.read(cx).result_read_only()), None);
        edit_result(&mut cx, 1, 1, "z");
        assert_eq!(pending(&mut cx), 1, "{engine:?}: counted in a SQL tab");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        assert!(asked(&mut cx).unwrap()[0].starts_with("UPDATE "));
        act(&mut cx, Box::new(Confirm));
        // Committed: the statement ran again and shows the server's rows.
        wait_for(&mut cx, "the result read again", &|cx| {
            pending(cx) == 0
                && cx
                    .update(|cx| w.read(cx).result_rows(0, cx))
                    .get(1)
                    .map(|r| r[1].clone())
                    == Some(Value::text("z"))
        });
        assert_eq!(cx.update(|cx| w.read(cx).result_rows(0, cx)).len(), 3);
        // A new run with lines pending asks; Discard drops them and runs.
        edit_result(&mut cx, 1, 1, "row 2");
        run_sql(&mut cx, sql);
        assert_eq!(
            guard(&mut cx).as_deref(),
            Some("Revision 6 has 1 pending line")
        );
        act(&mut cx, Box::new(Cancel));
        assert_eq!(pending(&mut cx), 1, "{engine:?}");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "put back", &|cx| {
            pending(cx) == 0
                && cx
                    .update(|cx| w.read(cx).result_rows(0, cx))
                    .get(1)
                    .map(|r| r[1].clone())
                    == Some(Value::text("row 2"))
        });
        // Closing the SQL tab with lines pending asks; Cancel keeps them.
        edit_result(&mut cx, 1, 1, "q");
        act(&mut cx, Box::new(CloseTab));
        assert!(guard(&mut cx).is_some(), "{engine:?}: closing asks");
        act(&mut cx, Box::new(Cancel));
        assert_eq!(pending(&mut cx), 1, "{engine:?}");
        act(&mut cx, Box::new(DiscardRevision));
        act(&mut cx, Box::new(Confirm));
        assert_eq!(pending(&mut cx), 0, "{engine:?}");
        // A result paused at the row cap edits too: issuing drops the rest
        // of the run, and the result reads again up to the cap.
        cx.update(|cx| rt_app::storage::settings::update(cx, |s| s.row_cap = 2));
        run_sql(&mut cx, sql);
        wait_for(&mut cx, "the paused result to be editable", &|cx| {
            result(cx).is_some_and(|g| cx.update(|cx| g.read(cx).delegate().is_editable()))
        });
        edit_result(&mut cx, 0, 1, "p");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        let first_label = |cx: &mut HeadlessAppContext| {
            let rows = cx.update(|cx| w.read(cx).result_rows(0, cx));
            (rows.len(), rows.first().map(|r| r[1].clone()))
        };
        wait_for(&mut cx, "read again to the cap", &|cx| {
            pending(cx) == 0 && first_label(cx) == (2, Some(Value::text("p")))
        });
        edit_result(&mut cx, 0, 1, "row 1");
        act(&mut cx, Box::new(IssueRevision));
        wait_for(&mut cx, "the review sheet", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "put back", &|cx| {
            pending(cx) == 0 && first_label(cx) == (2, Some(Value::text("row 1")))
        });
        cx.update(|cx| rt_app::storage::settings::update(cx, |s| s.row_cap = 10_000));
        // A join: read-only, and why.
        run_sql(
            &mut cx,
            &format!(
                "SELECT a.id, b.label FROM {table} a JOIN {table} b ON b.id = a.id WHERE a.id <= 2"
            ),
        );
        wait_for(&mut cx, "the join's reason", &|cx| {
            cx.update(|cx| w.read(cx).result_read_only()).is_some()
        });
        assert_eq!(
            cx.update(|cx| w.read(cx).result_read_only()),
            Some(rt_core::ReadOnlyReason::Join),
            "{engine:?}"
        );
        let joined = result(&mut cx).unwrap();
        assert!(!cx.update(|cx| joined.read(cx).delegate().is_editable()));
        act(&mut cx, Box::new(CloseTab));
        assert!(page(&mut cx).is_some(), "{engine:?}: back on the table");

        // Each read-only reason shows its banner over the grid.
        let banner = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).read_only_banner(cx));
        assert_eq!(banner(&mut cx), None, "{engine:?}: rt_pages edits");
        // Safe mode Read only: read again, the page can't be edited.
        let mode = current(&mut cx).cfg.safe_mode;
        let name = current(&mut cx).cfg.name.clone();
        in_window(&mut cx, &|w, _, cx| w.set_safe_mode(SafeMode::ReadOnly, cx));
        act(&mut cx, Box::new(rt_app::shell::actions::ReloadPage));
        let want = format!("{name} is in Read only safe mode, so nothing can be changed here.");
        wait_for(&mut cx, "the safe mode banner", &|cx| {
            banner(cx).as_ref() == Some(&want)
                && !cx.update(|cx| grid.read(cx).delegate().is_editable())
        });
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "read-only-banner"));
        }
        in_window(&mut cx, &|w, _, cx| w.set_safe_mode(mode, cx));
        act(&mut cx, Box::new(rt_app::shell::actions::ReloadPage));
        wait_for(&mut cx, "editable again", &|cx| {
            banner(cx).is_none() && cx.update(|cx| grid.read(cx).delegate().is_editable())
        });
        // A view, and a table with no key.
        for (kind, table, want) in [
            (ObjectKind::View, "rt_pages_v", "rt_pages_v is a view."),
            (
                ObjectKind::Table,
                "rt_nokey",
                "rt_nokey has no primary key or unique key, so a row can't be told apart.",
            ),
        ] {
            in_window(&mut cx, &|w, _, cx| {
                w.open_object(kind, schema.clone(), table, cx)
            });
            wait_for(&mut cx, want, &|cx| banner(cx).as_deref() == Some(want));
            act(&mut cx, Box::new(CloseTab));
        }
        // A result with a computed column.
        act(&mut cx, Box::new(NewSqlTab));
        let sql_editor = cx.update(|cx| w.read(cx).editor()).unwrap();
        cx.update_window(handle, |_, window, cx| {
            sql_editor.update(cx, |e, cx| {
                e.set_value(
                    format!("SELECT id, id + 1 AS next FROM {table} WHERE id <= 2"),
                    window,
                    cx,
                );
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        act(&mut cx, Box::new(RunStatement));
        wait_for(&mut cx, "the expression's banner", &|cx| {
            banner(cx).as_deref() == Some("A column here isn't a table column.")
        });
        act(&mut cx, Box::new(CloseTab));
        assert!(page(&mut cx).is_some(), "{engine:?}: back on the table");

        // The viewer on a SQL result's cell (Space once did nothing there):
        // the cut part, then the whole value by the row's key, the result
        // having passed the row-key check.
        let id = data.rows[1][0].grid_text().unwrap_or_default().to_string();
        act(&mut cx, Box::new(NewSqlTab));
        let sql_editor = cx.update(|cx| w.read(cx).editor()).unwrap();
        cx.update_window(handle, |_, window, cx| {
            sql_editor.update(cx, |e, cx| {
                e.set_value(
                    format!("SELECT id, big FROM {table} WHERE id = {id}"),
                    window,
                    cx,
                );
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        act(&mut cx, Box::new(RunStatement));
        wait_for(&mut cx, "the result checked editable", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .result_grid(0)
                    .is_some_and(|g| g.read(cx).delegate().editable().is_some())
            })
        });
        cx.update(|cx| {
            let g = w.read(cx).result_grid(0).unwrap();
            rt_app::components::data_grid::select(&g, cx, |s| {
                s.click_cell(rt_app::model::grid::Pos { row: 0, col: 1 }, false)
            });
        });
        act(&mut cx, Box::new(ViewCell));
        let first = cx.update(|cx| w.read(cx).viewer().map(|(c, b)| (c.to_string(), b.clone())));
        assert!(
            matches!(&first, Some((c, Body::Text(t)))
                if c == "big" && t.starts_with("abab") && t.ends_with('…') && t.len() < 5_000),
            "{engine:?}"
        );
        act(&mut cx, Box::new(LoadFullValue));
        wait_for(&mut cx, "the result's full value", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .viewer()
                    .is_some_and(|(_, b)| matches!(b, Body::Text(t) if t.len() > 5_000_000))
            })
        });
        act(&mut cx, Box::new(Confirm));
        act(&mut cx, Box::new(CloseTab));
        assert!(page(&mut cx).is_some(), "{engine:?}: back on the table");

        // Row 2's 5 MB text is cut in the grid; the viewer loads it
        // whole by the row's key.
        let Value::Truncated { prefix, total_len } = &data.rows[1][4] else {
            panic!(
                "{engine:?}: not cut: {:?}",
                data.rows[1][4].grid_text().map(|t| t.len())
            )
        };
        assert!(prefix.starts_with("abab") && prefix.len() == rt_core::CUT_KEEP);
        assert_eq!(*total_len, 5_242_883, "{engine:?}");
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(true, Some((1, 4)), cx)
        });
        act(&mut cx, Box::new(ViewCell));
        let first = cx.update(|cx| w.read(cx).viewer().map(|(_, b)| b.clone()));
        assert_eq!(first, Some(Body::Text(format!("{prefix}…"))));
        act(&mut cx, Box::new(LoadFullValue));
        wait_for(&mut cx, "the full value", &|cx| {
            cx.update(|cx| {
                w.read(cx)
                    .viewer()
                    .is_some_and(|(_, b)| matches!(b, Body::Text(t) if t.len() > 5_000_000))
            })
        });
        let full = cx.update(|cx| w.read(cx).viewer().map(|(_, b)| b.clone()));
        let Some(Body::Text(full)) = full else {
            panic!()
        };
        assert_eq!(full.len(), 5_242_883);
        assert!(
            full.starts_with("abab") && full.ends_with("abEND"),
            "{engine:?}"
        );
        act(&mut cx, Box::new(Confirm));

        // ⌘C copies the selected rectangle of shown columns as TSV.
        in_window(&mut cx, &|w, _, cx| {
            w.set_row_detail(false, Some((0, 0)), cx)
        });
        let extend = |to| Box::new(MoveSelection { to, extend: true });
        act(&mut cx, extend(Move::Down));
        act(&mut cx, extend(Move::Right));
        let cell = |r: usize, c: usize| data.rows[r][c].grid_text().unwrap().into_owned();
        let copied = cx.update(|cx| w.read(cx).selection_tsv(cx));
        assert_eq!(
            copied,
            Some(format!(
                "{}\t{}\n{}\t{}",
                cell(0, 0),
                cell(0, 1),
                cell(1, 0),
                cell(1, 1)
            ))
        );
        // A hidden column is left out: the same rectangle now reaches `doc`.
        act(&mut cx, Box::new(HideColumn { column: 1 }));
        let copied = cx.update(|cx| w.read(cx).selection_tsv(cx));
        let shown_rows: Vec<Vec<rt_core::Value>> = data.rows[..2]
            .iter()
            .map(|r| vec![r[0].clone(), r[2].clone()])
            .collect();
        let mut expected = Vec::new();
        rt_service::formats::tsv(&mut expected, &[], false, &shown_rows).unwrap();
        assert_eq!(copied.map(String::into_bytes), Some(expected));
        act(&mut cx, Box::new(ShowAllColumns));

        act(&mut cx, Box::new(NextPage));
        let (p, n, last) = shown(&mut cx, "301");
        assert_eq!((n, last, p.page), (300, Value::text("600"), 1));
        assert!(p.text().starts_with("Rows 301 to 600"), "{}", p.text());

        let key = page(&mut cx).unwrap().0;
        in_window(&mut cx, &|w, window, cx| {
            w.jump_to_page(&key, "3", window, cx)
        });
        let (p, n, last) = shown(&mut cx, "601");
        assert_eq!(
            (n, last),
            (100, Value::text("700")),
            "the last page is short"
        );
        assert!(!p.can_next(), "nothing after a short page");

        act(&mut cx, Box::new(CountRows));
        wait_for(&mut cx, "the count", &|cx| {
            page(cx).is_some_and(|(_, p, _)| p.count == Count::Known(700))
        });
        let p = page(&mut cx).unwrap().1;
        assert_eq!(p.text(), "Rows 601 to 700 of 700");
        assert_eq!(p.pages(), Some(3));

        act(&mut cx, Box::new(PreviousPage));
        shown(&mut cx, "301");

        // Id ascending (back to page 1), descending, then unsorted.
        let sort_id = || {
            Box::new(SortColumn {
                column: 0,
                add: false,
            })
        };
        act(&mut cx, sort_id());
        let (p, _, _) = shown(&mut cx, "1");
        assert_eq!(p.page, 0, "a new sort starts at page 1");
        act(&mut cx, sort_id());
        let (_, n, last) = shown(&mut cx, "700");
        assert_eq!((n, last), (300, Value::text("401")), "{engine:?}: id DESC");
        act(&mut cx, Box::new(NextPage));
        let (_, _, last) = shown(&mut cx, "400");
        assert_eq!(last, Value::text("101"), "the sort holds across pages");
        act(&mut cx, sort_id());
        shown(&mut cx, "1");

        // ⌘F, label contains "ROW 7": case ignored, 7, 70–79, 700.
        let estimate = page(&mut cx).unwrap().1.estimate;
        let filter_bar = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.filter_bar(window, cx))
            })
            .unwrap()
            .unwrap()
        };
        let edit = |cx: &mut HeadlessAppContext,
                    f: &dyn Fn(
            &mut rt_app::components::filter_bar::FilterBar,
            &mut Window,
            &mut gpui_kit::Context<rt_app::components::filter_bar::FilterBar>,
        )| {
            let b = filter_bar(cx);
            cx.update_window(handle, |_, window, cx| {
                b.update(cx, |b, cx| f(b, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        act(&mut cx, Box::new(ShowFilters));
        assert!(
            {
                let b = filter_bar(&mut cx);
                cx.update(|cx| b.read(cx).is_editing())
            },
            "⌘F opens the editor"
        );
        edit(&mut cx, &|b, window, cx| {
            let label = b.column_index("label").unwrap();
            b.set_column(0, label, cx);
            b.set_op(0, Op::Contains, cx);
            b.set_values(0, &["ROW 7"], window, cx);
        });
        act(&mut cx, Box::new(ApplyFilters));
        let (p, n, last) = shown(&mut cx, "7");
        assert_eq!((n, last), (12, Value::text("700")), "{engine:?}: contains");
        assert_eq!(p.text(), "Rows 1 to 12", "no estimate while filtered");
        act(&mut cx, Box::new(CountRows));
        wait_for(&mut cx, "the filtered count", &|cx| {
            page(cx).is_some_and(|(_, p, _)| p.count == Count::Known(12))
        });

        // Contains "7" (134 rows) and id ≥ 600: 20 rows; then the first
        // row's id as a quick filter.
        act(&mut cx, Box::new(AddFilter));
        edit(&mut cx, &|b, window, cx| {
            b.set_values(0, &["7"], window, cx);
            b.set_op(1, Op::Ge, cx);
            b.set_values(1, &["600"], window, cx);
        });
        act(&mut cx, Box::new(ApplyFilters));
        let (p, n, _) = shown(&mut cx, "607");
        assert_eq!(
            (n, p.count),
            (20, Count::Unknown),
            "a new filter forgets the count"
        );
        act(&mut cx, Box::new(FilterByCell { row: 0, column: 0 }));
        // The page before also starts at 607: wait for the one row.
        wait_for(&mut cx, "the quick filter", &|cx| {
            page(cx).is_some_and(|(_, p, _)| p.rows == Some(1))
        });
        let (_, n, _) = shown(&mut cx, "607");
        assert_eq!(n, 1, "{engine:?}: quick filter id = 607");
        let applied = {
            let b = filter_bar(&mut cx);
            cx.update(|cx| b.read(cx).applied().clone())
        };
        assert_eq!(applied.active().count(), 3);

        // Any of: label contains "row 7" or id ≥ 690 (143 rows).
        edit(&mut cx, &|b, window, cx| {
            b.remove_line(2, cx);
            b.set_values(1, &["690"], window, cx);
            b.set_any(true, cx);
            b.apply(cx);
        });
        let (_, n, _) = shown(&mut cx, "7");
        assert_eq!(n, 143, "{engine:?}: any of");

        // Nothing matches, then Clear: every row, the estimate back.
        edit(&mut cx, &|b, window, cx| {
            b.set_any(false, cx);
            b.set_values(1, &["100000"], window, cx);
            b.apply(cx);
        });
        wait_for(&mut cx, "no rows", &|cx| {
            page(cx).is_some_and(|(_, p, _)| p.rows == Some(0))
        });

        // Raw SQL. Two statements are refused, with the reason, and
        // nothing is applied; a condition filters; editing clears the reason.
        act(&mut cx, Box::new(ToggleRawFilter));
        let raw = |cx: &mut HeadlessAppContext, text: &'static str| {
            edit(cx, &|b, window, cx| {
                let f = b.raw_field(window, cx);
                f.update(cx, |f, cx| f.set_value(text, window, cx));
            })
        };
        let refused = |cx: &mut HeadlessAppContext| {
            let b = filter_bar(cx);
            cx.update(|cx| b.read(cx).refused())
        };
        raw(&mut cx, "1=1; DROP TABLE rt_pages");
        act(&mut cx, Box::new(ApplyFilters));
        assert_eq!(
            refused(&mut cx),
            Some(rt_sql::filter::RawRefused::Statements),
            "{engine:?}"
        );
        assert_eq!(page(&mut cx).unwrap().1.rows, Some(0), "nothing applied");
        raw(&mut cx, "id > 690 AND id <> 695 -- the last ten but on");
        // Typed: the field is focused, a keystroke edits it.
        press(&mut cx, handle, &["e"]);
        assert_eq!(refused(&mut cx), None, "editing clears the reason");
        press(&mut cx, handle, &["enter"]);
        let (_, n, last) = shown(&mut cx, "691");
        assert_eq!((n, last), (9, Value::text("700")), "{engine:?}: raw WHERE");
        let applied = {
            let b = filter_bar(&mut cx);
            cx.update(|cx| b.read(cx).applied().clone())
        };
        assert!(applied.raw.is_some() && applied.active().count() == 0);
        // Back to the lines without applying, closed, then ⌘F (or a click
        // on its chip): the condition is what is applied, so Raw SQL.
        act(&mut cx, Box::new(ToggleRawFilter));
        act(&mut cx, Box::new(CloseFilters));
        act(&mut cx, Box::new(ShowFilters));
        assert!(
            {
                let b = filter_bar(&mut cx);
                cx.update(|cx| b.read(cx).is_raw())
            },
            "an applied condition opens in Raw SQL"
        );
        act(&mut cx, Box::new(ClearFilters));
        let (p, n, _) = shown(&mut cx, "1");
        assert_eq!(n, 300);
        assert!(
            !{
                let b = filter_bar(&mut cx);
                cx.update(|cx| b.read(cx).is_shown())
            },
            "the bar hides"
        );
        assert_eq!(p.estimate, estimate, "the estimate is back");

        // An empty table, then a table whose page fails.
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "setup", cx)
        });
        // A run that failed before its cleanup may have left it.
        run(
            &mut cx,
            if mysql {
                "DROP TABLE IF EXISTS rt_ws_pages.rt_empty"
            } else {
                "DROP TABLE IF EXISTS rt_empty"
            },
        );
        run(
            &mut cx,
            if mysql {
                "CREATE TABLE rt_ws_pages.rt_empty (id INT PRIMARY KEY)"
            } else {
                "CREATE TABLE rt_empty (id INT PRIMARY KEY)"
            },
        );
        act(&mut cx, Box::new(Refresh));
        let note = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).table_note(cx));
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_empty", cx)
        });
        wait_for(&mut cx, "the empty table", &|cx| note(cx).is_some());
        assert_eq!(note(&mut cx).as_deref(), Some("No rows"), "{engine:?}");
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_missing", cx)
        });
        wait_for(&mut cx, "the failed page", &|cx| note(cx).is_some());
        let failed = note(&mut cx).unwrap();
        assert!(
            failed != "No rows" && !failed.is_empty(),
            "{engine:?}: {failed}"
        );

        // The Structure of `k_pk` as each engine's keys.sql makes it.
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "setup", cx)
        });
        let keys: &[&'static str] = match engine {
            Engine::Postgres => &[
                "DROP TABLE IF EXISTS k_pk",
                "CREATE TABLE k_pk (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL DEFAULT 'x', updated_at timestamptz DEFAULT now())",
                "CREATE OR REPLACE FUNCTION rt_touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.updated_at := now(); RETURN NEW; END $$",
                "CREATE TRIGGER k_pk_touch BEFORE UPDATE ON k_pk FOR EACH ROW EXECUTE FUNCTION rt_touch()",
            ],
            Engine::MySql => &[
                "CREATE TABLE rt_ws_pages.k_pk (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40) NOT NULL DEFAULT 'x', updated_at TIMESTAMP NULL)",
                "CREATE TRIGGER rt_ws_pages.k_pk_touch BEFORE UPDATE ON rt_ws_pages.k_pk FOR EACH ROW SET NEW.updated_at = NOW()",
            ],
            _ => &[
                "DROP TABLE IF EXISTS k_pk",
                "CREATE TABLE k_pk (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL DEFAULT 'x', updated_at TEXT)",
                "CREATE TRIGGER k_pk_touch AFTER UPDATE ON k_pk BEGIN UPDATE k_pk SET updated_at = datetime('now') WHERE id = NEW.id; END",
            ],
        };
        for sql in keys {
            run(&mut cx, sql);
        }
        act(&mut cx, Box::new(Refresh));
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "k_pk", cx)
        });
        act(&mut cx, Box::new(ShowStructure));
        wait_for(&mut cx, "the DDL", &|cx| {
            cx.update(|cx| w.read(cx).structure_ddl().is_some())
        });
        let sections = cx.update(|cx| w.read(cx).structure_sections(cx));
        let t = |s: &str| Some(s.to_string());
        // The default as each engine's catalog snapshot spells it.
        let (identity, timing, default) = match engine {
            Engine::Postgres => ("always identity", "BEFORE", "'x'::text"),
            Engine::MySql => ("identity", "BEFORE", "'x'"),
            _ => ("identity", "AFTER", "'x'"),
        };
        let column = |name: &str| {
            sections[0]
                .1
                .iter()
                .find(|r| r[0].as_deref() == Some(name))
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(sections[0].1.len(), 3, "{engine:?}: {sections:?}");
        assert_eq!(
            column("id")[2..5],
            [t("NOT NULL"), t(identity), t("PRIMARY")],
            "{engine:?}"
        );
        assert_eq!(
            column("name")[2..5],
            [t("NOT NULL"), t(default), t("")],
            "{engine:?}: {:?}",
            column("name")
        );
        assert_eq!(column("updated_at")[2], t("NULL"), "{engine:?}");
        assert_eq!(
            sections[1].1.len() + sections[2].1.len(),
            0,
            "{engine:?}: no index, no foreign key"
        );
        assert_eq!(
            sections[3].1,
            [vec![sections[3].1[0][0].clone(), t("PRIMARY KEY"), t("id")]]
        );
        assert_eq!(
            sections[4].1,
            [vec![t("k_pk_touch"), t(timing), t("UPDATE")]],
            "{engine:?}"
        );
        let ddl = cx
            .update(|cx| {
                w.read(cx)
                    .structure_ddl()
                    .map(|d| d.map(str::to_string).map_err(|e| e.to_string()))
            })
            .unwrap();
        let ddl = ddl.unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        let head = match engine {
            Engine::Postgres => {
                "CREATE TABLE \"public\".\"k_pk\" (\n    \"id\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL,"
            }
            Engine::MySql => "CREATE TABLE `k_pk` (\n  `id` bigint NOT NULL AUTO_INCREMENT,",
            _ => "CREATE TABLE k_pk (id INTEGER PRIMARY KEY AUTOINCREMENT,",
        };
        assert!(ddl.starts_with(head), "{engine:?}: {ddl}");
        assert_eq!(
            ddl.contains("CREATE TRIGGER"),
            engine == Engine::Sqlite,
            "{engine:?}: {ddl}"
        );
        // ⌘[ goes back to the rows.
        act(&mut cx, Box::new(ShowData));
        assert!(cx.update(|cx| w.read(cx).structure_sections(cx).is_empty()));
        assert!(current(&mut cx).browsing().is_some());

        // Left as found.
        let cleanup: &[&'static str] = match engine {
            Engine::MySql => &["DROP DATABASE rt_ws_pages"],
            Engine::Postgres => &[
                "DROP VIEW rt_pages_v",
                "DROP TABLE rt_nokey",
                "DROP TABLE rt_pages",
                "DROP TABLE rt_empty",
                "DROP TABLE k_pk",
                "DROP FUNCTION rt_touch()",
            ],
            _ => &[
                "DROP VIEW rt_pages_v",
                "DROP TABLE rt_nokey",
                "DROP TABLE rt_pages",
                "DROP TABLE rt_empty",
                "DROP TABLE k_pk",
            ],
        };
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "setup", cx)
        });
        for sql in cleanup {
            run(&mut cx, sql);
        }
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }

    // Connects that fail, each with its class.
    let mut bad = Vec::new();
    if let Some(url) = rt_testutil::url("RT_TEST_PG17") {
        let (user, host, port, _) = url_parts(&url);
        let mut cfg = sample().connections[0].clone();
        cfg.engine = Engine::Postgres;
        cfg.endpoint = Endpoint::Tcp {
            host: host.clone(),
            port,
        };
        cfg.user = Some(user);
        cfg.database = Some("postgres".into());
        cfg.tls = TlsConfig::default();
        cfg.ssh = None;
        cfg.secret = SecretRef::AskEveryTime;
        let mut refused = cfg.clone();
        // A port nothing listens on.
        refused.endpoint = Endpoint::Tcp { host, port: 1 };
        bad.push((cfg, "The server refused the user or password."));
        bad.push((refused, "Couldn't reach the server."));
    }
    for (mut cfg, title) in bad {
        cfg.id = ConnectionId::new();
        cx.update(|cx| {
            cx.global::<Backend>().secrets.clone().unwrap().hold(
                cfg.id,
                rt_service::SecretFor::Database,
                rt_core::Secret::new("not-the-password"),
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
        let state = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).workspace().current().unwrap().state.clone())
        };
        wait_for(&mut cx, title, &|cx| matches!(state(cx), State::Failed(_)));
        let State::Failed(e) = state(&mut cx) else {
            unreachable!()
        };
        match rt_app::model::connections::connect_result::failed(&e) {
            rt_app::model::connections::connect_result::Note::Failed { title: t, .. } => {
                assert_eq!(t, title, "{e:?}")
            }
            other => panic!("{other:?}"),
        }
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// Selection by keys and clicks, then the column layout
/// (drag to move and resize, hide), kept in `state.json` and back after a
/// "restart": a new window reading a new `Store`. Headless, on a real grid.
pub(super) fn grid_flow() -> Vec<PathBuf> {
    use gpui_kit::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point,
    };
    use rt_app::components::data_grid::DataGrid;
    use rt_app::model::grid::Kind;
    use rt_app::storage::store::AppState;

    let dir = std::env::temp_dir().join(format!("rt-grid-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let key = AppState::table_key(
        rt_core::ConnectionId::new(),
        Some("fleet"),
        Some("public"),
        "orders",
    );
    let mut cx = headless(Appearance::Film);
    // A grid as the workspace will open one: the layout from `state.json`,
    // and every change written back.
    let open = |cx: &mut HeadlessAppContext| {
        let (dir, key) = (dir.clone(), key.clone());
        let handle = cx
            .update(|cx| {
                views::open_window("grid", cx, None, move |window, cx| {
                    let layout = Store::new(&dir).load_state().unwrap().value.layout(&key);
                    let save: rt_app::components::data_grid::OnLayout =
                        std::rc::Rc::new(move |layout, _| {
                            let store = Store::new(&dir);
                            let mut state = store.load_state().unwrap().value;
                            state.set_layout(&key, layout.clone());
                            store.save_state(&state).unwrap();
                        });
                    let table = DataGrid::state(orders_page(200), layout, Some(save), window, cx);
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
        (handle, table)
    };
    let (handle, table) = open(&mut cx);
    // A grid made wider draws its header for the columns it now shows, as
    // its rows: the table culls the header by its width at the last paint,
    // so the grid asks for one more frame (it once asked with
    // `refresh` while drawing, which does nothing, and the revision panel
    // closing left the last header cells blank).
    {
        let view = cx
            .update_window(handle, |root, _, cx| {
                let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
                main.read(cx).view.clone().downcast::<GridShot>().unwrap()
            })
            .unwrap();
        let headers = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| table.read(cx).delegate().take_drawn_headers())
        };
        // Frames as the platform delivers them: callbacks asked for, then a
        // draw if the window is dirty.
        let frame = |cx: &mut HeadlessAppContext| {
            cx.update_window(handle, |_, window, cx| {
                window.simulate_next_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let width = |cx: &mut HeadlessAppContext, w: Option<f32>| {
            cx.update(|cx| {
                view.update(cx, |v, cx| {
                    v.width = w;
                    cx.notify();
                })
            });
            cx.run_until_parked();
        };
        let last = |h: &[usize]| h.iter().max().copied();
        // Opened at the window's width: every column's header.
        let wide = last(&headers(&mut cx));
        // Each change: one frame at the old width, then the next.
        width(&mut cx, Some(360.));
        headers(&mut cx);
        frame(&mut cx);
        let narrow = last(&headers(&mut cx));
        assert!(narrow < wide, "{narrow:?} < {wide:?}");
        width(&mut cx, None);
        headers(&mut cx);
        frame(&mut cx);
        let after = headers(&mut cx);
        assert_eq!(
            last(&after),
            wide,
            "the widened header's next frame: {after:?}"
        );
    }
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
    // Mouse down at `from`, moved through `to` (a drag when they differ), up.
    let mouse =
        |cx: &mut HeadlessAppContext, from: (f32, f32), to: (f32, f32), modifiers: Modifiers| {
            let (a, b) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
            let mut events = vec![PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: a,
                modifiers,
                click_count: 1,
                first_mouse: false,
            })];
            if a != b {
                for t in [0.25, 0.5, 1.0] {
                    events.push(PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t),
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }));
                }
            }
            events.push(PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: b,
                modifiers,
                click_count: 1,
            }));
            for e in events {
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.dispatch_event(e, cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        };
    // The left edge of the table's column `ix` (0 is the gutter), and its width.
    let edge = |cx: &mut HeadlessAppContext, ix: usize| {
        cx.update(|cx| {
            let t = table.read(cx);
            let w = |i| f32::from(t.col_width(i).unwrap());
            ((0..ix).map(w).sum::<f32>(), w(ix))
        })
    };
    let y = |row: Option<usize>| match row {
        Some(r) => 30.0 + 26.0 * r as f32 + 13.0,
        None => 15.0,
    };
    // A click in the middle of data column `col` (0-based), or of the gutter.
    let click =
        |cx: &mut HeadlessAppContext, col: Option<usize>, row: Option<usize>, m: Modifiers| {
            let (left, w) = edge(cx, col.map_or(0, |c| c + 1));
            let at = (left + w / 2.0, y(row));
            mouse(cx, at, at, m);
        };
    let sel = |cx: &mut HeadlessAppContext| cx.update(|cx| *table.read(cx).delegate().selection());
    let span = |cx: &mut HeadlessAppContext| {
        let s = sel(cx);
        (
            s.kind,
            (s.anchor.row, s.anchor.col),
            (s.active.row, s.active.col),
        )
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let none = Modifiers::default();

    // Clicks: a cell (customer, 3rd row), ⇧-click (total, 5th row).
    click(&mut cx, Some(1), Some(2), none);
    assert_eq!(
        span(&mut cx),
        (Kind::Cells, (2, 1), (2, 1)),
        "click selects the cell"
    );
    click(&mut cx, Some(3), Some(4), shift);
    assert_eq!(
        span(&mut cx),
        (Kind::Cells, (2, 1), (4, 3)),
        "⇧-click extends"
    );
    // Row numbers.
    click(&mut cx, None, Some(6), none);
    click(&mut cx, None, Some(8), shift);
    assert_eq!(span(&mut cx).0, Kind::Rows);
    assert!(sel(&mut cx).row_selected(7) && !sel(&mut cx).row_selected(9));
    // The row's empty space past its last column selects the row, in the
    // grid's own selection, and the table's row selection stays off
    // (it once painted a row the row detail didn't see).
    // Two columns shown, so the rows have empty space at their end.
    let act = |cx: &mut HeadlessAppContext, a: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle, |_, window, cx| window.dispatch_action(a, cx))
            .unwrap();
        cx.run_until_parked();
    };
    let all = cx.update(|cx| table.read(cx).delegate().data().columns.len());
    for column in 2..all {
        act(
            &mut cx,
            Box::new(rt_app::shell::actions::HideColumn { column }),
        );
    }
    assert_eq!(cx.update(|cx| table.read(cx).delegate().shown().len()), 2);
    let (left, w) = edge(&mut cx, 2);
    let at = (left + w + 40.0, y(Some(10)));
    let viewport = cx
        .update_window(handle, |_, window, _| {
            f32::from(window.viewport_size().width)
        })
        .unwrap();
    assert!(at.0 < viewport - 20.0, "the fixture leaves space: {at:?}");
    mouse(&mut cx, at, at, none);
    assert_eq!(span(&mut cx).0, Kind::Rows, "empty space selects the row");
    assert!(sel(&mut cx).row_selected(10) && !sel(&mut cx).row_selected(9));
    assert_eq!(cx.update(|cx| table.read(cx).selected_row()), None);
    // A cell's press stays the cell's.
    click(&mut cx, Some(1), Some(2), none);
    assert_eq!(span(&mut cx), (Kind::Cells, (2, 1), (2, 1)));
    act(&mut cx, Box::new(rt_app::shell::actions::ShowAllColumns));
    // ⌥-click a header selects the column; a plain one doesn't.
    click(&mut cx, Some(2), None, alt);
    assert_eq!(span(&mut cx).0, Kind::Columns);
    assert!(sel(&mut cx).column_selected(2));
    click(&mut cx, Some(0), None, none);
    assert!(
        sel(&mut cx).column_selected(2),
        "a plain header click is for sorting"
    );

    // Keys (the click gave the grid focus).
    click(&mut cx, Some(0), Some(0), none);
    keys(&mut cx, "down down right");
    assert_eq!(span(&mut cx), (Kind::Cells, (2, 1), (2, 1)), "arrows move");
    keys(&mut cx, "shift-down shift-right");
    assert_eq!(
        span(&mut cx),
        (Kind::Cells, (2, 1), (3, 2)),
        "⇧ arrows extend"
    );
    keys(&mut cx, "escape");
    assert_eq!(
        span(&mut cx),
        (Kind::Cells, (3, 2), (3, 2)),
        "Esc collapses"
    );
    keys(&mut cx, "pagedown");
    let paged = sel(&mut cx).active.row;
    assert!(paged > 10, "a screen of rows: {paged}");
    keys(&mut cx, "pageup");
    assert_eq!(sel(&mut cx).active.row, 3, "and back");
    keys(&mut cx, "end");
    assert_eq!(sel(&mut cx).active.row, 199, "End: the last row");
    keys(&mut cx, "home");
    assert_eq!(sel(&mut cx).active.row, 0, "Home: the first row");
    keys(&mut cx, "cmd-down cmd-right");
    assert_eq!(span(&mut cx).2, (199, 6), "⌘↓ ⌘→");
    keys(&mut cx, "cmd-up cmd-left");
    assert_eq!(span(&mut cx).2, (0, 0), "⌘↑ ⌘←");
    keys(&mut cx, "cmd-shift-right");
    assert_eq!(span(&mut cx), (Kind::Cells, (0, 0), (0, 6)), "⇧⌘→ extends");
    keys(&mut cx, "shift-space");
    assert_eq!(span(&mut cx).0, Kind::Rows, "⇧Space");
    keys(&mut cx, "ctrl-space");
    assert_eq!(span(&mut cx).0, Kind::Columns, "⌃Space");
    keys(&mut cx, "cmd-a");
    assert_eq!(span(&mut cx).0, Kind::All, "⌘A");
    assert!(sel(&mut cx).contains(199, 6));
    keys(&mut cx, "end");
    // The active cell is scrolled into view.
    let offset = cx.update(|cx| {
        table
            .read(cx)
            .vertical_scroll_handle
            .0
            .borrow()
            .base_handle
            .offset()
            .y
    });
    assert!(offset < px(-100.), "scrolled to the last row: {offset:?}");

    // The column layout. Back to the top left first.
    keys(&mut cx, "home cmd-left");
    let shown = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let t = table.read(cx);
            t.delegate()
                .shown()
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        })
    };
    // Each of the first rows as header → value, whatever the order.
    let values = |cx: &mut HeadlessAppContext| {
        let (headers, rows) = cx.update(|cx| table.read(cx).dump_range(0..6, cx));
        rows.into_iter()
            .map(|r| {
                headers
                    .iter()
                    .cloned()
                    .zip(r)
                    .collect::<std::collections::BTreeMap<_, _>>()
            })
            .collect::<Vec<_>>()
    };
    let before = values(&mut cx);
    assert_eq!(shown(&mut cx)[..4], ["id", "customer", "status", "total"]);

    // A header click asks for a sort (the workspace runs it); ⇧ adds
    // a key; ⌥ selects instead; a drag (below) moves, never sorts.
    let sorts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update(|cx| {
        let sorts = sorts.clone();
        cx.on_action(move |a: &rt_app::shell::actions::SortColumn, _| {
            sorts.borrow_mut().push((a.column, a.add))
        });
    });
    click(&mut cx, Some(3), None, none);
    click(&mut cx, Some(1), None, shift);
    click(&mut cx, Some(2), None, alt);
    assert_eq!(*sorts.borrow(), [(3, false), (1, true)]);
    let measured = edge(&mut cx, 2).1;
    assert!(
        (60.0..=320.0).contains(&measured),
        "measured from the first page: {measured}"
    );
    // Drag the "total" header onto "customer"'s left edge.
    let (total, w) = edge(&mut cx, 4);
    let (customer, _) = edge(&mut cx, 2);
    mouse(
        &mut cx,
        (total + w / 2.0, 15.0),
        (customer + 6.0, 15.0),
        none,
    );
    assert_eq!(
        shown(&mut cx)[..4],
        ["id", "total", "customer", "status"],
        "dragged"
    );
    assert_eq!(sorts.borrow().len(), 2, "a drag doesn't sort");
    assert_eq!(
        values(&mut cx),
        before,
        "every value stays under its header"
    );
    // Hide "status" (the header menu's action).
    cx.update_window(handle, |_, window, cx| {
        window.dispatch_action(
            Box::new(rt_app::shell::actions::HideColumn { column: 2 }),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(shown(&mut cx)[..3], ["id", "total", "customer"], "hidden");
    // Drag the right edge of "customer" 80px wider.
    let (left, w) = edge(&mut cx, 3);
    mouse(
        &mut cx,
        (left + w - 1.0, 15.0),
        (left + w + 79.0, 15.0),
        none,
    );
    let wider = edge(&mut cx, 3).1;
    assert!((wider - (w + 80.0)).abs() < 2.0, "resized: {w} → {wider}");

    // Restart: a new window reading `state.json` again.
    let saved = Store::new(&dir).load_state().unwrap().value.layout(&key);
    assert_eq!(saved.hidden, ["status"]);
    assert!(saved.widths.contains_key("customer"));
    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
    let (_, table) = open(&mut cx);
    let shown = cx.update(|cx| {
        let t = table.read(cx);
        t.delegate()
            .shown()
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        shown[..3],
        ["id", "total", "customer"],
        "order and hiding came back"
    );
    let width = cx.update(|cx| f32::from(table.read(cx).col_width(3).unwrap()));
    assert!((width - wider).abs() < 0.5, "width came back: {width}");
    let _ = std::fs::remove_dir_all(&dir);
    Vec::new()
}
