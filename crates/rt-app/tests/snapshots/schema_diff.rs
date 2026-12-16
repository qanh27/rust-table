//! Schema diff through the app: two SQLite databases open in the main
//! window, compared in the Schema Diff window; the changes listed, those
//! that lose data unpicked; the script opened in a new SQL tab of the
//! target, not run; a side saved as a snapshot file and compared again.

use super::*;

pub(super) fn schema_diff_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::schema_diff::Side;
    use rt_app::model::workspace::{ObjectKind, State};
    use rt_app::shell::actions::OpenDiffScript;
    use rt_app::views::schema_diff::SchemaDiffWindow;
    use rt_app::views::workspace::WorkspaceWindow;

    let mut written = Vec::new();
    let source = rt_testutil::sqlite();
    let target = rt_testutil::sqlite();
    source.load_fixture("sqlite/diff_source.sql").unwrap();
    target.load_fixture("sqlite/diff_target.sql").unwrap();
    let config = |db: &rt_testutil::TestDb, name: &str| {
        let (mut cfg, _) = db.config().unwrap();
        cfg.name = name.into();
        cfg
    };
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
    cx.update(|cx| rt_app::views::connect(config(&source, "dev"), cx));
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
    cx.update(|cx| rt_app::views::connect(config(&target, "live"), cx));
    wait_for(&mut cx, "both connections", &|cx| {
        cx.update(|cx| {
            let ws = w.read(cx).workspace();
            ws.connections.len() == 2
                && ws
                    .connections
                    .iter()
                    .all(|c| matches!(c.state, State::Connected { .. }))
        })
    });

    // Both connections are offered as sides.
    let sides = cx.update(|cx| rt_app::views::diff_sides(cx));
    let labels: Vec<String> = sides.iter().map(Side::label).collect();
    assert_eq!(labels, ["dev · main", "live · main"]);

    cx.update(|cx| rt_app::views::show_schema_diff(None, cx));
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 2, "the Schema Diff window");
    let dh = windows[1];
    let dw: gpui_kit::Entity<SchemaDiffWindow> = cx
        .update_window(dh, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            main.read(cx)
                .view
                .clone()
                .downcast::<SchemaDiffWindow>()
                .unwrap()
        })
        .unwrap();
    let choose = |cx: &mut HeadlessAppContext, i: usize, side: Side| {
        cx.update(|cx| dw.update(cx, |d, cx| d.choose(i, side, cx)));
        wait_for(cx, "the comparison", &|cx| {
            cx.update(|cx| !dw.read(cx).loading() && dw.read(cx).diff().is_some())
        });
    };
    // One side alone isn't compared.
    cx.update(|cx| dw.update(cx, |d, cx| d.choose(0, sides[0].clone(), cx)));
    cx.run_until_parked();
    assert!(cx.update(|cx| dw.read(cx).diff().is_none()));
    choose(&mut cx, 1, sides[1].clone());
    let titles = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            dw.read(cx)
                .diff()
                .map(|d| d.changes.iter().map(|c| c.step.title()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    let got = titles(&mut cx);
    for want in [
        "Create table items",
        "Rebuild table customers",
        "Drop table old_stuff",
        "Create view big_orders",
    ] {
        assert!(got.iter().any(|t| t == want), "{want}: {got:?}");
    }
    written.extend(shot(&mut cx, dh, "schema-diff"));

    // Dropping a table loses data: left out unless picked.
    let script = cx.update(|cx| dw.read(cx).script()).unwrap();
    assert!(script.contains("CREATE TABLE items"), "{script}");
    assert!(!script.contains("DROP TABLE \"old_stuff\""), "{script}");

    // The script goes to a new SQL tab of the target; nothing runs.
    cx.update_window(dh, |_, window, cx| {
        window.dispatch_action(Box::new(OpenDiffScript), cx)
    })
    .unwrap();
    cx.run_until_parked();
    let tab = cx.update(|cx| {
        let c = w.read(cx).workspace().current().unwrap().clone();
        (
            c.cfg.name.clone(),
            c.current_tab().map(|t| (t.kind, t.name.clone())),
        )
    });
    assert_eq!(tab.0, "live");
    let (kind, name) = tab.1.expect("the script's tab");
    assert_eq!(kind, ObjectKind::Sql);
    let text = cx
        .update(|cx| w.read(cx).sql_text(&name, cx))
        .unwrap_or_default();
    assert_eq!(text, script);
    let tables: String = rusqlite::Connection::open(target.name())
        .unwrap()
        .query_row(
            "SELECT group_concat(name) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!tables.contains("items"), "nothing ran: {tables}");

    // The target saved as a snapshot, then compared with itself: no
    // differences.
    let file = std::env::temp_dir().join(format!("rt-diff-flow-{}.json", std::process::id()));
    cx.update(|cx| dw.update(cx, |d, cx| d.save_to(1, &file, cx)));
    choose(&mut cx, 0, Side::Snapshot(file.clone()));
    assert_eq!(titles(&mut cx), Vec::<String>::new());

    drop(cx);
    drop(source);
    drop(target);
    let _ = std::fs::remove_file(&file);
    written
}
