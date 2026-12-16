//! Connections window, its form and Test, session restore, files opened, settings.

use super::*;

/// The window's actions, dispatched as the keyboard and menus do, with a
/// real store: duplicate, move, delete (cancelled, then confirmed), search.
pub(super) fn connections_flow() -> Vec<PathBuf> {
    use rt_app::shell::actions::*;
    let dir = std::env::temp_dir().join(format!("rt-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(&dir);
    let tmp = dir.clone();
    let mut cx = headless(Appearance::Film);
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx
        .open_window(size(px(WINDOW.0), px(WINDOW.1)), {
            let slot = slot.clone();
            move |window, cx| {
                let w = cx.new(|cx| {
                    ConnectionsWindow::new(sample(), None, Some(Store::new(&dir)), None, window, cx)
                });
                *slot.borrow_mut() = Some(w.clone());
                let view: AnyView = w.into();
                cx.new(|_| views::Main {
                    view,
                    on_first_render: None,
                })
            }
        })
        .unwrap();
    let w: gpui_kit::Entity<ConnectionsWindow> = slot.borrow().clone().unwrap();
    let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.dispatch_action(action, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    let read = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let w = w.read(cx);
            (w.connections().clone(), w.selected(), w.deleting())
        })
    };

    act(&mut cx, Box::new(SelectNext));
    act(&mut cx, Box::new(DuplicateConnection));
    let (c, sel, _) = read(&mut cx);
    assert_eq!(c.connections.len(), 7);
    let copy = sel.unwrap();
    assert_eq!(c.get(copy).unwrap().name, "billing copy");
    assert_eq!(
        store.load_connections().unwrap().value.connections.len(),
        7,
        "saved"
    );

    act(&mut cx, Box::new(MoveToGroup { group: None }));
    assert_eq!(read(&mut cx).0.get(copy).unwrap().group, None);

    act(&mut cx, Box::new(DeleteConnection));
    assert_eq!(read(&mut cx).2, Some(copy));
    act(&mut cx, Box::new(Cancel));
    let (c, _, deleting) = read(&mut cx);
    assert_eq!((c.connections.len(), deleting), (7, None));

    // A column layout of each connection: the deleted one's goes.
    let mut state = rt_app::storage::store::AppState::default();
    let mut layout = rt_app::model::grid::Layout::default();
    layout.hide("notes");
    let other = c
        .connections
        .iter()
        .map(|x| x.id)
        .find(|&i| i != copy)
        .unwrap();
    let keep = rt_app::storage::store::AppState::table_key(other, None, None, "t");
    state.set_layout(
        &rt_app::storage::store::AppState::table_key(copy, None, None, "t"),
        layout.clone(),
    );
    state.set_layout(&keep, layout);
    store.save_state(&state).unwrap();
    act(&mut cx, Box::new(DeleteConnection));
    act(&mut cx, Box::new(Confirm));
    let tables = store.load_state().unwrap().value.tables;
    assert_eq!(
        tables.keys().collect::<Vec<_>>(),
        [&keep],
        "layouts forgotten"
    );
    let (c, sel, deleting) = read(&mut cx);
    assert_eq!((c.connections.len(), deleting), (6, None));
    assert!(c.get(copy).is_none());
    assert!(sel.is_some_and(|s| s != copy), "the selection moves on");
    assert_eq!(store.load_connections().unwrap().value, c, "saved");

    // Search, then Esc clears it and every connection is listed again.
    cx.update(|cx| {
        cx.update_window(handle.into(), |_, window, cx| {
            w.update(cx, |w, cx| w.set_search("billing", window, cx))
        })
    })
    .unwrap();
    act(&mut cx, Box::new(ClearSearch));
    act(&mut cx, Box::new(SelectPrevious));
    assert!(read(&mut cx).1.is_some());
    let _ = std::fs::remove_dir_all(&tmp);
    Vec::new()
}

