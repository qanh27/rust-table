//! Import and export.

use super::*;

/// Import CSV: the sheet from the sidebar, its mapping by
/// name, the confirmation's rows, the open tab read again, a bad row
/// stopping (nothing stays) then skipped, and a file that isn't text. On
/// SQLite, Postgres 17 and MySQL 8.4, in Confirm writes.
pub(super) fn import_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::transfer::import::Choice;
    use rt_app::model::workspace::{Activity, ObjectKind, State};
    use rt_app::shell::actions::{Cancel, CancelImport, Confirm, ImportChoice, Refresh};
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-import-flow-{}", std::process::id()));
    let configs = flow_configs(&dir, "import-flow", SafeMode::ConfirmWrites);
    let files = dir.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let good = files.join("people.csv");
    std::fs::write(&good, "name,id\nalpha,1\nbeta,2\n,3\n").unwrap();
    let ragged = files.join("ragged.csv");
    std::fs::write(&ragged, "id,name\n10,k\n11\n12,m\n").unwrap();
    let binary = files.join("bad.csv");
    std::fs::write(&binary, b"id,name\n1,\xff\xfe\n").unwrap();
    let empty = files.join("empty.csv");
    std::fs::write(&empty, "id,name\n").unwrap();
    // Long enough to cancel as it runs (ids clear of the others).
    let big = files.join("big.csv");
    let mut text = String::from("id,name\n");
    for i in 1001..=60_000 {
        text.push_str(&format!("{i},n{i}\n"));
    }
    std::fs::write(&big, text).unwrap();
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
        cfg.name = format!("import-{}", engine.info().name);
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
        let asked = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).confirming());
        // Runs `sql` in the SQL tab shown, saying yes if asked.
        let run = |cx: &mut HeadlessAppContext, sql: &str| {
            let sql = sql.to_string();
            in_window(cx, &|w, window, cx| w.run(&sql, window, cx));
            wait_for(cx, "asked or done", &|cx| {
                asked(cx).is_some()
                    || !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            if asked(cx).is_some() {
                act(cx, Box::new(Confirm));
            }
            wait_for(cx, &sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            let a = current(cx).activity().clone();
            assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
        };
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "q", cx)
        });
        let q = |name: &str| {
            if engine == Engine::MySql {
                format!("rt_ws_import.{name}")
            } else {
                name.to_string()
            }
        };
        if engine == Engine::MySql {
            run(&mut cx, "CREATE DATABASE IF NOT EXISTS rt_ws_import");
        }
        let twice = if engine == Engine::Postgres {
            "INT GENERATED ALWAYS AS (id * 2) STORED"
        } else {
            "INT GENERATED ALWAYS AS (id * 2)"
        };
        for sql in [
            format!("DROP TABLE IF EXISTS {}", q("rt_imp")),
            format!(
                "CREATE TABLE {} (id INT PRIMARY KEY, name VARCHAR(20), \
                 note VARCHAR(20) DEFAULT 'x', twice {twice})",
                q("rt_imp")
            ),
        ] {
            run(&mut cx, &sql);
        }
        if engine == Engine::MySql {
            in_window(&mut cx, &|w, window, cx| {
                w.open_picker_named(false, window, cx)
            });
            wait_for(&mut cx, "the databases", &|cx| {
                cx.update(|cx| w.read(cx).picker_rows())
                    .is_some_and(|rows| rows.iter().any(|r| r == "rt_ws_import"))
            });
            in_window(&mut cx, &|w, window, cx| {
                w.picker_filter("rt_ws_import", window, cx);
                w.choose(window, cx);
            });
        } else {
            act(&mut cx, Box::new(Refresh));
        }
        wait_for(&mut cx, "rt_imp in the list", &|cx| {
            current(cx)
                .catalog
                .objects()
                .iter()
                .any(|o| o.name == "rt_imp")
        });
        let conn = cfg.name.clone();
        // The table's tab, open: the import's rows show in it.
        let schema = (engine == Engine::Postgres).then(|| "public".to_string());
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_imp", cx)
        });
        let rows = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(_, _, d)| d)
                .map(|d| d.rows.len())
        };
        wait_for(&mut cx, "rt_imp's rows", &|cx| rows(cx) == Some(0));
        let sheet = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).import_sheet());
        let cell = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).import_cell());
        let note = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).confirm_note());
        let failed = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).failure());
        let open = |cx: &mut HeadlessAppContext, path: &std::path::Path| {
            let path = path.to_path_buf();
            in_window(cx, &|w, window, cx| {
                w.select_object("rt_imp", cx);
                w.focus_sidebar(window, cx);
                w.import_file(path.clone(), window, cx);
            });
            wait_for(cx, "the sheet read", &|cx| {
                sheet(cx).is_some_and(|s| s.summary.is_some() || s.error.is_some())
            });
            sheet(cx).unwrap()
        };

        // The file, mapped by name; the confirmation counts its rows.
        let s = open(&mut cx, &good);
        let line = |c: &str, what: &str| (c.to_string(), what.to_string());
        assert_eq!(
            s,
            rt_app::views::workspace::ImportShown {
                title: "Import into rt_imp".into(),
                scope: format!("{conn} · people.csv · 26 bytes"),
                lines: vec![
                    line("id", "2 · id"),
                    line("name", "1 · name"),
                    line("note", "Skip"),
                    line("twice", "generated"),
                ],
                summary: Some("2 of 4 columns from the file; the rest take their defaults.".into()),
                rows: Some(3),
                misfit: None,
                empty: None,
                error: None,
                can_import: true,
            },
            "{engine:?}"
        );
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "import-sheet-film"));
        }
        // Nothing mapped: Import is off.
        for c in 0..2 {
            in_window(&mut cx, &|w, window, cx| {
                w.map_import_column(c, None, window, cx)
            });
        }
        assert!(!sheet(&mut cx).unwrap().can_import);
        in_window(&mut cx, &|w, window, cx| {
            w.map_import_column(0, Some(1), window, cx);
            w.map_import_column(1, Some(0), window, cx);
        });
        act(&mut cx, Box::new(Confirm));
        assert_eq!(sheet(&mut cx), None, "the sheet closes");
        wait_for(&mut cx, "the confirmation", &|cx| asked(cx).is_some());
        assert_eq!(
            note(&mut cx).as_deref(),
            Some("× 3 rows into rt_imp · one transaction")
        );
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the import", &|cx| {
            cell(cx).is_some_and(|c| c.contains("imported"))
        });
        assert_eq!(
            cell(&mut cx).as_deref(),
            Some("people.csv · 3 rows imported")
        );
        wait_for(&mut cx, "the tab read again", &|cx| rows(cx) == Some(3));
        let page = cx
            .update(|cx| w.read(cx).table_page(cx))
            .and_then(|(_, _, d)| d)
            .unwrap();
        let mut got: Vec<String> = page.rows.iter().map(|r| format!("{:?}", &r[..4])).collect();
        got.sort();
        assert!(got[2].contains("Null"), "row 3's empty name: {got:?}");
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "import-done-film"));
        }

        // A row that doesn't fit: the preview says so; Stop rolls back.
        let s = open(&mut cx, &ragged);
        assert_eq!(
            s.misfit.as_deref(),
            Some("Row 3 has 1 field; the first row has 2."),
            "{engine:?}"
        );
        act(&mut cx, Box::new(ImportChoice(Choice::Batches(true))));
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the confirmation", &|cx| asked(cx).is_some());
        assert_eq!(
            note(&mut cx).as_deref(),
            Some("× 3 rows into rt_imp · batches of 1,000")
        );
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the failure notice", &|cx| failed(cx).is_some());
        assert_eq!(failed(&mut cx).unwrap().0, "Couldn't import into rt_imp");
        assert_eq!(
            cx.update(|cx| w.read(cx).failure_lines()),
            Some((None, Some("Nothing was imported.".to_string())))
        );
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "import-failed-film"));
        }
        act(&mut cx, Box::new(Cancel));
        assert!(failed(&mut cx).is_none());
        assert_eq!(rows(&mut cx), Some(3), "nothing stays");

        // Skip the row: the others go in.
        open(&mut cx, &ragged);
        act(&mut cx, Box::new(ImportChoice(Choice::SkipBad(true))));
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the confirmation", &|cx| asked(cx).is_some());
        act(&mut cx, Box::new(Confirm));
        wait_for(&mut cx, "the import", &|cx| {
            cell(cx).is_some_and(|c| c.contains("imported"))
        });
        assert_eq!(
            cell(&mut cx).as_deref(),
            Some("ragged.csv · 2 rows imported · 1 skipped")
        );
        wait_for(&mut cx, "the tab read again", &|cx| rows(cx) == Some(5));

        // Not text: the sheet says why, and Import is off.
        let s = open(&mut cx, &binary);
        assert!(
            s.error
                .as_deref()
                .is_some_and(|e| e.starts_with("Couldn't read bad.csv: It isn't UTF-8 text")),
            "{s:?}"
        );
        assert!(!s.can_import);
        act(&mut cx, Box::new(Cancel));
        assert_eq!(sheet(&mut cx), None);

        // An empty file: nothing to import.
        let s = open(&mut cx, &empty);
        assert_eq!((s.rows, s.can_import), (Some(0), false), "{engine:?}");
        assert_eq!(s.empty, Some("The file has no rows."), "{engine:?}");
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "import-empty-film"));
        }
        act(&mut cx, Box::new(Cancel));

        // A sheet closed before its file was read, and another opened at
        // once: only the new sheet's read is its preview.
        let (first, second) = (binary.clone(), empty.clone());
        in_window(&mut cx, &|w, window, cx| {
            w.select_object("rt_imp", cx);
            w.focus_sidebar(window, cx);
            w.import_file(first.clone(), window, cx);
            w.close_import_sheet(window, cx);
            w.import_file(second.clone(), window, cx);
        });
        wait_for(&mut cx, "the second sheet read", &|cx| {
            sheet(cx).is_some_and(|s| s.rows.is_some() || s.error.is_some())
        });
        let s = sheet(&mut cx).unwrap();
        assert!(s.scope.contains("empty.csv"), "{s:?}");
        assert_eq!((s.error, s.rows), (None, Some(0)), "its own preview");
        act(&mut cx, Box::new(Cancel));

        // Running, then cancelled. In one transaction nothing stays;
        // with batches, the committed ones do.
        let thousands = |text: &str| -> u64 {
            text.chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        };
        let start_big = |cx: &mut HeadlessAppContext, batches: bool| {
            open(cx, &big);
            act(cx, Box::new(ImportChoice(Choice::SkipBad(false))));
            act(cx, Box::new(ImportChoice(Choice::Batches(batches))));
            act(cx, Box::new(Confirm));
            wait_for(cx, "the confirmation", &|cx| asked(cx).is_some());
            act(cx, Box::new(Confirm));
        };
        let so_far = |cx: &mut HeadlessAppContext| -> Option<u64> {
            let c = cell(cx)?;
            let n = c.strip_prefix("big.csv · ")?.strip_suffix(" rows")?;
            Some(thousands(n))
        };
        start_big(&mut cx, false);
        wait_for(&mut cx, "rows so far", &|cx| so_far(cx).is_some());
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "import-running-film"));
        }
        act(&mut cx, Box::new(CancelImport));
        wait_for(&mut cx, "the cancel", &|cx| {
            cell(cx).as_deref() == Some("Import cancelled · nothing changed")
        });
        start_big(&mut cx, true);
        wait_for(&mut cx, "a batch in", &|cx| {
            so_far(cx).is_some_and(|n| n > 1_000)
        });
        act(&mut cx, Box::new(CancelImport));
        wait_for(&mut cx, "the cancel", &|cx| {
            cell(cx).is_some_and(|c| c.starts_with("Import cancelled · "))
        });
        let text = cell(&mut cx).unwrap();
        assert!(text.ends_with(" rows stay"), "{engine:?}: {text}");
        let kept = thousands(&text);
        assert!(kept >= 1_000 && kept % 1_000 == 0, "{engine:?}: {text}");
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "import-cancelled-film"));
        }
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "q", cx)
        });
        act(&mut cx, Box::new(rt_app::shell::actions::NewSqlTab));
        let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
        let count = format!("SELECT COUNT(*) FROM {}", q("rt_imp"));
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_value(&count, window, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        act(&mut cx, Box::new(rt_app::shell::actions::RunStatement));
        wait_for(&mut cx, "the count", &|cx| {
            !cx.update(|cx| w.read(cx).result_rows(0, cx)).is_empty()
        });
        let counted = cx.update(|cx| w.read(cx).result_rows(0, cx));
        assert_eq!(
            counted[0][0].grid_text().map(|t| t.parse::<u64>().unwrap()),
            Some(5 + kept),
            "{engine:?}: the cancelled batch rolled back, the others stay"
        );
        run(
            &mut cx,
            &format!("DELETE FROM {} WHERE id > 1000", q("rt_imp")),
        );

        if engine == Engine::Sqlite {
            // Read only refuses before reading: a second connection to the
            // same file (the dir goes at the end, so no cleanup).
            let mut ro = cfg.clone();
            ro.id = ConnectionId::new();
            ro.name = "import-read-only".into();
            ro.safe_mode = SafeMode::ReadOnly;
            cx.update(|cx| rt_app::views::connect(ro, cx));
            wait_for(&mut cx, "the read-only connection", &|cx| {
                let c = current(cx);
                c.cfg.name == "import-read-only"
                    && matches!(c.state, State::Connected { .. })
                    && c.catalog.objects().iter().any(|o| o.name == "rt_imp")
            });
            assert!(open(&mut cx, &good).can_import);
            act(&mut cx, Box::new(Confirm));
            wait_for(&mut cx, "the refusal", &|cx| failed(cx).is_some());
            let (title, error) = failed(&mut cx).unwrap();
            assert_eq!(title, "Couldn't import into rt_imp");
            assert!(matches!(error, rt_core::DbError::ReadOnly(_)), "{error:?}");
            assert_eq!(asked(&mut cx), None, "nothing asked");
            shots.extend(shot(&mut cx, handle, "import-read-only-film"));
            act(&mut cx, Box::new(Cancel));
        } else {
            let cleanup = if engine == Engine::MySql {
                "DROP DATABASE rt_ws_import".to_string()
            } else {
                "DROP TABLE rt_imp".to_string()
            };
            run(&mut cx, &cleanup);
        }
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// Under Confirm writes, a write typed in a SQL tab opens the SQL
/// preview sheet. Cancel sends nothing (the same DELETE, confirmed later,
/// still finds its row); Run sends exactly what the sheet showed, as the
/// The export sheet from each entry point, on SQLite, Postgres 17
/// and MySQL 8.4. From the sidebar, a whole table as CSV. From a table
/// tab, its filtered rows as JSON, then as SQL (the batch field gates
/// Export…). From a result tab, its statement again; a result that isn't
/// editable can't take SQL. Then a cancel mid-export leaves no file, and
/// an export that fails shows the notice. The save panel is the
/// platform's: the test calls what follows it (`export_to`).
pub(super) fn export_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::transfer::export::{Choice, Kind};
    use rt_app::model::workspace::{Activity, ObjectKind, State};
    use rt_app::shell::actions::{
        Cancel, CancelExport, Export, ExportChoice, ExportObject, Refresh,
    };
    use rt_app::views::workspace::WorkspaceWindow;
    use rt_service::formats::{CsvOptions, Format};

    let dir = std::env::temp_dir().join(format!("rt-export-flow-{}", std::process::id()));
    let configs = flow_configs(&dir, "export-flow", SafeMode::Off);
    let out = dir.join("out");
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
        cfg.name = format!("export-{}", engine.info().name);
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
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
        // Runs `sql` in the SQL tab shown (safe mode Off: nothing asks).
        let run = |cx: &mut HeadlessAppContext, sql: &str| {
            let sql = sql.to_string();
            in_window(cx, &|w, window, cx| w.run(&sql, window, cx));
            wait_for(cx, &sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
            });
            let a = current(cx).activity().clone();
            assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
        };
        let sheet = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).export_sheet(cx));
        let cell = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).export_cell());
        // The open sheet's export to `name`, to its end; the file's text.
        let export = |cx: &mut HeadlessAppContext, name: &str| -> String {
            let path = out.join(name);
            in_window(cx, &|w, window, cx| w.export_to(path.clone(), window, cx));
            assert_eq!(sheet(cx), None, "the sheet closes");
            wait_for(cx, "the export", &|cx| {
                cell(cx).is_some_and(|c| c.ends_with("· done"))
            });
            std::fs::read_to_string(out.join(name)).unwrap()
        };
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Sql, None, "q", cx)
        });
        let q = |name: &str| {
            if engine == Engine::MySql {
                format!("rt_ws_export.{name}")
            } else {
                name.to_string()
            }
        };
        if engine == Engine::MySql {
            run(&mut cx, "CREATE DATABASE IF NOT EXISTS rt_ws_export");
        }
        for sql in [
            format!("DROP TABLE IF EXISTS {}", q("rt_exp")),
            format!("DROP TABLE IF EXISTS {}", q("rt_big")),
            format!(
                "CREATE TABLE {} (id INT PRIMARY KEY, name VARCHAR(20))",
                q("rt_exp")
            ),
            format!(
                "INSERT INTO {} (id, name) VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e')",
                q("rt_exp")
            ),
        ] {
            run(&mut cx, &sql);
        }
        if engine == Engine::MySql {
            in_window(&mut cx, &|w, window, cx| {
                w.open_picker_named(false, window, cx)
            });
            wait_for(&mut cx, "the databases", &|cx| {
                cx.update(|cx| w.read(cx).picker_rows())
                    .is_some_and(|rows| rows.iter().any(|r| r == "rt_ws_export"))
            });
            in_window(&mut cx, &|w, window, cx| {
                w.picker_filter("rt_ws_export", window, cx);
                w.choose(window, cx);
            });
        } else {
            act(&mut cx, Box::new(Refresh));
        }
        let listed = |cx: &mut HeadlessAppContext, name: &str| {
            current(cx).catalog.objects().iter().any(|o| o.name == name)
        };
        wait_for(&mut cx, "rt_exp in the list", &|cx| listed(cx, "rt_exp"));
        let conn = cfg.name.clone();
        let lines = |text: &str| {
            let mut l: Vec<String> = text.lines().map(str::to_string).collect();
            l.sort();
            l
        };

        // The sidebar: the whole table, CSV.
        in_window(&mut cx, &|w, window, cx| {
            w.select_object("rt_exp", cx);
            w.focus_sidebar(window, cx);
        });
        act(&mut cx, Box::new(ExportObject));
        assert_eq!(
            sheet(&mut cx),
            Some((
                "Export rt_exp".into(),
                format!("{conn} · all rows"),
                Some(Format::Csv(CsvOptions::default()))
            ))
        );
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "export-sheet-film"));
        }
        let csv = export(&mut cx, "rt_exp.csv");
        assert_eq!(
            lines(&csv),
            ["1,a", "2,b", "3,c", "4,d", "5,e", "id,name"],
            "{engine:?}"
        );
        assert_eq!(cell(&mut cx).as_deref(), Some("rt_exp.csv · 5 rows · done"));
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "export-done-film"));
        }

        // A table tab under a filter: its rows only, as JSON, then SQL.
        let schema = (engine == Engine::Postgres).then(|| "public".to_string());
        in_window(&mut cx, &|w, _, cx| {
            w.open_object(ObjectKind::Table, schema.clone(), "rt_exp", cx)
        });
        let rows = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).table_page(cx))
                .and_then(|(_, _, d)| d)
                .map(|d| d.rows.len())
        };
        wait_for(&mut cx, "rt_exp's rows", &|cx| rows(cx) == Some(5));

        // Copy As: the selection as Export writes the same rows.
        {
            use rt_app::model::transfer::export::CopyFormat as F;
            let grid = cx.update(|cx| w.read(cx).active_grid()).unwrap();
            wait_for(&mut cx, "the table's columns", &|cx| {
                cx.update(|cx| grid.read(cx).delegate().can_insert())
            });
            cx.update(|cx| {
                grid.update(cx, |s, cx| {
                    s.delegate_mut().selection_mut().select_all();
                    cx.notify();
                })
            });
            let copied = |cx: &mut HeadlessAppContext, f: F| {
                cx.update(|cx| grid.read(cx).delegate().selection_as(f))
                    .unwrap()
            };
            assert_eq!(copied(&mut cx, F::Csv), csv, "{engine:?}: CSV");
            act(&mut cx, Box::new(Export));
            act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Json))));
            let json = export(&mut cx, "copy.json");
            assert_eq!(copied(&mut cx, F::Json), json, "{engine:?}: JSON");
            act(&mut cx, Box::new(Export));
            act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Sql))));
            let sql = export(&mut cx, "copy.sql");
            assert_eq!(copied(&mut cx, F::Insert), sql, "{engine:?}: SQL INSERT");
            assert_eq!(
                copied(&mut cx, F::Markdown),
                "| id | name |\n| ---: | --- |\n| 1 | a |\n| 2 | b |\n| 3 | c |\n\
                 | 4 | d |\n| 5 | e |\n",
                "{engine:?}: Markdown"
            );
            act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Csv))));
            // The menu's action, from the focused grid, to the clipboard.
            cx.update_window(handle, |_, window, cx| {
                let focus = gpui_kit::Focusable::focus_handle(grid.read(cx), cx);
                focus.focus(window, cx);
                window.dispatch_action(Box::new(rt_app::shell::actions::CopyAs(F::Json)), cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(
                cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text())),
                Some(json),
                "{engine:?}: Copy As JSON on the clipboard"
            );
        }
        let bar = cx
            .update_window(handle, |_, window, cx| {
                w.update(cx, |w, cx| w.filter_bar(window, cx))
            })
            .unwrap()
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            bar.update(cx, |b, cx| b.quick("name", Some("c"), window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        wait_for(&mut cx, "the filtered page", &|cx| rows(cx) == Some(1));
        act(&mut cx, Box::new(Export));
        let (title, scope, _) = sheet(&mut cx).unwrap();
        assert_eq!(
            (title.as_str(), scope),
            ("Export rt_exp", format!("{conn} · 1 filter"))
        );
        act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Json))));
        assert_eq!(sheet(&mut cx).unwrap().2, Some(Format::Json));
        let json = export(&mut cx, "rt_exp.json");
        assert_eq!(json, "[\n{\"id\":3,\"name\":\"c\"}\n]\n", "{engine:?}");
        act(&mut cx, Box::new(Export));
        act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Sql))));
        act(&mut cx, Box::new(ExportChoice(Choice::ToggleCreateTable)));
        for bad in ["0", "lots"] {
            let bad = bad.to_string();
            in_window(&mut cx, &|w, window, cx| {
                w.type_export_batch(&bad, window, cx)
            });
            assert_eq!(sheet(&mut cx).unwrap().2, None, "Export… off with {bad}");
        }
        in_window(&mut cx, &|w, window, cx| {
            w.type_export_batch("2", window, cx)
        });
        if engine == Engine::Sqlite {
            shots.extend(shot(&mut cx, handle, "export-sql-film"));
        }
        let sql = export(&mut cx, "rt_exp.sql");
        assert!(sql.contains("CREATE TABLE"), "{sql}");
        assert_eq!(sql.matches("INSERT INTO").count(), 1, "{sql}");

        // A result: its statement again. Editable (its key selected), so
        // SQL; one that isn't falls back to CSV.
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
            wait_for(cx, sql, &|cx| {
                !matches!(current(cx).activity().clone(), Activity::Running { .. })
                    && cx
                        .update(|cx| w.read(cx).result_tabs())
                        .is_some_and(|(_, shown)| shown == Some(0))
            });
        };
        run_sql(
            &mut cx,
            &format!(
                "SELECT id, name FROM {} WHERE id <= 2 ORDER BY id",
                q("rt_exp")
            ),
        );
        wait_for(&mut cx, "the result checked editable", &|cx| {
            let g = cx.update(|cx| w.read(cx).result_grid(0)).unwrap();
            cx.update(|cx| g.read(cx).delegate().is_editable())
        });
        act(&mut cx, Box::new(Export));
        let (title, scope, format) = sheet(&mut cx).unwrap();
        assert_eq!(
            (title.as_str(), scope),
            (
                "Export Result 1",
                format!("{conn} · the statement, run again")
            )
        );
        // The draft is still SQL, and this result has its table.
        assert!(matches!(format, Some(Format::Insert(_))), "{format:?}");
        act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Csv))));
        let csv = export(&mut cx, "result.csv");
        assert_eq!(csv, "id,name\n1,a\n2,b\n", "{engine:?}");
        // Unwritable: the notice says so, and no file.
        act(&mut cx, Box::new(Export));
        let path = out.join("no-such-folder").join("result.csv");
        in_window(&mut cx, &|w, window, cx| {
            w.export_to(path.clone(), window, cx)
        });
        let failed = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).failure());
        wait_for(&mut cx, "the failure notice", &|cx| failed(cx).is_some());
        assert_eq!(failed(&mut cx).unwrap().0, "Couldn't export Result 1");
        if engine == Engine::Postgres {
            shots.extend(shot(&mut cx, handle, "export-failed-film"));
        }
        act(&mut cx, Box::new(Cancel));
        assert!(failed(&mut cx).is_none());
        assert!(!path.exists());
        act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Sql))));
        run_sql(&mut cx, &format!("SELECT name FROM {}", q("rt_exp")));
        act(&mut cx, Box::new(Export));
        assert_eq!(
            sheet(&mut cx).unwrap().2,
            Some(Format::Csv(CsvOptions::default())),
            "no table: CSV"
        );
        act(&mut cx, Box::new(Cancel));
        assert_eq!(sheet(&mut cx), None);

        // Cancel: no file. (MySQL's recursive CTE needs a session setting
        // for a million rows: skipped there.)
        if engine != Engine::MySql {
            let fill = if engine == Engine::Postgres {
                "CREATE TABLE rt_big AS SELECT g AS id FROM generate_series(1, 1000000) g"
            } else {
                "CREATE TABLE rt_big AS WITH RECURSIVE g(id) AS \
                 (SELECT 1 UNION ALL SELECT id + 1 FROM g WHERE id < 1000000) SELECT id FROM g"
            };
            run(&mut cx, fill);
            act(&mut cx, Box::new(Refresh));
            wait_for(&mut cx, "rt_big in the list", &|cx| listed(cx, "rt_big"));
            in_window(&mut cx, &|w, window, cx| {
                w.select_object("rt_big", cx);
                w.focus_sidebar(window, cx);
            });
            act(&mut cx, Box::new(ExportObject));
            act(&mut cx, Box::new(ExportChoice(Choice::Kind(Kind::Csv))));
            let path = out.join("rt_big.csv");
            // Cancel as it starts (a million rows on a local server can
            // end before a second action lands; the service tests cancel
            // mid-stream).
            in_window(&mut cx, &|w, window, cx| {
                w.export_to(path.clone(), window, cx);
                window.dispatch_action(Box::new(CancelExport), cx);
            });
            wait_for(&mut cx, "the cancel", &|cx| {
                cell(cx).as_deref() == Some("Export cancelled · no file written")
            });
            assert!(
                !path.exists(),
                "{engine:?}: a cancelled export left its file"
            );
            run(&mut cx, "DROP TABLE rt_big");
        }
        let cleanup = if engine == Engine::MySql {
            "DROP DATABASE rt_ws_export".to_string()
        } else {
            "DROP TABLE rt_exp".to_string()
        };
        run(&mut cx, &cleanup);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(&dir);
    shots
}
