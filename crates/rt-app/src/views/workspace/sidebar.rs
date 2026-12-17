//! The object sidebar, and the catalog behind it: loading it, choosing
//! and opening objects, switching database, refreshing.

use super::*;

impl WorkspaceWindow {
    /// The object sidebar.
    pub(super) fn sidebar(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        // "fleet / public" at the bottom, once there is a list.
        let switcher = self
            .ws
            .current()
            .filter(|c| c.is_connected())
            .filter(|c| matches!(c.catalog.objects, Loaded::Ready(_)))
            .map(|c| match (&c.catalog.database, &c.catalog.schema) {
                (Some(db), Some(s)) => format!("{db} / {s}"),
                (Some(db), None) => db.clone(),
                (None, _) => "Choose a database".into(),
            });
        let catalog = self.ws.current().filter(|c| c.is_connected());
        let muted = |text: String| {
            div()
                .px(px(metrics::SPACE[5]))
                .py(px(metrics::SPACE[2]))
                .text_color(color(p.muted))
                .child(text)
        };
        let documents = catalog.is_some_and(|c| !c.runs_sql());
        let content: AnyElement = match catalog.map(|c| &c.catalog) {
            None => div().into_any_element(),
            Some(c) => match &c.objects {
                Loaded::NotLoaded | Loaded::Loading => div()
                    .flex()
                    .flex_col()
                    .child(muted("Loading objects…".into()))
                    .child(skeleton_bars(p))
                    .into_any_element(),
                Loaded::Failed(e) => {
                    let (title, hint) = match connect_result::failed(e) {
                        connect_result::Note::Failed { title, hint, .. } => (title, hint),
                        connect_result::Note::Ok(t) => (t, String::new()),
                    };
                    div()
                        .px(px(metrics::SPACE[5]))
                        .py(px(metrics::SPACE[2]))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(metrics::SPACE[0]))
                        .child(
                            div()
                                .font(fonts::ui(FontWeight::BOLD))
                                .text_color(color(p.err))
                                .child(title),
                        )
                        .when(!hint.is_empty(), |d| {
                            d.child(div().text_color(color(p.muted)).child(hint))
                        })
                        .child(div().mt(px(metrics::SPACE[2])).child(button(
                            "reload",
                            "Reload",
                            None,
                            ButtonKind::Normal,
                            Box::new(Refresh),
                            p,
                        )))
                        .into_any_element()
                }
                Loaded::Ready(_) if c.rows.is_empty() && !c.filter.trim().is_empty() => {
                    muted(format!("No objects match “{}”", c.filter.trim())).into_any_element()
                }
                Loaded::Ready(_) if c.database.is_none() => {
                    muted("No database chosen".into()).into_any_element()
                }
                Loaded::Ready(_) if c.rows.is_empty() => {
                    let none = if documents {
                        "No collections or views"
                    } else {
                        "No tables, views or functions"
                    };
                    muted(none.into()).into_any_element()
                }
                Loaded::Ready(_) => uniform_list(
                    "objects",
                    c.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let p = Theme::get(cx).palette();
                        range
                            .map(|r| this.sidebar_row(r, p, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.list)
                .flex_1()
                .into_any_element(),
            },
        };
        div()
            .id("sidebar")
            .track_focus(&self.sidebar_focus)
            .key_context(SIDEBAR)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::open_object_action))
            .on_action(cx.listener(Self::open_new_tab_action))
            .on_action(cx.listener(Self::open_structure_action))
            .on_action(cx.listener(Self::copy_name))
            .on_action(cx.listener(Self::truncate_table))
            .on_action(cx.listener(Self::export_object))
            .on_action(cx.listener(Self::import_object))
            .on_action(cx.listener(Self::drop_object))
            .on_action(cx.listener(Self::clear_filter))
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.side))
            .border_r_1()
            .border_color(color(p.rule))
            .when(catalog.is_some(), |d| {
                d.child(
                    div().p(px(metrics::SPACE[3])).child(
                        form::field(p)
                            .child(
                                Icon::new(IconName::Search)
                                    .size_3p5()
                                    .text_color(color(p.muted)),
                            )
                            .child(
                                Input::new(&self.filter)
                                    .appearance(false)
                                    .with_size(Size::XSmall),
                            ),
                    ),
                )
            })
            .child(div().flex_1().min_h_0().flex().flex_col().child(content))
            .when_some(switcher, |d, label| {
                d.child(
                    div()
                        .id("db-switch")
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(metrics::SPACE[2]))
                        .px(px(metrics::SPACE[4]))
                        .py(px(metrics::SPACE[2]))
                        .border_t_1()
                        .border_color(color(p.rule))
                        .text_color(color(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(color(p.sel)))
                        .child(Icon::new(IconName::Database).size_3p5())
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(
                            div()
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_size(px(type_scale::META))
                                .text_color(color(p.faint))
                                .child("⌘K"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_picker(Which::Switch, window, cx);
                        })),
                )
            })
    }

    /// One 26px line of the list: a section label or an object.
    pub(super) fn sidebar_row(&self, r: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .id(("object-row", r))
            .w_full()
            .h(px(metrics::ROW))
            .flex()
            .items_center();
        let Some(c) = self.ws.current().map(|c| &c.catalog) else {
            return row.into_any_element();
        };
        match c.rows.get(r) {
            None => row.into_any_element(),
            Some(Row::Header { section, count }) => row
                .child(
                    group_label(section.label(), Some(*count), p)
                        .w_full()
                        .pt_0()
                        .pb_0(),
                )
                .into_any_element(),
            Some(Row::Object(i)) => {
                let i = *i;
                let Some(o) = c.objects().get(i) else {
                    return row.into_any_element();
                };
                let on = c.selected == Some(i);
                let icon = match o.kind {
                    rt_core::ObjectKind::Table => IconName::Table2,
                    rt_core::ObjectKind::View | rt_core::ObjectKind::MaterializedView => {
                        IconName::Eye
                    }
                    rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure => {
                        IconName::SquareFunction
                    }
                    rt_core::ObjectKind::Trigger => IconName::Zap,
                };
                let focus = self.sidebar_focus.clone();
                let kind = o.kind;
                // A collection takes documents (JSON, JSON Lines or CSV).
                let documents = self.ws.current().is_some_and(|c| !c.runs_sql());
                row.px(px(metrics::SPACE[5]))
                    .gap(px(metrics::SPACE[2]))
                    .cursor_pointer()
                    .when(on, |d| d.bg(color(p.sel)).font(fonts::ui(FontWeight::BOLD)))
                    .hover(|s| s.bg(color(p.sel)))
                    .child(Icon::new(icon).size_3p5().text_color(color(if on {
                        p.line
                    } else {
                        p.muted
                    })))
                    .child(div().min_w_0().truncate().child(o.name.clone()))
                    .when_some(
                        o.table
                            .clone()
                            .filter(|_| o.kind == rt_core::ObjectKind::Trigger),
                        |d, t| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_color(color(p.faint))
                                    .child(format!("on {t}")),
                            )
                        },
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(c) = this.ws.current_mut() {
                                c.catalog.selected = Some(i);
                            }
                            this.sidebar_focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if let Some(c) = this.ws.current_mut() {
                            c.catalog.selected = Some(i);
                        }
                        this.sidebar_focus.focus(window, cx);
                        if ev.click_count() >= 2 {
                            this.open_selected(false, false, cx);
                        }
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, _| {
                        let menu = menu
                            .action_context(focus.clone())
                            .menu(label::OPEN, Box::new(OpenObject))
                            .menu(label::OPEN_IN_NEW_TAB, Box::new(OpenObjectInNewTab))
                            .menu(label::OPEN_STRUCTURE, Box::new(OpenStructure))
                            .separator()
                            .menu(label::COPY_NAME, Box::new(CopyObjectName));
                        // What has rows to export.
                        let menu = match kind {
                            rt_core::ObjectKind::Table
                            | rt_core::ObjectKind::View
                            | rt_core::ObjectKind::MaterializedView => {
                                menu.menu(label::EXPORT, Box::new(ExportObject))
                            }
                            _ => menu,
                        };
                        // Rows go into a table only.
                        let menu = match (kind, documents) {
                            (rt_core::ObjectKind::Table, false) => {
                                menu.menu("Import CSV…", Box::new(ImportCsv))
                            }
                            (rt_core::ObjectKind::Table, true) => {
                                menu.menu("Import…", Box::new(ImportCsv))
                            }
                            _ => menu,
                        };
                        // What can be emptied or dropped.
                        match kind {
                            rt_core::ObjectKind::Table if documents => menu
                                .separator()
                                .menu("Truncate Collection…", Box::new(TruncateTable))
                                .menu("Drop Collection…", Box::new(DropObject)),
                            rt_core::ObjectKind::Table => menu
                                .separator()
                                .menu("Truncate Table…", Box::new(TruncateTable))
                                .menu("Drop Table…", Box::new(DropObject)),
                            rt_core::ObjectKind::View => {
                                menu.separator().menu("Drop View…", Box::new(DropObject))
                            }
                            rt_core::ObjectKind::MaterializedView => menu
                                .separator()
                                .menu("Drop Materialized View…", Box::new(DropObject)),
                            _ => menu,
                        }
                    })
                    .into_any_element()
            }
        }
    }
}

