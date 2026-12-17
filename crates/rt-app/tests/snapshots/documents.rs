//! A MongoDB collection browsed: its documents as rows, typed values in
//! shell form, absent fields as "missing", and the cell viewer on a nested
//! document; then edited: a field typed as its type, a field removed, the
//! review sheet, and the documents saved; then the query tab: shell
//! statements run, a write's count, a drop asked about, an unsupported call.

use super::*;

pub(super) fn documents_flow() -> Vec<PathBuf> {
    use bson::{Bson, doc, oid::ObjectId};
    use rt_app::backend::Backend;
    use rt_app::model::grid::cell_view::Body;
    use rt_app::model::workspace::{Loaded, ObjectKind, State};
    use rt_app::shell::actions::{NewSqlTab, RemoveField, ViewCell};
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

    // Grace's born, an int: typed text is read as an int; letters aren't.
    let pending = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).pending_lines(cx));
    in_window(&mut cx, &|w, _, cx| {
        w.set_row_detail(false, Some((0, 2)), cx)
    });
    press(&mut cx, handle, &["enter", "cmd-a", "x", "enter"]);
    assert_eq!(pending(&mut cx), 0, "x isn't an int");
    press(&mut cx, handle, &["cmd-a", "1", "9", "0", "7", "enter"]);
    assert_eq!(pending(&mut cx), 1, "Grace's born");
    // Alan's born (null) removed from his document.
    in_window(&mut cx, &|w, _, cx| {
        w.set_row_detail(false, Some((1, 2)), cx)
    });
    act(&mut cx, Box::new(RemoveField));
    assert_eq!(pending(&mut cx), 2, "Alan's born removed");

    // ⌘S: the review sheet shows each document's update command.
    press(&mut cx, handle, &["cmd-s"]);
    wait_for(&mut cx, "the review sheet", &|cx| {
        cx.update(|cx| w.read(cx).confirming()).is_some()
    });
    let shown = cx.update(|cx| w.read(cx).confirming()).unwrap();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(
        shown.iter().all(|s| s.contains("update: \"people\"")),
        "{shown:?}"
    );
    assert!(shown[1].contains("$unset: { born: \"\" }"), "{shown:?}");
    assert_eq!(
        cx.update(|cx| w.read(cx).confirm_note()),
        None,
        "a replica set rolls a revision back"
    );
    shots.extend(shot(&mut cx, handle, "documents-review"));
    press(&mut cx, handle, &["enter"]);
    wait_for(&mut cx, "the revision", &|cx| {
        pending(cx) == 0 && !cx.update(|cx| w.read(cx).reviewing())
    });
    let saved = db
        .command(
            doc! { "find": "people", "filter": { "_id": { "$in": [2, 3] } }, "sort": { "_id": 1 } },
        )
        .unwrap();
    let saved = saved
        .get_document("cursor")
        .unwrap()
        .get_array("firstBatch")
        .unwrap()
        .clone();
    let grace = saved[0].as_document().unwrap();
    assert_eq!(grace.get("born"), Some(&Bson::Int32(1907)), "{saved:?}");
    let alan = saved[1].as_document().unwrap();
    assert!(!alan.contains_key("born"), "{saved:?}");
    // ⌘E opens "Query 1": shell statements, not SQL.
    act(&mut cx, Box::new(NewSqlTab));
    let tab = current(&mut cx).current_tab().map(|t| t.name.clone());
    assert_eq!(tab.as_deref(), Some("Query 1"));
    let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
    let idle = |cx: &mut HeadlessAppContext| {
        !matches!(
            current(cx).activity().clone(),
            rt_app::model::workspace::Activity::Running { .. }
        )
    };
    let type_and = |cx: &mut HeadlessAppContext, text: &str, keys: &str| {
        let text = text.to_string();
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_value(text, window, cx);
                e.set_selected_range(0..0, cx);
                e.focus(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        press(cx, handle, &[keys]);
    };
    // ⌘↩ runs the statement at the caret, a chained call included.
    let two = "db.people.find({ born: { $gt: 1900 } }, { name: 1, born: 1 })\n  .sort({ _id: 1 })\ndb.people.countDocuments({})";
    type_and(&mut cx, two, "cmd-enter");
    wait_for(&mut cx, "the find", &idle);
    assert_eq!(
        cx.update(|cx| w.read(cx).result_tabs()),
        Some((
            vec!["Result 1 · 1 row".to_string(), "Messages".to_string()],
            Some(0)
        ))
    );
    shots.extend(shot(&mut cx, handle, "documents-query"));
    // ⌘⇧↩ runs both; an insert runs (safe mode off) and says what it did.
    let script =
        format!("{two};\ndb.people.insertOne({{ name: 'Edsger', born: NumberLong(1930) }})");
    type_and(&mut cx, &script, "cmd-shift-enter");
    wait_for(&mut cx, "the script", &idle);
    assert_eq!(
        cx.update(|cx| w.read(cx).run_messages()),
        [
            "db.people.find({ born: { $gt: 1900 } }, { name: 1, born: 1 }) — 1 row",
            "db.people.countDocuments({}) — 1 row",
            "db.people.insertOne({ name: 'Edsger', born: NumberLong(1930) }) — 1 row affected",
        ]
    );
    let edsger = db
        .command(doc! { "find": "people", "filter": { "name": "Edsger" } })
        .unwrap();
    let edsger = edsger
        .get_document("cursor")
        .unwrap()
        .get_array("firstBatch")
        .unwrap()[0]
        .as_document()
        .unwrap()
        .clone();
    assert_eq!(edsger.get("born"), Some(&Bson::Int64(1930)));
    // A drop is asked about even with safe mode off; Esc keeps it.
    type_and(&mut cx, "db.people.drop()", "cmd-enter");
    wait_for(&mut cx, "the drop's sheet", &|cx| {
        cx.update(|cx| w.read(cx).confirming()).is_some()
    });
    let shown = cx.update(|cx| w.read(cx).confirming()).unwrap();
    assert!(
        shown.len() == 1 && shown[0].ends_with("db.runCommand({ drop: \"people\" })"),
        "{shown:?}"
    );
    press(&mut cx, handle, &["escape"]);
    wait_for(&mut cx, "the refused drop", &idle);
    assert!(
        db.command(doc! { "count": "people" })
            .unwrap()
            .get_i32("n")
            .unwrap()
            > 0
    );
    // Outside the subset: the error names what is supported.
    type_and(&mut cx, "db.people.mapReduce()", "cmd-enter");
    wait_for(&mut cx, "the failure", &idle);
    let failure = cx.update(|cx| w.read(cx).statement_failure(cx));
    assert!(
        matches!(&failure, Some((class, None, None)) if class == "The statement failed."),
        "{failure:?}"
    );
    drop(db);
    shots
}
