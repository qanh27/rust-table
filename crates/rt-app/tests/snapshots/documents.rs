//! A MongoDB collection browsed: its documents as rows, typed values in
//! shell form, absent fields as "missing", a filter on a sampled field,
//! and the cell viewer on a nested document. Read only; no SQL tab.

use super::*;

pub(super) fn documents_flow() -> Vec<PathBuf> {
    use bson::{Bson, doc, oid::ObjectId};
    use rt_app::backend::Backend;
    use rt_app::model::grid::cell_view::Body;
    use rt_app::model::workspace::{Loaded, ObjectKind, State};
    use rt_app::shell::actions::{NewSqlTab, ViewCell};
    use rt_app::views::workspace::WorkspaceWindow;
    use rt_core::Value;

    let Some(db) = rt_testutil::mongo("8") else {
        println!("documents-flow: RT_TEST_MONGO8 unset, skipping");
        return Vec::new();
    };
    let id = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
    db.insert(
        "people",
        vec![
            doc! {
                "_id": id, "name": "Ada Lovelace", "born": 1815,
                "address": { "city": "London", "zip": "W1" }, "tags": ["math", "poetry"],
            },
            doc! { "_id": 2, "name": "Grace Hopper", "born": 1906, "rank": "Rear Admiral" },
            doc! { "_id": 3, "name": "Alan Turing", "born": Bson::Null },
        ],
    )
    .unwrap();
    let (mut cfg, password) = db.config().unwrap();
    cfg.name = "documents".into();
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
    cx.update(|cx| {
        if let Some(password) = &password {
            cx.global::<Backend>().secrets.clone().unwrap().hold(
                cfg.id,
                rt_service::SecretFor::Database,
                password.clone(),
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
    // The collection is listed as a table.
    wait_for(
        &mut cx,
        "the collections",
        &|cx| matches!(&current(cx).catalog.objects, Loaded::Ready(v) if v.iter().any(|o| o.name == "people")),
    );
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
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Table, None, "people", cx)
    });
    let page = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).table_page(cx));
    wait_for(&mut cx, "the documents", &|cx| {
        page(cx)
            .and_then(|(_, _, d)| d)
            .is_some_and(|d| d.rows.len() == 3)
    });
    let data = page(&mut cx).unwrap().2.unwrap();
    let names: Vec<&str> = data.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["_id", "name", "born", "rank", "address", "tags"],
        "fields in the order they first appear, documents by _id"
    );
    // Sorted by _id: 2 and 3 (ints) before the ObjectId.
    let row = |i: usize| data.rows[i].clone();
    assert_eq!(row(0)[0].grid_text().as_deref(), Some("2"));
    assert_eq!(row(0)[4], Value::Missing, "Grace has no address");
    assert_eq!(row(1)[2], Value::Null, "Alan's born is null");
    assert_eq!(
        row(2)[0].grid_text().as_deref(),
        Some("ObjectId(\"65a1b2c3d4e5f60718293a4b\")")
    );
    assert_eq!(
        row(2)[4].grid_text().as_deref(),
        Some("{ city: \"London\", zip: \"W1\" }")
    );
    shots.extend(shot(&mut cx, handle, "documents-grid"));

    // The viewer shows a nested document indented.
    in_window(&mut cx, &|w, _, cx| {
        w.set_row_detail(true, Some((2, 4)), cx)
    });
    act(&mut cx, Box::new(ViewCell));
    let viewed = cx.update(|cx| w.read(cx).viewer().map(|(c, b)| (c.to_string(), b.clone())));
    let Some((column, Body::Text(t))) = viewed else {
        panic!("{viewed:?}")
    };
    assert_eq!(column, "address");
    assert!(t.contains("\"city\": \"London\""), "{t}");
    shots.extend(shot(&mut cx, handle, "documents-cell"));

    act(&mut cx, Box::new(rt_app::shell::actions::Cancel));
    // No SQL tab on a document connection.
    let tabs = |cx: &mut HeadlessAppContext| current(cx).tabs.len();
    let before = tabs(&mut cx);
    act(&mut cx, Box::new(NewSqlTab));
    assert_eq!(tabs(&mut cx), before);
    drop(db);
    shots
}