impl WorkspaceWindow {
    /// Reads the connection's objects for the sidebar: the listed database
    /// (the profile's, SQLite's `main`, else the first non-system one).
    pub(super) fn load_catalog(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some(c) = self.ws.find(id).map(|i| &mut self.ws.connections[i]) else {
            return;
        };
        let State::Connected { handle, .. } = c.state else {
            return;
        };
        if cx.try_global::<Backend>().is_none() {
            return;
        }
        c.catalog.objects = Loaded::Loading;
        let (known, engine) = (c.listed_database(), c.cfg.engine);
        cx.spawn(async move |this, cx| {
            let load = |request: CatalogRequest, cx: &mut AsyncApp| {
                cx.update(|cx| cx.global::<Backend>().load(handle, request))
            };
            let result = async {
                let database = match known {
                    Some(db) => db,
                    None => match catalog(&load(CatalogRequest::Databases, cx)).await? {
                        CatalogData::Databases(all) => {
                            match crate::model::workspace::first_user_database(engine, all) {
                                Some(db) => db,
                                // Only system databases: nothing chosen; ⌘K picks one.
                                None => return Ok((None, Vec::new())),
                            }
                        }
                        _ => return Err(DbError::ConnectionLost),
                    },
                };
                let request = CatalogRequest::Objects {
                    database: database.clone(),
                };
                match catalog(&load(request, cx)).await? {
                    CatalogData::Objects(objects) => Ok((Some(database), objects)),
                    _ => Err(DbError::ConnectionLost),
                }
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(i) = this.ws.find(id) else { return };
                let c = &mut this.ws.connections[i];
                let catalog = &mut c.catalog;
                match result {
                    Ok((database, objects)) => {
                        catalog.database = database;
                        catalog.set_objects(objects, c.cfg.engine.info().default_schema);
                    }
                    Err(e) => catalog.objects = Loaded::Failed(e),
                }
                this.refresh_open_picker(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// An open ⌘P picker lists what loaded after it opened.
    pub(super) fn refresh_open_picker(&mut self, cx: &mut Context<Self>) {
        if self
            .sheet
            .as_ref()
            .and_then(Sheet::picker)
            .is_some_and(|p| p.which == Which::Open)
        {
            let items = self.picker_items(Which::Open, cx);
            if let Some(p) = self.sheet.as_mut().and_then(Sheet::picker_mut) {
                p.model.set_items(items);
            }
        }
    }

    /// The current connection's sidebar list, without the service
    /// (snapshots): loading, failed, or these objects.
    pub fn set_catalog(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        if let Some(c) = self.ws.current_mut() {
            match loaded {
                Loaded::Ready(objects) => {
                    // As a load does: the profile's database.
                    if c.catalog.database.is_none() {
                        c.catalog.database = c.cfg.database.clone();
                    }
                    let preferred = c.cfg.engine.info().default_schema;
                    c.catalog.set_objects(objects, preferred)
                }
                other => c.catalog.objects = other,
            }
        }
        self.refresh_open_picker(cx);
        cx.notify();
    }

    /// The server's databases for ⌘K, without the service (snapshots).
    pub fn set_databases(&mut self, databases: &[&str], cx: &mut Context<Self>) {
        if let Some(c) = self.ws.current_mut() {
            c.catalog.databases = databases.iter().map(|d| d.to_string()).collect();
        }
        cx.notify();
    }

    /// Types into the sidebar's filter (snapshots; typing does the same).
    pub fn set_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |f, cx| f.set_value(text.to_string(), window, cx));
        if let Some(c) = self.ws.current_mut() {
            c.catalog.filter = text.to_string();
            c.catalog.refilter();
        }
        cx.notify();
    }

    /// Moves focus to the sidebar, as clicking in it does.
    pub fn focus_sidebar(&self, window: &mut Window, cx: &mut App) {
        self.sidebar_focus.focus(window, cx);
    }

    /// Selects a sidebar object by name (snapshots and tests).
    pub fn select_object(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(c) = self.ws.current_mut() {
            c.catalog.selected = c.catalog.objects().iter().position(|o| o.name == name);
        }
        cx.notify();
    }

    pub(super) fn selected_object(&self) -> Option<&DbObject> {
        let c = self.ws.current()?;
        c.catalog.objects().get(c.catalog.selected?)
    }

    pub(super) fn open_selected(&mut self, new_tab: bool, structure: bool, cx: &mut Context<Self>) {
        let Some(o) = self.selected_object().cloned() else {
            return;
        };
        let (kind, name, structure) = match o.kind {
            rt_core::ObjectKind::Table => (ObjectKind::Table, o.name, structure),
            rt_core::ObjectKind::View | rt_core::ObjectKind::MaterializedView => {
                (ObjectKind::View, o.name, structure)
            }
            rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure => {
                (ObjectKind::Function, o.name, structure)
            }
            // A trigger opens its table's structure.
            rt_core::ObjectKind::Trigger => (ObjectKind::Table, o.table.unwrap_or(o.name), true),
        };
        let tab = ObjectTab {
            structure,
            ..ObjectTab::new(kind, o.schema, name)
        };
        if new_tab {
            self.ws.open_new_tab(tab);
        } else {
            self.ws.open_tab(tab);
        }
        cx.notify();
    }

    pub(super) fn open_object_action(
        &mut self,
        _: &OpenObject,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected(false, false, cx);
    }

    pub(super) fn open_new_tab_action(
        &mut self,
        _: &OpenObjectInNewTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected(true, false, cx);
    }

    pub(super) fn open_structure_action(
        &mut self,
        _: &OpenStructure,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected(false, true, cx);
    }

    pub(super) fn copy_name(&mut self, _: &CopyObjectName, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(o) = self.selected_object() {
            cx.write_to_clipboard(ClipboardItem::new_string(o.name.clone()));
        }
    }

    /// A statement run on connection `id` changed the schema
    /// (`SchemaChanged`): its objects and the structures are read again,
    /// as ⌘R reads them.
    pub(super) fn schema_changed(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        self.load_catalog(id, cx);
        self.structures.clear();
        // Its open tables' pages too, with their row keys, when next shown:
        // they kept columns that were gone, or a failure from
        // before the table existed. One with staged changes keeps them.
        let keys: Vec<String> = self
            .ws
            .connections
            .iter()
            .filter(|c| c.cfg.id == id)
            .flat_map(|c| c.tabs.iter().map(|t| c.table_key(t)))
            .collect();
        for key in keys {
            let Some(tv) = self.tables.get_mut(&key) else {
                continue;
            };
            let pending = tv
                .grid
                .as_ref()
                .and_then(|g| g.read(cx).delegate().changes().map(|c| !c.is_empty()))
                .unwrap_or(false);
            if !pending && !tv.loading {
                tv.order = None;
                tv.stale = Some(tv.pager.page);
            }
        }
    }

    pub(super) fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        if !self.go_on(
            self.browsing_key(),
            |w, window, cx| w.refresh(&Refresh, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        if let Some(id) = self.ws.current().map(|c| c.cfg.id) {
            self.load_catalog(id, cx);
        }
        // The structure shown is read again; others when next shown.
        self.structures.clear();
        // The page shown too, with its row key read again.
        if let Some(key) = self.browsing_key()
            && let Some(tv) = self.tables.get_mut(&key)
        {
            tv.order = None;
            let page = tv.pager.page;
            self.load_page(&key, page, window, cx);
        }
    }

    pub(super) fn step_object(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current_mut() else {
            return;
        };
        c.catalog.selected =
            crate::model::workspace::sidebar::step(&c.catalog.rows, c.catalog.selected, by);
        if let Some(sel) = c.catalog.selected
            && let Some(row) = c.catalog.rows.iter().position(|r| *r == Row::Object(sel))
        {
            self.list.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    pub(super) fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step_object(1, cx);
    }

    pub(super) fn select_previous(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_object(-1, cx);
    }

    pub(super) fn clear_filter(
        &mut self,
        _: &ClearSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_filter("", window, cx);
    }

    pub(super) fn switch_database(
        &mut self,
        _: &SwitchDatabase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_picker(Which::Switch, window, cx);
    }

    pub(super) fn open_anything(
        &mut self,
        _: &OpenAnything,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_picker(Which::Open, window, cx);
    }
}