/// The form, with a real store: a pasted URL fills it, a bad port stops
/// Save, fixing it saves every field and reloads the same; Cancel discards.
/// A connections.json that is there but can't be read
/// (its permissions) is never saved over. The window opens empty, says so,
/// and a change stays unsaved.
pub(super) fn unreadable_flow() -> Vec<PathBuf> {
    use rt_app::shell::actions::*;
    use std::os::unix::fs::PermissionsExt as _;
    let dir = std::env::temp_dir().join(format!("rt-unreadable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(&dir);
    store.save_connections(&sample()).unwrap();
    let file = dir.join("connections.json");
    let before = std::fs::read(&file).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut cx = headless(Appearance::Film);
    cx.update(|cx| cx.set_global(Store::new(&dir)));
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx
        .open_window(size(px(WINDOW.0), px(WINDOW.1)), {
            let slot = slot.clone();
            move |window, cx| {
                let w = views::connections::open_saved(window, cx);
                *slot.borrow_mut() = Some(w.clone());
                let view: AnyView = w.into();
                cx.new(|_| views::Main {
                    view,
                    on_first_render: None,
                })
            }
        })
        .unwrap();
    let w: gpui_kit::Entity<ConnectionsWindow> = slot.borrow().clone().unwrap();
    let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.dispatch_action(action, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    assert!(cx.update(|cx| w.read(cx).connections().connections.is_empty()));
    act(&mut cx, Box::new(NewConnection));
    cx.update_window(handle.into(), |_, window, cx| {
        let form = w.read(cx).form_view().expect("the form");
        form.update(cx, |f, cx| {
            f.paste_url("postgres://u@db.local:5432/app", window, cx)
        });
    })
    .unwrap();
    act(&mut cx, Box::new(SaveConnection));
    assert_eq!(
        cx.update(|cx| w.read(cx).connections().connections.len()),
        1,
        "the change stays on screen"
    );
    assert_eq!(
        cx.update(|cx| w.read(cx).error_title().map(str::to_string)),
        Some("Your change wasn't saved.".to_string())
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        std::fs::read(&file).unwrap() == before,
        "the saved connections were replaced"
    );
    // With nowhere to save (no HOME, so no Store), the banner says so
    // from the start, not as a failed change.
    cx.update(|cx| cx.remove_global::<Store>());
    let nowhere = std::rc::Rc::new(std::cell::RefCell::new(None));
    cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), {
        let nowhere = nowhere.clone();
        move |window, cx| {
            let w = views::connections::open_saved(window, cx);
            *nowhere.borrow_mut() = Some(w.clone());
            w
        }
    })
    .unwrap();
    let w: gpui_kit::Entity<ConnectionsWindow> = nowhere.borrow().clone().unwrap();
    assert_eq!(
        cx.update(|cx| w.read(cx).error_title().map(str::to_string)),
        Some("Connections can't be saved.".to_string())
    );
    let _ = std::fs::remove_dir_all(&dir);
    Vec::new()
}

pub(super) fn form_flow() -> Vec<PathBuf> {
    use rt_app::shell::actions::*;
    let dir = std::env::temp_dir().join(format!("rt-form-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(&dir);
    let mut cx = headless(Appearance::Print);
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx
        .open_window(size(px(WINDOW.0), px(WINDOW.1)), {
            let (slot, dir) = (slot.clone(), dir.clone());
            move |window, cx| {
                let w = cx.new(|cx| {
                    ConnectionsWindow::new(sample(), None, Some(Store::new(&dir)), None, window, cx)
                });
                *slot.borrow_mut() = Some(w.clone());
                let view: AnyView = w.into();
                cx.new(|_| views::Main {
                    view,
                    on_first_render: None,
                })
            }
        })
        .unwrap();
    let w: gpui_kit::Entity<ConnectionsWindow> = slot.borrow().clone().unwrap();
    let in_window = |cx: &mut HeadlessAppContext,
                     f: &dyn Fn(
        &mut ConnectionsWindow,
        &mut Window,
        &mut gpui_kit::Context<ConnectionsWindow>,
    )| {
        cx.update_window(handle.into(), |_, window, cx| {
            w.update(cx, |w, cx| f(w, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    };
    let act = |cx: &mut HeadlessAppContext, action: Box<dyn gpui_kit::Action>| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.dispatch_action(action, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };

    act(&mut cx, Box::new(NewConnection));
    in_window(&mut cx, &|w, window, cx| {
        let form = w.form_view().expect("New connection opens the form");
        form.update(cx, |f, cx| {
            f.paste_url(
                "mysql://root:pw@db.local:3307/app?ssl-mode=REQUIRED",
                window,
                cx,
            );
            f.type_text(Field::Port, "0", window, cx);
        });
    });
    act(&mut cx, Box::new(SaveConnection));
    let (errors, n) = cx.update(|cx| {
        let w = w.read(cx);
        let errors: Vec<Field> = w
            .form_view()
            .map(|f| f.read(cx).errors().iter().map(|e| e.field).collect())
            .unwrap_or_default();
        (errors, w.connections().connections.len())
    });
    assert_eq!(
        (errors, n),
        (vec![Field::Port], 6),
        "nothing saved while a field is wrong"
    );

    in_window(&mut cx, &|w, window, cx| {
        let form = w.form_view().unwrap();
        form.update(cx, |f, cx| f.type_text(Field::Port, "3307", window, cx));
    });
    act(&mut cx, Box::new(SaveConnection));
    let (c, sel, editing) = cx.update(|cx| {
        let w = w.read(cx);
        (
            w.connections().clone(),
            w.selected(),
            w.form_view().is_some(),
        )
    });
    assert!(!editing, "Save closes the form");
    let saved = c.get(sel.unwrap()).unwrap().clone();
    assert_eq!(
        (
            saved.name.as_str(),
            saved.engine,
            saved.user.as_deref(),
            saved.database.as_deref(),
            saved.tls.mode
        ),
        (
            "app",
            Engine::MySql,
            Some("root"),
            Some("app"),
            TlsMode::Require
        )
    );
    assert_eq!(
        saved.endpoint,
        Endpoint::Tcp {
            host: "db.local".into(),
            port: 3307
        }
    );
    assert_eq!(store.load_connections().unwrap().value, c, "saved to disk");
    let file = std::fs::read_to_string(dir.join("connections.json")).unwrap();
    assert!(!file.contains("\"pw\""), "no password in the file");

    // Edit, change, Cancel: nothing changes.
    act(&mut cx, Box::new(EditConnection));
    in_window(&mut cx, &|w, window, cx| {
        let form = w.form_view().expect("Edit opens the form");
        form.update(cx, |f, cx| f.type_text(Field::Name, "renamed", window, cx));
    });
    act(&mut cx, Box::new(Cancel));
    let (c2, editing) = cx.update(|cx| {
        (
            w.read(cx).connections().clone(),
            w.read(cx).form_view().is_some(),
        )
    });
    assert!(!editing);
    assert_eq!(c2, c, "Cancel discards");
    let _ = std::fs::remove_dir_all(&dir);
    Vec::new()
}

/// Test through the real service. A SQLite file whose password is
/// asked every time (the prompt sheet, then success with product and
/// latency); a file that can't be opened (its class and hint); and, with the
/// compose SSH server (`RT_TEST_SSH`), a new host key (the trust sheet, then
/// success through the tunnel, the key recorded).
pub(super) fn test_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::connections::connect_result::Note;
    use rt_service::{Drivers, SecretFor};

    let dir = std::env::temp_dir().join(format!("rt-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("t.sqlite");
    std::fs::write(&file, b"").unwrap();
    let known_hosts = dir.join("known_hosts");
    let mut cx = headless(Appearance::Print);
    cx.update(|cx| {
        let drivers = Drivers {
            ssh: rt_driver::tunnel::SshEnv {
                known_hosts: Some(known_hosts.clone()),
                ..Default::default()
            },
        };
        Backend::install(cx, drivers, |prompt| {
            Ok(rt_app::storage::secrets::Secrets::with_store(
                keyring_core::mock::Store::new().unwrap(),
                "rt-test",
                prompt,
            ))
        })
        .unwrap()
    });
    let mut conns = Connections::default();
    let mut lite = sample()
        .connections
        .into_iter()
        .find(|c| c.engine == Engine::Sqlite)
        .unwrap();
    lite.endpoint = Endpoint::File(file.clone());
    lite.secret = SecretRef::AskEveryTime;
    conns.upsert(lite.clone());
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx
        .open_window(size(px(WINDOW.0), px(WINDOW.1)), {
            let slot = slot.clone();
            move |window, cx| {
                let w = cx.new(|cx| ConnectionsWindow::new(conns, None, None, None, window, cx));
                *slot.borrow_mut() = Some(w.clone());
                let view: AnyView = w.into();
                cx.new(|_| views::Main {
                    view,
                    on_first_render: None,
                })
            }
        })
        .unwrap();
    let w: gpui_kit::Entity<ConnectionsWindow> = slot.borrow().clone().unwrap();
    cx.update(|cx| {
        views::keep_connections(handle.into(), &w, cx);
        views::route_prompts(cx);
    });
    let in_window = |cx: &mut HeadlessAppContext,
                     f: &dyn Fn(
        &mut ConnectionsWindow,
        &mut Window,
        &mut gpui_kit::Context<ConnectionsWindow>,
    )| {
        cx.update_window(handle.into(), |_, window, cx| {
            w.update(cx, |w, cx| f(w, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    };
    let note = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let form = w.read(cx).form_view()?;
            let f = form.read(cx);
            (!f.testing()).then(|| f.note().cloned()).flatten()
        })
    };

    let test = |cx: &mut HeadlessAppContext, cfg: &ConnectionConfig| {
        in_window(cx, &|w, window, cx| {
            let mut c = w.connections().clone();
            c.upsert(cfg.clone());
            *w = ConnectionsWindow::new(c, None, None, None, window, cx);
            w.select(Some(cfg.id));
            w.start_editing(false, window, cx);
            w.form_view()
                .unwrap()
                .update(cx, |f, cx| f.press_test(window, cx));
        });
    };
    let press_test = |cx: &mut HeadlessAppContext| {
        in_window(cx, &|w, window, cx| {
            w.form_view()
                .unwrap()
                .update(cx, |f, cx| f.press_test(window, cx));
        });
    };

    // SQLite: product, version and latency.
    test(&mut cx, &lite);
    wait_for(&mut cx, "the test result", &|cx| note(cx).is_some());
    match note(&mut cx) {
        Some(Note::Ok(text)) => assert!(
            text.starts_with("Connected in ") && text.contains(" ms. SQLite 3."),
            "{text}"
        ),
        other => panic!("expected success, got {other:?}"),
    }

    // A file that can't be opened: its class and hint.
    in_window(&mut cx, &|w, window, cx| {
        w.form_view().unwrap().update(cx, |f, cx| {
            f.type_text(Field::File, "/nonexistent-rt/x.sqlite", window, cx);
            f.press_test(window, cx);
        });
    });
    wait_for(&mut cx, "the failed test", &|cx| {
        matches!(note(cx), Some(Note::Failed { .. }))
    });
    match note(&mut cx) {
        Some(Note::Failed { title, hint, .. }) => {
            assert_eq!(title, "Couldn't reach the server.");
            assert!(hint.starts_with("Check the host and port"), "{hint}");
        }
        other => panic!("expected a failure, got {other:?}"),
    }

    // Ask every time (Postgres): the prompt names the connection; Cancel
    // fails the test, a password typed there connects.
    if let Some(url) = rt_testutil::url("RT_TEST_PG17") {
        let (user, host, port, password) = url_parts(&url);
        let mut cfg = sample().connections[0].clone();
        cfg.name = "asked".into();
        cfg.endpoint = Endpoint::Tcp { host, port };
        cfg.user = Some(user);
        cfg.database = Some("postgres".into());
        cfg.tls = TlsConfig::default();
        cfg.ssh = None;
        cfg.secret = SecretRef::AskEveryTime;
        let asking = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| w.read(cx).asking().map(|(c, which)| (c.id, which)))
        };
        test(&mut cx, &cfg);
        wait_for(&mut cx, "the password prompt", &|cx| asking(cx).is_some());
        assert_eq!(asking(&mut cx), Some((cfg.id, SecretFor::Database)));
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_action(Box::new(rt_app::shell::actions::Cancel), cx)
        })
        .unwrap();
        wait_for(&mut cx, "the cancelled test", &|cx| note(cx).is_some());
        assert!(
            matches!(note(&mut cx), Some(Note::Failed { title, .. }) if title == "No password was given."),
            "{:?}",
            note(&mut cx)
        );
        assert!(asking(&mut cx).is_none());
        press_test(&mut cx);
        wait_for(&mut cx, "the password prompt again", &|cx| {
            asking(cx).is_some()
        });
        in_window(&mut cx, &|w, window, cx| {
            w.answer_prompt(&password, window, cx)
        });
        wait_for(&mut cx, "the asked test", &|cx| note(cx).is_some());
        match note(&mut cx) {
            Some(Note::Ok(text)) => assert!(text.contains(" ms. PostgreSQL 17."), "{text}"),
            other => panic!("expected success, got {other:?}"),
        }
        // Kept for the app session: not asked again.
        press_test(&mut cx);
        wait_for(&mut cx, "the second asked test", &|cx| {
            matches!(note(cx), Some(Note::Ok(_)))
        });
        assert!(asking(&mut cx).is_none());
    } else {
        println!("test-flow: RT_TEST_PG17 unset, skipping the password prompt part");
    }

    // A new SSH host: the trust sheet, then success through the tunnel.
    if let (Some(ssh), Some(db)) = (
        rt_testutil::url("RT_TEST_SSH"),
        rt_testutil::url("RT_TEST_SSH_DB"),
    ) {
        let ssh = url_parts(&ssh);
        let pg = url_parts(&db);
        let mut cfg = sample().connections[0].clone();
        cfg.endpoint = Endpoint::Tcp {
            host: pg.1.clone(),
            port: pg.2,
        };
        cfg.user = Some(pg.0.clone());
        cfg.database = Some("postgres".into());
        cfg.tls = TlsConfig::default();
        cfg.ssh = Some(SshConfig {
            host: ssh.1.clone(),
            port: ssh.2,
            user: ssh.0.clone(),
            auth: SshAuth::Password,
            secret: SecretRef::Keychain,
            use_system_ssh: false,
        });
        let id = cfg.id;
        cx.update(|cx| {
            let secrets = cx.global::<Backend>().secrets.clone().unwrap();
            secrets
                .save(id, SecretFor::Database, &rt_core::Secret::new(pg.3.clone()))
                .unwrap();
            secrets
                .save(id, SecretFor::Ssh, &rt_core::Secret::new(ssh.3.clone()))
                .unwrap();
        });
        // From the main window first: the connect stops at the new host,
        // its note shows the fingerprint, and Trust and Connect records the
        // key and connects through the tunnel.
        {
            use rt_app::model::workspace::State;
            // A profile of its own: tunnels are shared per profile, and
            // the form's test below must open a new one.
            let mut copy = cfg.clone();
            copy.id = rt_core::ConnectionId::new();
            cx.update(|cx| {
                let secrets = cx.global::<Backend>().secrets.clone().unwrap();
                secrets.copy(cfg.id, copy.id).unwrap();
            });
            let before = cx.update(|cx| cx.windows().len());
            cx.update(|cx| views::connect(copy.clone(), cx));
            cx.run_until_parked();
            let main = cx.update(|cx| cx.windows()[before]);
            let ws = cx
                .update_window(main, |root, _, cx| {
                    let m: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
                    m.read(cx)
                        .view
                        .clone()
                        .downcast::<rt_app::views::workspace::WorkspaceWindow>()
                        .unwrap()
                })
                .unwrap();
            let state = |cx: &mut HeadlessAppContext| {
                cx.update(|cx| ws.read(cx).workspace().current().unwrap().state.clone())
            };
            wait_for(&mut cx, "the unknown host", &|cx| {
                !matches!(state(cx), State::Connecting { .. })
            });
            let State::Failed(e) = state(&mut cx) else {
                panic!("expected the unknown host, got {:?}", state(&mut cx));
            };
            match rt_app::model::connections::connect_result::failed(&e) {
                Note::Failed { hint, .. } => assert!(hint.contains("SHA256:"), "{hint}"),
                other => panic!("{other:?}"),
            }
            assert!(!known_hosts.exists(), "nothing recorded before trusting");
            cx.update_window(main, |_, window, cx| {
                window.dispatch_action(Box::new(rt_app::shell::actions::TrustHostAndConnect), cx)
            })
            .unwrap();
            wait_for(&mut cx, "the tunnelled connect", &|cx| {
                matches!(state(cx), State::Connected { .. } | State::Failed(_))
            });
            assert!(
                matches!(state(&mut cx), State::Connected { .. }),
                "{:?}",
                state(&mut cx)
            );
            assert!(known_hosts.exists());
            // Unknown again, for the form's own trust sheet below.
            std::fs::remove_file(&known_hosts).unwrap();
            cx.update_window(main, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
        }
        in_window(&mut cx, &|w, window, cx| {
            let mut c = w.connections().clone();
            c.upsert(cfg.clone());
            *w = ConnectionsWindow::new(c, None, None, None, window, cx);
            w.select(Some(cfg.id));
            w.start_editing(false, window, cx);
            w.form_view()
                .unwrap()
                .update(cx, |f, cx| f.press_test(window, cx));
        });
        let fingerprint = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| {
                let form = w.read(cx).form_view()?;
                form.read(cx).asking_trust().map(str::to_string)
            })
        };
        wait_for(&mut cx, "the trust sheet", &|cx| fingerprint(cx).is_some());
        assert!(fingerprint(&mut cx).unwrap().starts_with("SHA256:"));
        assert!(!known_hosts.exists(), "nothing recorded before trusting");
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_action(Box::new(rt_app::shell::actions::Confirm), cx)
        })
        .unwrap();
        wait_for(&mut cx, "the tunnelled test", &|cx| note(cx).is_some());
        match note(&mut cx) {
            Some(Note::Ok(text)) => {
                assert!(
                    text.contains(" ms through the tunnel. PostgreSQL 17."),
                    "{text}"
                )
            }
            other => panic!("expected success through the tunnel, got {other:?}"),
        }
        assert!(
            std::fs::read_to_string(&known_hosts)
                .unwrap()
                .contains(&ssh.1)
        );
    } else {
        println!("test-flow: RT_TEST_SSH unset, skipping the SSH host-key part");
    }
    let _ = std::fs::remove_dir_all(&dir);
    Vec::new()
}

/// A saved session reopens its connections (a deleted one and one whose
/// file is gone left out), each with its tabs in order and the same one
/// active, the same connection current; a change is written back; with
/// nothing left to reopen, the connections window opens.
pub(super) fn session_flow() -> Vec<PathBuf> {
    use gpui_kit::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point,
    };
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{ObjectKind, State};
    use rt_app::shell::panes::Panes;
    use rt_app::storage::settings::Settings;
    use rt_app::storage::store::{AppState, SavedConnection, SavedSql, SavedTab, Session};

    let dir = std::env::temp_dir().join(format!("rt-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, tables: &str| {
        let f = dir.join(name);
        let db = rusqlite::Connection::open(&f).unwrap();
        db.execute_batch(tables).unwrap();
        f
    };
    let a = file(
        "a.sqlite",
        "CREATE TABLE t1 (id INTEGER PRIMARY KEY); CREATE TABLE t2 (id INTEGER PRIMARY KEY);",
    );
    let b = file("b.sqlite", "CREATE TABLE u (id INTEGER PRIMARY KEY);");
    let bad = dir.join("bad.sqlite");
    std::fs::write(&bad, "not a database, but long enough to have a header").unwrap();
    let lite = |name: &str, f: &std::path::Path| {
        let mut c = sample().connections[0].clone();
        c.id = ConnectionId::new();
        c.name = name.into();
        c.engine = Engine::Sqlite;
        c.endpoint = Endpoint::File(f.to_path_buf());
        c.user = None;
        c.database = None;
        c.secret = SecretRef::None;
        c.ssh = None;
        c.env = EnvTag::Local;
        c
    };
    let (ca, cb, gone) = (
        lite("A", &a),
        lite("B", &b),
        lite("Gone", &dir.join("gone.db")),
    );
    let cc = lite("C", &bad);
    let deleted = ConnectionId::new();
    let tab = |kind, name: &str, structure| SavedTab {
        kind,
        schema: None,
        name: name.into(),
        structure,
    };
    let entry = |id, tabs, active| SavedConnection {
        id,
        database: None,
        tabs,
        active,
    };
    let store_dir = dir.join("store");
    let store = Store::new(&store_dir);
    store
        .save_connections(&Connections {
            connections: vec![ca.clone(), cb.clone(), gone.clone(), cc.clone()],
            ..Default::default()
        })
        .unwrap();
    let mut state = AppState {
        session: Session {
            open: vec![
                entry(
                    ca.id,
                    vec![
                        tab(ObjectKind::Table, "t2", false),
                        tab(ObjectKind::Sql, "SQL Query 1", false),
                        tab(ObjectKind::Table, "t1", true),
                    ],
                    Some(2),
                ),
                entry(deleted, vec![tab(ObjectKind::Table, "x", false)], Some(0)),
                entry(gone.id, Vec::new(), None),
                entry(cb.id, vec![tab(ObjectKind::Table, "u", false)], Some(0)),
                entry(cc.id, vec![tab(ObjectKind::View, "v", true)], Some(0)),
            ],
            current: Some(0),
            bounds: Some([120., 90., 1100., 760.]),
            panes: Panes {
                sidebar: 300.,
                right: 420.,
                editor: 200.,
            },
        },
        ..Default::default()
    };
    state.set_sql_tabs(
        ca.id,
        vec![SavedSql {
            name: "SQL Query 1".into(),
            text: "select 42".into(),
        }],
    );
    store.save_state(&state).unwrap();

    let mut shots = Vec::new();
    let mut cx = headless(Appearance::Film);
    let start = |cx: &mut HeadlessAppContext| {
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
            views::install_settings(Settings::default(), None, false, cx);
            views::open_first("", false, None, cx).unwrap();
        });
    };
    start(&mut cx);
    cx.run_until_parked();
    let handle = cx.update(|cx| cx.windows()[0]);
    let w = workspace_view(&mut cx, handle);
    let tabs = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let ws = w.read(cx).workspace();
            ws.connections
                .iter()
                .map(|c| {
                    let names: Vec<_> = c
                        .tabs
                        .iter()
                        .map(|t| format!("{}{}", t.name, if t.structure { "*" } else { "" }))
                        .collect();
                    (
                        c.cfg.name.clone(),
                        names,
                        c.active_tab,
                        matches!(c.state, State::Connected { .. }),
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let failed = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            w.read(cx)
                .workspace()
                .connections
                .iter()
                .any(|c| matches!(c.state, State::Failed(_)))
        })
    };
    wait_for(&mut cx, "A and B reconnected, C failed", &|cx| {
        let t = tabs(cx);
        t.len() == 3 && t[0].3 && t[1].3 && failed(cx)
    });
    assert_eq!(
        tabs(&mut cx),
        vec![
            (
                "A".to_string(),
                vec!["t2".to_string(), "SQL Query 1".into(), "t1*".into()],
                Some(2),
                true
            ),
            ("B".to_string(), vec!["u".to_string()], Some(0), true),
            ("C".to_string(), Vec::new(), None, false),
        ]
    );
    assert_eq!(
        cx.update(|cx| w.read(cx).workspace().active),
        Some(0),
        "A, current as it was"
    );
    assert_eq!(
        cx.update(|cx| w.read(cx).panes()),
        Panes {
            sidebar: 300.,
            right: 420.,
            editor: 200.
        },
        "pane sizes as they were left"
    );
    shots.extend(shot(&mut cx, handle, "session-restored-film"));

    // Resizing panes: the sidebar's edge (its last pixels, x 296..300)
    // follows a drag, and a double-click puts it back.
    let mouse = |cx: &mut HeadlessAppContext, events: Vec<PlatformInput>| {
        for e in events {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.dispatch_event(e, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    };
    let at = |x: f32| point(px(x), px(400.));
    let down = |x: f32, clicks: usize| {
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at(x),
            modifiers: Modifiers::default(),
            click_count: clicks,
            first_mouse: false,
        })
    };
    let up = |x: f32, clicks: usize| {
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at(x),
            modifiers: Modifiers::default(),
            click_count: clicks,
        })
    };
    let moved = |x: f32| {
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at(x),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })
    };
    let sidebar = |cx: &mut HeadlessAppContext| cx.update(|cx| w.read(cx).panes().sidebar);
    mouse(
        &mut cx,
        vec![
            down(298., 1),
            moved(310.),
            moved(330.),
            moved(358.),
            up(358., 1),
        ],
    );
    assert_eq!(sidebar(&mut cx), 358., "the edge follows the pointer");
    mouse(
        &mut cx,
        vec![down(356., 1), moved(150.), moved(40.), up(40., 1)],
    );
    assert_eq!(sidebar(&mut cx), 160., "no narrower than its least");
    mouse(
        &mut cx,
        vec![down(158., 1), up(158., 1), down(158., 2), up(158., 2)],
    );
    assert_eq!(sidebar(&mut cx), 232., "a double-click: its default");
    mouse(
        &mut cx,
        vec![down(230., 1), moved(250.), moved(270.), up(270., 1)],
    );
    assert_eq!(sidebar(&mut cx), 270.);

    // A change is written back: B current, a tab opened on it.
    cx.update(|cx| {
        w.update(cx, |w, cx| {
            w.show_connection(cb.id, cx);
            w.open_object(ObjectKind::Table, None, "t9", cx);
        })
    });
    let saved =
        |_: &mut HeadlessAppContext| Store::new(&store_dir).load_state().unwrap().value.session;
    // The write waits for the changes to settle (a fake clock here).
    cx.run_until_parked();
    assert_eq!(saved(&mut cx).open.len(), 5, "not yet: as seeded");
    cx.advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(saved(&mut cx).current, Some(1));
    let s = saved(&mut cx);
    assert_eq!(
        s.open.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![ca.id, cb.id, cc.id],
        "the deleted one and the gone file are no longer listed"
    );
    assert_eq!(s.open[1].active, Some(1), "t9");
    assert_eq!(
        s.open[2].tabs,
        vec![tab(ObjectKind::View, "v", true)],
        "C hasn't connected: its tabs kept for when it does"
    );
    assert!(s.bounds.is_some());
    assert_eq!(s.panes.sidebar, 270., "the dragged size is kept");

    // Nothing left to reopen: the connections window.
    let mut empty = Store::new(&store_dir).load_state().unwrap().value;
    empty.session.open = vec![entry(deleted, Vec::new(), None)];
    Store::new(&store_dir).save_state(&empty).unwrap();
    let mut cx = headless(Appearance::Film);
    start(&mut cx);
    cx.run_until_parked();
    let handle = cx.update(|cx| cx.windows()[0]);
    cx.update_window(handle, |root, _, cx| {
        let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
        assert!(
            main.read(cx)
                .view
                .clone()
                .downcast::<ConnectionsWindow>()
                .is_ok(),
            "the connections window"
        );
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// Files dropped on a window open as SQLite connections; a saved one to the
/// file is used, the others are new and Local, and a file that isn't
/// SQLite is ignored.
pub(super) fn open_files_flow() -> Vec<PathBuf> {
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput, point};
    use rt_app::backend::Backend;
    use rt_app::model::workspace::State;
    use rt_app::storage::settings::Settings;

    let dir = std::env::temp_dir().join(format!("rt-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cache = dir.join("cache.sqlite");
    let fresh = dir.join("Fresh copy.db");
    for f in [&cache, &fresh] {
        let db = rusqlite::Connection::open(f).unwrap();
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .unwrap();
    }
    let csv = dir.join("rows.csv");
    std::fs::write(&csv, "id\n1\n").unwrap();
    // DuckDB's, by its header: the name says nothing.
    let duck = dir.join("warehouse.data");
    rt_driver::shared_connection(&duck)
        .unwrap()
        .execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
        .unwrap();
    let mut saved = sample().connections[0].clone();
    saved.id = ConnectionId::new();
    saved.name = "Fleet cache".into();
    saved.engine = Engine::Sqlite;
    saved.endpoint = Endpoint::File(cache.clone());
    saved.user = None;
    saved.database = None;
    saved.secret = SecretRef::None;
    saved.ssh = None;
    saved.env = EnvTag::Staging;
    let store_dir = dir.join("store");
    Store::new(&store_dir)
        .save_connections(&Connections {
            connections: vec![saved.clone()],
            ..Default::default()
        })
        .unwrap();
    let mut settings = Settings::default();
    settings.safe_mode.local = SafeMode::ReadOnly;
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
        views::install_settings(settings, None, true, cx);
        views::show_connections(cx);
    });
    cx.run_until_parked();
    let list = cx.update(|cx| cx.windows()[0]);
    let at = point(px(400.), px(300.));
    let drop = |cx: &mut HeadlessAppContext, e: FileDropEvent| {
        cx.update_window(list, |_, window, cx| {
            window.dispatch_event(PlatformInput::FileDrop(e), cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    drop(
        &mut cx,
        FileDropEvent::Entered {
            position: at,
            paths: ExternalPaths(
                vec![csv.clone(), cache.clone(), fresh.clone(), duck.clone()].into(),
            ),
        },
    );
    drop(&mut cx, FileDropEvent::Pending { position: at });
    shots.extend(shot(&mut cx, list, "open-files-drag-film"));
    drop(&mut cx, FileDropEvent::Submit { position: at });
    wait_for(&mut cx, "the main window", &|cx| {
        cx.update(|cx| cx.windows().len()) == 2
    });
    let handle = cx.update(|cx| cx.windows().into_iter().find(|h| *h != list).unwrap());
    let w = workspace_view(&mut cx, handle);
    let opened = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            w.read(cx)
                .workspace()
                .connections
                .iter()
                .map(|c| (c.cfg.clone(), c.state.clone()))
                .collect::<Vec<_>>()
        })
    };
    wait_for(&mut cx, "all three connected", &|cx| {
        let o = opened(cx);
        o.len() == 3 && o.iter().all(|(_, s)| matches!(s, State::Connected { .. }))
    });
    let o = opened(&mut cx);
    assert_eq!(o[0].0, saved, "the saved connection, as it is");
    let new = &o[1].0;
    assert_eq!(
        (new.name.as_str(), new.env, new.safe_mode),
        ("Fresh copy.db", EnvTag::Local, SafeMode::ReadOnly)
    );
    assert_eq!(new.endpoint, Endpoint::File(fresh.clone()));
    assert_eq!(
        (o[2].0.engine, &o[2].0.endpoint),
        (Engine::DuckDb, &Endpoint::File(duck.clone()))
    );
    assert_eq!(
        Store::new(&store_dir)
            .load_connections()
            .unwrap()
            .value
            .connections,
        vec![saved],
        "the new one isn't saved"
    );
    shots.extend(shot(&mut cx, handle, "open-files-film"));

    // Saving an open profile: the connection connects again with it.
    let before = opened(&mut cx)[0].1.clone();
    let mut edited = opened(&mut cx)[0].0.clone();
    edited.safe_mode = SafeMode::ReadOnly;
    cx.update(|cx| views::profile_saved(edited.clone(), cx));
    wait_for(&mut cx, "connected again", &|cx| {
        let o = opened(cx);
        matches!(o[0].1, State::Connected { .. }) && o[0].1 != before
    });
    assert_eq!(opened(&mut cx)[0].0, edited, "the saved profile is in use");

    // ⌘N with the main window in front: the connections window comes
    // forward with a new connection's form.
    cx.update(rt_app::shell::menus::install_actions);
    // The menu bar asks the app, which counts app-level handlers.
    cx.update_window(handle, |_, window, _| window.activate_window())
        .unwrap();
    let enabled = cx.update(|cx| cx.is_action_available(&rt_app::shell::actions::NewConnection));
    assert!(enabled, "New Connection is enabled in the main window");
    cx.update_window(handle, |_, window, cx| {
        window.dispatch_action(Box::new(rt_app::shell::actions::NewConnection), cx)
    })
    .unwrap();
    cx.run_until_parked();
    let form_open = cx
        .update_window(list, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            let w: gpui_kit::Entity<ConnectionsWindow> =
                main.read(cx).view.clone().downcast().unwrap();
            w.read(cx).form_view().is_some()
        })
        .unwrap();
    assert!(form_open, "⌘N opens the new connection form");
    let _ = std::fs::remove_dir_all(&dir);
    shots
}

/// The Settings window, on a SQLite file: each setting changes
/// what it governs without a restart; a broken file is the defaults and
/// the banner.
pub(super) fn settings_flow() -> Vec<PathBuf> {
    use rt_app::backend::Backend;
    use rt_app::model::workspace::{Activity, Loaded, ObjectKind, State};
    use rt_app::shell::actions::{
        CloseSettings, NewSqlTab, Refresh, RestoreDefaults, SettingChoice,
    };
    use rt_app::storage::settings::{Choice, Field, Settings, ThemeChoice};
    use rt_app::views::settings::SettingsWindow;
    use rt_app::views::workspace::WorkspaceWindow;

    let dir = std::env::temp_dir().join(format!("rt-settings-{}", std::process::id()));
    let (mut cfg, _) = flow_configs(&dir, "settings-flow", SafeMode::Off)
        .into_iter()
        .find(|(c, _)| c.engine == Engine::Sqlite)
        .unwrap();
    cfg.id = ConnectionId::new();
    cfg.name = "settings-SQLite".into();
    let store_dir = dir.join("store");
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
        cx.set_global(rt_app::storage::store::Store::new(&store_dir));
        views::install_settings(Settings::default(), None, true, cx);
        views::connect(cfg.clone(), cx);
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
    let act = |cx: &mut HeadlessAppContext,
               h: gpui_kit::AnyWindowHandle,
               a: Box<dyn gpui_kit::Action>| {
        cx.update_window(h, |_, window, cx| {
            window.refresh();
            window.dispatch_action(a, cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    let run = |cx: &mut HeadlessAppContext, sql: &'static str| -> Activity {
        in_window(cx, &|w, window, cx| w.run(sql, window, cx));
        wait_for(cx, sql, &|cx| {
            !matches!(current(cx).activity().clone(), Activity::Running { .. })
        });
        current(cx).activity().clone()
    };
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Sql, None, "setup", cx)
    });
    for sql in [
        "CREATE TABLE rt_set (id INTEGER PRIMARY KEY, v TEXT)",
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 120) \
         INSERT INTO rt_set SELECT x, CASE WHEN x = 1 THEN NULL ELSE 'v' || x END FROM n",
    ] {
        let a = run(&mut cx, sql);
        assert!(matches!(a, Activity::Done { .. }), "{sql}: {a:?}");
    }
    act(&mut cx, handle, Box::new(Refresh));
    wait_for(&mut cx, "the table listed", &|cx| {
        let c = current(cx);
        matches!(c.catalog.objects, Loaded::Ready(_))
            && c.catalog.objects().iter().any(|o| o.name == "rt_set")
    });
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Table, None, "rt_set", cx)
    });
    let rows = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| w.read(cx).table_page(cx))
            .and_then(|(_, _, d)| d)
            .map(|d| d.rows.len())
    };
    let refresh = |cx: &mut HeadlessAppContext| {
        cx.update_window(handle, |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
    };
    wait_for(&mut cx, "the first page", &|cx| rows(cx) == Some(120));

    // The window: ⌘, opens it once; again brings it forward.
    cx.update(views::show_settings);
    cx.update(views::show_settings);
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 2, "one Settings window");
    let sh = windows[1];
    let sw: gpui_kit::Entity<SettingsWindow> = cx
        .update_window(sh, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            main.read(cx)
                .view
                .clone()
                .downcast::<SettingsWindow>()
                .unwrap()
        })
        .unwrap();
    let settings = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| rt_app::storage::settings::current(cx).clone())
    };
    let type_field = |cx: &mut HeadlessAppContext, f: Field, text: &str| {
        let text = text.to_string();
        cx.update_window(sh, |_, window, cx| {
            sw.update(cx, |s, cx| s.type_field(f, &text, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    };
    let error = |cx: &mut HeadlessAppContext, f: Field| {
        cx.update(|cx| sw.read(cx).fields(cx))
            .into_iter()
            .find(|(g, _, _)| *g == f)
            .and_then(|(_, _, e)| e)
    };
    let saved = || std::fs::read_to_string(store_dir.join("settings.toml")).unwrap_or_default();

    // Rows per page: out of range is refused; in range, the table's first
    // page again, that many rows; saved.
    type_field(&mut cx, Field::PageSize, "49");
    assert_eq!(
        error(&mut cx, Field::PageSize),
        Some("A whole number from 50 to 5,000.")
    );
    assert_eq!(settings(&mut cx).page_size, 300);
    shots.extend(shot(&mut cx, sh, "settings-error-film"));
    type_field(&mut cx, Field::PageSize, "50");
    assert_eq!(error(&mut cx, Field::PageSize), None);
    assert_eq!(settings(&mut cx).page_size, 50);
    assert!(saved().contains("page_size = 50"), "{}", saved());
    refresh(&mut cx);
    wait_for(&mut cx, "a 50-row page", &|cx| rows(cx) == Some(50));

    // NULL shown as: the grid's NULL word.
    type_field(&mut cx, Field::NullText, "∅");
    let grid = cx.update(|cx| w.read(cx).active_grid()).unwrap();
    let null_cell = cx.update(|cx| {
        use gpui_kit::component::table::TableDelegate as _;
        grid.read(cx).delegate().cell_text(0, 2, cx)
    });
    assert_eq!(null_cell, "∅");

    // Theme: held dark, held light, then following macOS again.
    act(
        &mut cx,
        sh,
        Box::new(SettingChoice(Choice::Theme(ThemeChoice::Dark))),
    );
    assert_eq!(
        cx.update(|cx| theme::Theme::get(cx).appearance),
        Appearance::Print
    );
    // Every window redraws in it: the workspace's sidebar, sampled
    // (its window is 1280 × 820).
    let sidebar = |cx: &mut HeadlessAppContext| {
        // No refresh here: the app's own redraw.
        cx.run_until_parked();
        let image = cx.capture_screenshot(handle).unwrap();
        let p = image.get_pixel(100 * image.width() / 1280, 700 * image.height() / 820);
        (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])
    };
    assert_eq!(sidebar(&mut cx), theme::PRINT.side, "the workspace redrawn");
    shots.extend(shot(&mut cx, sh, "settings-print"));
    act(
        &mut cx,
        sh,
        Box::new(SettingChoice(Choice::Theme(ThemeChoice::Light))),
    );
    assert_eq!(sidebar(&mut cx), theme::FILM.side, "the workspace redrawn");
    assert_eq!(
        cx.update(|cx| theme::Theme::get(cx).appearance),
        Appearance::Film
    );
    assert!(saved().contains("theme = \"light\""), "{}", saved());
    shots.extend(shot(&mut cx, sh, "settings-film"));

    // Query timeout: a statement past it is cancelled as timed out.
    type_field(&mut cx, Field::QueryTimeout, "1");
    assert_eq!(settings(&mut cx).query_timeout, Some(1));
    in_window(&mut cx, &|w, _, cx| {
        w.open_object(ObjectKind::Sql, None, "setup", cx)
    });
    let a = run(
        &mut cx,
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
    );
    assert!(
        matches!(&a, Activity::Failed { title } if title == "The statement timed out."),
        "{a:?}"
    );
    type_field(&mut cx, Field::QueryTimeout, "");
    assert_eq!(settings(&mut cx).query_timeout, None);

    // Editor: ⇥ indents by the tab size; names aren't suggested as you
    // type when off, ⌃Space still asks.
    // The editor is open before the change: it applies to it live.
    act(&mut cx, handle, Box::new(NewSqlTab));
    let editor = cx.update(|cx| w.read(cx).editor()).unwrap();
    act(&mut cx, sh, Box::new(SettingChoice(Choice::TabSize(4))));
    act(&mut cx, sh, Box::new(SettingChoice(Choice::Suggest(false))));
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |e, cx| e.focus(window, cx))
    })
    .unwrap();
    press(&mut cx, handle, &["tab"]);
    assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "    ");
    let open =
        |cx: &mut HeadlessAppContext| cx.update(|cx| editor.read(cx).completion_menu_state().open);
    press(&mut cx, handle, &["s", "e"]);
    assert!(!open(&mut cx), "not as you type");
    press(&mut cx, handle, &["ctrl-space"]);
    wait_for(&mut cx, "the list on ⌃Space", &|cx| open(cx));
    press(&mut cx, handle, &["escape"]);
    act(&mut cx, sh, Box::new(SettingChoice(Choice::Suggest(true))));
    press(&mut cx, handle, &["l"]);
    wait_for(&mut cx, "the list as you type", &|cx| open(cx));
    press(&mut cx, handle, &["escape"]);

    // Safe mode: what a new connection starts in.
    act(
        &mut cx,
        sh,
        Box::new(SettingChoice(Choice::SafeMode(
            EnvTag::Staging,
            SafeMode::ReadOnly,
        ))),
    );
    let mut form = rt_app::model::connections::connection_form::ConnectionForm::with_defaults(
        settings(&mut cx).safe_mode,
    );
    form.set_env(EnvTag::Staging);
    assert_eq!(form.safe_mode, SafeMode::ReadOnly);
    assert!(saved().contains("staging = \"read_only\""), "{}", saved());

    // Restore defaults: everything, and the fields show it.
    act(&mut cx, sh, Box::new(RestoreDefaults));
    assert_eq!(settings(&mut cx), Settings::default());
    let fields = cx.update(|cx| sw.read(cx).fields(cx));
    assert!(
        fields.contains(&(Field::PageSize, "300".into(), None)),
        "{fields:?}"
    );
    assert!(
        fields.contains(&(Field::NullText, "NULL".into(), None)),
        "{fields:?}"
    );

    // Esc closes it.
    act(&mut cx, sh, Box::new(CloseSettings));
    assert_eq!(cx.update(|cx| cx.windows()).len(), 1);

    // An unreadable settings.toml: moved aside, the defaults, the banner.
    std::fs::write(store_dir.join("settings.toml"), "page_size = [\n").unwrap();
    let loaded = rt_app::storage::store::Store::new(&store_dir)
        .load_settings()
        .unwrap();
    assert_eq!(loaded.value, Settings::default());
    let broken = loaded.broken.clone().unwrap();
    assert!(broken.ends_with("settings.toml.broken") && broken.exists());
    cx.update(|cx| {
        cx.set_global(rt_app::views::settings::Loaded {
            broken: Some(broken),
        });
        views::show_settings(cx);
    });
    let windows = cx.update(|cx| cx.windows());
    let sh = windows[1];
    let banners = cx
        .update_window(sh, |root, _, cx| {
            let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
            let s = main
                .read(cx)
                .view
                .clone()
                .downcast::<SettingsWindow>()
                .unwrap();
            s.read(cx).banners()
        })
        .unwrap();
    assert_eq!(banners, vec!["Your settings couldn't be read."]);
    shots.extend(shot(&mut cx, sh, "settings-broken-film"));
    let _ = std::fs::remove_dir_all(&dir);
    shots
}
