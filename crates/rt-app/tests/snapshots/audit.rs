//! The audit log through the app: changes made from a SQL tab and from
//! the grid (a revision) are stored in the history file as they end; the
//! Audit Log window lists them newest first, filters them, shows a
//! revision's undo SQL and opens it in a SQL tab of its connection, and
//! exports what it shows. On SQLite, the connection keeping values.

use super::*;

pub(super) fn audit_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::audit::{Choice, Outcome};
    use rt_app::model::workspace::{Activity, ObjectKind, State};
    use rt_app::shell::actions::{AuditChoice, Confirm, IssueRevision, OpenUndoSql};
    use rt_app::views::audit::AuditWindow;
    use rt_app::views::workspace::WorkspaceWindow;
    use rt_core::{AuditOutcome, AuditSource};

    let mut written = Vec::new();
    let dir = std::env::temp_dir().join(format!("rt-audit-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = rt_testutil::sqlite();
    db.exec(
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
         INSERT INTO orders VALUES (1, 'open'), (2, 'open'), (3, 'shipped');",
    )
    .unwrap();
    let (mut cfg, _) = db.config().unwrap();
    cfg.name = "shop".into();
    cfg.keep_audit_values = true;
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| {
        cx.set_global(rt_app::storage::history::History::open(&dir).unwrap());
        Backend::install(cx, rt_service::Drivers::default(), |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap()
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
    let current = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).workspace().current().unwrap().clone())
    };

    // From a SQL tab: a read (not recorded), then a write.
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Sql, None, "q", cx)
    });
    for sql in [
        "SELECT * FROM orders",
        "UPDATE orders SET status = 'held' WHERE id = 3",
    ] {
        in_window(&mut cx, &|w, window, cx| w.run(sql, window, cx));
        wait_for(&mut cx, sql, &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
    }

    // From the grid: delete order 2, issued as a revision.
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Table, None, "orders", cx)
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
            s.delegate_mut().selection_mut().click_row(1, false);
            s.delegate_mut().delete_rows();
        });
    });
    in_window(&mut cx, &|w, window, cx| w.focus_sidebar(window, cx));
    act(&mut cx, Box::new(IssueRevision));
    wait_for(&mut cx, "the review sheet", &|cx| {
        cx.update(|cx| w.read(cx).confirming().is_some())
    });
    act(&mut cx, Box::new(Confirm));
    wait_for(&mut cx, "the revision", &|cx| {
        cx.update(|cx| w.read(cx).table_page(cx))
            .and_then(|(_, _, d)| d)
            .is_some_and(|d| d.rows.len() == 2)
    });

    // The window: newest first, both changes, the read left out.
    cx.update(|cx| rt_app::views::show_audit(None, cx));
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 2, "the Audit Log window");
    let ah = windows[1];
    let aw: gpui_kit::Entity<AuditWindow> = cx
        .update_window(ah, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            main.read(cx)
                .view
                .clone()
                .downcast::<AuditWindow>()
                .unwrap()
        })
        .unwrap();
    let entries = |cx: &mut HeadlessAppContext| cx.update(|cx| aw.read(cx).entries().to_vec());
    let got = entries(&mut cx);
    let sources: Vec<AuditSource> = got.iter().map(|e| e.source).collect();
    assert_eq!(
        sources,
        [AuditSource::Revision, AuditSource::Sql],
        "{got:?}"
    );
    assert!(got.iter().all(|e| e.outcome == AuditOutcome::Committed));
    let revision = &got[0];
    assert_eq!(revision.rows(), 1);
    assert_eq!(
        revision.undo,
        ["INSERT INTO \"main\".\"orders\" (\"id\", \"status\") VALUES (2, 'open')"]
    );
    assert_eq!(got[1].statements[0].affected, Some(1));
    written.extend(shot(&mut cx, ah, "audit-log"));

    // Filters: SQL editor only; then failed only (none).
    let choose = |cx: &mut HeadlessAppContext, c: Choice| {
        cx.update_window(ah, |_, window, cx| {
            window.dispatch_action(Box::new(AuditChoice(c)), cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    choose(&mut cx, Choice::Source(Some(AuditSource::Sql)));
    assert_eq!(entries(&mut cx).len(), 1);
    choose(&mut cx, Choice::Outcome(Some(Outcome::Failed)));
    assert!(entries(&mut cx).is_empty());
    choose(&mut cx, Choice::Outcome(None));
    choose(&mut cx, Choice::Source(None));

    // Undo: in a new SQL tab of the connection, not run.
    cx.update_window(ah, |_, window, cx| {
        window.dispatch_action(Box::new(OpenUndoSql), cx)
    })
    .unwrap();
    cx.run_until_parked();
    let tab = cx.update(|cx| {
        let c = w.read(cx).workspace().current().unwrap().clone();
        c.current_tab().map(|t| (t.kind, t.name.clone()))
    });
    let (kind, name) = tab.expect("the undo tab");
    assert_eq!(kind, ObjectKind::Sql);
    let text = cx
        .update(|cx| w.read(cx).sql_text(&name, cx))
        .unwrap_or_default();
    assert!(
        text.contains("INSERT INTO \"main\".\"orders\" (\"id\", \"status\") VALUES (2, 'open');"),
        "{text}"
    );
    let rows = cx
        .update(|cx| w.read(cx).table_page(cx))
        .and_then(|(_, _, d)| d)
        .map(|d| d.rows.len());
    assert_ne!(rows, Some(3), "nothing ran");

    // Export what is shown.
    let json = dir.join("audit.jsonl");
    let csv = dir.join("audit.csv");
    cx.update(|cx| {
        aw.update(cx, |a, cx| {
            a.export_to(&json, true, cx);
            a.export_to(&csv, false, cx);
        })
    });
    let lines = std::fs::read_to_string(&json).unwrap();
    assert_eq!(lines.lines().count(), 2);
    assert!(lines.contains("\"source\":\"revision\""), "{lines}");
    let table = std::fs::read_to_string(&csv).unwrap();
    assert!(table.starts_with("started,connection,"), "{table}");
    assert_eq!(table.matches("shop,local").count(), 2, "{table}");

    drop(cx);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    written
}
