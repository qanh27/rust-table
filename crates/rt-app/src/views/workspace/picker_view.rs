//! The picker: open anything, history and saved queries.

use super::*;

impl WorkspaceWindow {
    pub(super) fn show_history(
        &mut self,
        _: &ShowHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_picker(Which::History, window, cx);
    }

    /// ⌘Y's rows for what is typed: the history's own search.
    pub(super) fn history_items(text: &str, cx: &App) -> Vec<picker::Item> {
        let Some(h) = cx.try_global::<History>() else {
            return Vec::new();
        };
        match h.search(text) {
            Ok(found) => picker::history(&found),
            Err(err) => {
                tracing::warn!("reading the query history failed: {err:#}");
                Vec::new()
            }
        }
    }

    /// The connection's saved queries (none without a history).
    pub(super) fn saved_queries(
        &self,
        id: ConnectionId,
        cx: &App,
    ) -> Vec<crate::storage::history::SavedQuery> {
        let Some(h) = cx.try_global::<History>() else {
            return Vec::new();
        };
        h.saved_queries(id).unwrap_or_else(|err| {
            tracing::warn!("reading saved queries failed: {err:#}");
            Vec::new()
        })
    }

    /// ⌘⇧S: the current SQL tab's text kept as the saved query of its name.
    pub(super) fn save_query(&mut self, _: &SaveQuery, _: &mut Window, cx: &mut Context<Self>) {
        let Some((id, name)) = self.sql_tab_name() else {
            return;
        };
        let Some(text) = self
            .current_editor()
            .map(|e| e.read(cx).value().to_string())
        else {
            return;
        };
        if let Some(h) = cx.try_global::<History>()
            && let Err(err) = h.save_query(id, &name, &text)
        {
            tracing::warn!("saving the query failed: {err:#}");
        }
        cx.notify();
    }

    pub(super) fn delete_saved_query(
        &mut self,
        _: &DeleteSavedQuery,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, name)) = self.sql_tab_name() else {
            return;
        };
        if let Some(h) = cx.try_global::<History>()
            && let Err(err) = h.delete_query(id, &name)
        {
            tracing::warn!("deleting the saved query failed: {err:#}");
        }
        cx.notify();
    }

    pub(super) fn rename_sql_tab(
        &mut self,
        _: &RenameSqlTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_rename(window, cx);
    }

    /// The current tab's connection and name, if it is a SQL tab.
    pub(super) fn sql_tab_name(&self) -> Option<(ConnectionId, String)> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        (t.kind == ObjectKind::Sql).then(|| (c.cfg.id, t.name.clone()))
    }

    /// Whether the current SQL tab is a saved query (tests).
    pub fn is_saved_query(&self, cx: &App) -> bool {
        let Some((id, name)) = self.sql_tab_name() else {
            return false;
        };
        cx.try_global::<History>()
            .is_some_and(|h| h.is_saved(id, &name).unwrap_or(false))
    }

    pub(super) fn picker_items(&self, which: Which, cx: &App) -> Vec<picker::Item> {
        if which == Which::History {
            return Self::history_items("", cx);
        }
        let Some(c) = self.ws.current() else {
            return Vec::new();
        };
        let catalog = &c.catalog;
        match which {
            Which::Switch => picker::switcher(
                &catalog.databases,
                catalog.database.as_deref(),
                catalog.objects(),
                catalog.schema.as_deref(),
            ),
            Which::Open => {
                let mut items = picker::palette(catalog.objects());
                items.extend(picker::saved(&self.saved_queries(c.cfg.id, cx)));
                items
            }
            Which::History => Vec::new(),
        }
    }

    /// ⌘K or ⌘P: only on a connected connection. ⌘K reads the databases
    /// again and fills them in when they arrive.
    pub fn open_picker_named(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_picker(if open { Which::Open } else { Which::Switch }, window, cx);
    }

    /// ⌘Y (tests and snapshots; the action does the same).
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_picker(Which::History, window, cx);
    }

    pub(super) fn open_picker(
        &mut self,
        which: Which,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.ws.current() else { return };
        let State::Connected { handle, .. } = c.state else {
            return;
        };
        let (id, system) = (c.cfg.id, c.cfg.engine.info().system_databases);
        let placeholder = match which {
            Which::Switch => "Switch database or schema",
            Which::Open => "Open table, view or function",
            Which::History => "Search history: statement or connection",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let _events = cx.subscribe_in(
            &input,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    let found = this
                        .sheet
                        .as_ref()
                        .and_then(Sheet::picker)
                        .filter(|p| p.which == Which::History)
                        .map(|_| Self::history_items(&text, cx));
                    if let Some(p) = this.sheet.as_mut().and_then(Sheet::picker_mut) {
                        p.model.set_filter(&text);
                        if let Some(items) = found {
                            p.model.set_items(items);
                        }
                        p.list.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.choose(window, cx),
                _ => {}
            },
        );
        let back = window.focused(cx);
        let opened = self.open_sheet(
            Sheet::Picker(PickerView {
                which,
                model: if which == Which::History {
                    Picker::matched(self.picker_items(which, cx))
                } else {
                    Picker::new(self.picker_items(which, cx))
                },
                input,
                list: UniformListScrollHandle::new(),
                back,
                _events,
            }),
            window,
            cx,
        );
        if !opened {
            return;
        }
        if which == Which::Switch && cx.try_global::<Backend>().is_some() {
            let events = cx
                .global::<Backend>()
                .load(handle, CatalogRequest::Databases);
            cx.spawn(async move |this, cx| {
                let Ok(CatalogData::Databases(all)) = catalog(&events).await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let Some(i) = this.ws.find(id) else { return };
                    this.ws.connections[i].catalog.databases = all
                        .into_iter()
                        .filter(|d| !system.contains(&d.as_str()))
                        .collect();
                    let items = this.picker_items(Which::Switch, cx);
                    if let Some(p) = this.sheet.as_mut().and_then(Sheet::picker_mut)
                        && p.which == Which::Switch
                    {
                        p.model.set_items(items);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = take_sheet(&mut self.sheet, Sheet::into_picker) {
            match p.back {
                Some(f) => f.focus(window, cx),
                None => self.focus.focus(window, cx),
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_picker(
        &mut self,
        _: &Cancel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_picker(window, cx);
    }

    pub(super) fn picker_step(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(p) = self.sheet.as_mut().and_then(Sheet::picker_mut) {
            p.model.step(by);
            p.list
                .scroll_to_item(p.model.selected, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Types into the open picker's field (tests and snapshots; typing
    /// does the same).
    pub fn picker_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let found = self
            .sheet
            .as_ref()
            .and_then(Sheet::picker)
            .filter(|p| p.which == Which::History)
            .map(|_| Self::history_items(text, cx));
        if let Some(p) = self.sheet.as_mut().and_then(Sheet::picker_mut) {
            p.input
                .update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
            p.model.set_filter(text);
            if let Some(items) = found {
                p.model.set_items(items);
            }
        }
        cx.notify();
    }

    /// ⌘K to another database. Its table tabs close (they browse the
    /// database they were opened in), pending lines asking first, as closing
    /// does; an open transaction stops it (it would end unasked). SQL tabs
    /// stay. Where that means connecting again (Postgres), their results
    /// are dropped: edits to them would go to the new database.
    pub(super) fn switch_to(
        &mut self,
        id: ConnectionId,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(i) = self.ws.find(id) else { return };
        let c = &self.ws.connections[i];
        let keys = c.tabs.iter().map(|t| tab_key(c, t)).collect();
        let again = database.clone();
        if !self.go_on_all(
            keys,
            Box::new(move |w, window, cx| w.switch_to(id, again, window, cx)),
            None,
            window,
            cx,
        ) {
            return;
        }
        let c = &self.ws.connections[i];
        let reconnect = c.cfg.engine.info().one_database_per_connection;
        let open_tx = c.tabs.iter().find(|t| {
            (reconnect || t.kind != ObjectKind::Sql)
                && t.session.is_some_and(|s| self.open_tx.contains(&s))
        });
        if let Some(tab) = open_tx.map(|t| t.name.clone()) {
            let failure = Failure::new(
                format!("Couldn't switch to {database}"),
                c.cfg.name.clone(),
                DbError::other(format!(
                    "a transaction is open in {tab}: commit or roll it back first"
                )),
                cx,
            );
            self.raise_failure(failure, window, cx);
            cx.notify();
            return;
        }
        if reconnect {
            for t in &c.tabs {
                if let Some(e) = self.editors.get_mut(&sql_key(id, &t.name)) {
                    e.output = None;
                    e.failure = None;
                }
            }
        }
        let closed = self.ws.retarget(i, &database, reconnect);
        self.close(closed, cx);
        if reconnect {
            self.start(i, window, cx);
        } else {
            // The SQL tabs keep their sessions: each moves to the new
            // database before its next statement.
            if let Some(b) = cx.try_global::<Backend>() {
                for s in self.ws.connections[i].tabs.iter().filter_map(|t| t.session) {
                    b.service.submit(s, Job::UseDatabase(database.clone()));
                }
            }
            self.load_catalog(id, cx);
        }
    }

    /// A profile saved in the connections window. An open connection that
    /// used it connects again with it, so its sessions (and the safety gate)
    /// take the change: its table tabs close, pending lines asking first,
    /// and an open transaction stops it. A failed one just takes it for its
    /// next try.
    pub fn profile_saved(
        &mut self,
        cfg: ConnectionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(i) = self.ws.find(cfg.id) else {
            return;
        };
        let c = &self.ws.connections[i];
        if c.cfg == cfg {
            return;
        }
        if matches!(c.state, State::Failed(_)) {
            self.ws.connections[i].cfg = cfg;
            cx.notify();
            return;
        }
        let keys = c.tabs.iter().map(|t| tab_key(c, t)).collect();
        let again = cfg.clone();
        if !self.go_on_all(
            keys,
            Box::new(move |w, window, cx| w.profile_saved(again, window, cx)),
            None,
            window,
            cx,
        ) {
            return;
        }
        let c = &self.ws.connections[i];
        let open_tx = c
            .tabs
            .iter()
            .find(|t| t.session.is_some_and(|s| self.open_tx.contains(&s)));
        if let Some(tab) = open_tx.map(|t| t.name.clone()) {
            let failure = Failure::new(
                format!("{} wasn't connected again", c.cfg.name),
                c.cfg.name.clone(),
                DbError::other(format!(
                    "a transaction is open in {tab}: the saved changes apply when the \
                     connection is opened again"
                )),
                cx,
            );
            self.raise_failure(failure, window, cx);
            cx.notify();
            return;
        }
        let id = cfg.id;
        for t in &c.tabs {
            if let Some(e) = self.editors.get_mut(&sql_key(id, &t.name)) {
                e.output = None;
                e.failure = None;
            }
        }
        let closed = self.ws.reconfigure(i, cfg);
        self.close(closed, cx);
        self.start(i, window, cx);
        cx.notify();
    }

    /// The open picker's rows, as shown (tests).
    pub fn picker_rows(&self) -> Option<Vec<String>> {
        let p = self.sheet.as_ref().and_then(Sheet::picker)?;
        Some(
            p.model
                .rows
                .iter()
                .map(|&i| p.model.items[i].label.clone())
                .collect(),
        )
    }

    /// ↵ in the picker: does what the selected row says, then closes it.
    pub fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pick) = self
            .sheet
            .as_ref()
            .and_then(Sheet::picker)
            .and_then(|p| p.model.chosen())
            .map(|i| i.pick.clone())
        else {
            return;
        };
        self.close_picker(window, cx);
        let Some(i) = self.ws.active else { return };
        let id = self.ws.connections[i].cfg.id;
        let shown = |this: &Self| {
            let c = this.ws.current()?;
            let t = c.current_tab()?;
            Some((t.kind, t.name.clone()))
        };
        let before = shown(self);
        match pick {
            Pick::Schema(schema) => {
                let c = &mut self.ws.connections[i].catalog;
                c.schema = Some(schema);
                c.selected = None;
                c.refilter();
                self.list.scroll_to_item(0, ScrollStrategy::Top);
            }
            Pick::Database(database) => {
                let conn = &mut self.ws.connections[i];
                if conn.catalog.database.as_deref() == Some(database.as_str()) {
                    return;
                }
                self.switch_to(id, database, window, cx);
                self.filter.update(cx, |f, cx| f.set_value("", window, cx));
            }
            Pick::Statement(sql) => {
                self.open_sql_tab(None, &sql, window, cx);
            }
            Pick::Saved(name) => {
                let open = self.ws.connections[i]
                    .tabs
                    .iter()
                    .position(|t| t.is(ObjectKind::Sql, None, &name));
                match open {
                    Some(t) => {
                        self.ws.connections[i].active_tab = Some(t);
                        self.ensure_editor(window, cx);
                    }
                    None => {
                        let sql = self
                            .saved_queries(id, cx)
                            .into_iter()
                            .find(|q| q.name == name)
                            .map(|q| q.sql)
                            .unwrap_or_default();
                        self.open_sql_tab(Some(&name), &sql, window, cx);
                    }
                }
            }
            Pick::Object(o) => {
                let c = &mut self.ws.connections[i].catalog;
                let schema = c.objects().get(o).and_then(|x| x.schema.clone());
                if schema.is_some() && schema != c.schema {
                    c.schema = schema;
                    c.refilter();
                }
                c.selected = Some(o);
                if let Some(row) = c.rows.iter().position(|r| *r == Row::Object(o)) {
                    self.list.scroll_to_item(row, ScrollStrategy::Center);
                }
                self.open_selected(false, false, cx);
            }
        }
        // Another tab shown: the focus put back above was the old tab's;
        // a hidden editor would take the keys from the window.
        if shown(self) != before {
            self.focus_shown_tab(window, cx);
        }
        cx.notify();
    }

    /// The picker over the window.
    pub(super) fn picker_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.sheet.as_ref().and_then(Sheet::picker)?;
        let rows = view.model.rows.len();
        let list: AnyElement =
            if rows == 0 && view.which == Which::History && view.model.filter.trim().is_empty() {
                div()
                    .px(px(metrics::SPACE[4]))
                    .py(px(metrics::SPACE[2]))
                    .text_color(color(p.muted))
                    .child("No statements run yet")
                    .into_any_element()
            } else if rows == 0 {
                div()
                    .px(px(metrics::SPACE[4]))
                    .py(px(metrics::SPACE[2]))
                    .text_color(color(p.muted))
                    .child(format!("Nothing matches “{}”", view.model.filter.trim()))
                    .into_any_element()
            } else {
                uniform_list(
                    "picker-rows",
                    rows,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let p = Theme::get(cx).palette();
                        range.map(|r| this.picker_row(r, p, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&view.list)
                .h(px(metrics::ROW * rows.min(12) as f32))
                .into_any_element()
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(metrics::PICKER_TOP))
                .child(
                    div()
                        .id("picker")
                        .key_context(PICKER)
                        .on_action(cx.listener(Self::cancel_picker))
                        .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                            this.picker_step(1, cx);
                            cx.stop_propagation();
                        }))
                        .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                            this.picker_step(-1, cx);
                            cx.stop_propagation();
                        }))
                        .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                            this.close_picker(window, cx);
                        }))
                        .occlude()
                        .w(px(metrics::PICKER))
                        .flex()
                        .flex_col()
                        .bg(color(p.panel))
                        .border_1()
                        .border_color(color(p.line))
                        .rounded(radius())
                        .shadow(shadow(elevation::POPOVER))
                        .child(
                            div()
                                .px(px(metrics::SPACE[3]))
                                .py(px(metrics::SPACE[1]))
                                .border_b_1()
                                .border_color(color(p.rule))
                                .child(Input::new(&view.input).appearance(false)),
                        )
                        .child(list)
                        .child(
                            div()
                                .px(px(metrics::SPACE[4]))
                                .py(px(metrics::SPACE[1]))
                                .bg(color(p.ground))
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_size(px(type_scale::META))
                                .text_color(color(p.faint))
                                .child("↑↓ move  ↵ open  esc close"),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn picker_row(&self, r: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .id(("picker-row", r))
            .w_full()
            .h(px(metrics::ROW))
            .flex()
            .items_center();
        let Some(view) = self.sheet.as_ref().and_then(Sheet::picker) else {
            return row.into_any_element();
        };
        let Some(item) = view
            .model
            .rows
            .get(r)
            .and_then(|&i| view.model.items.get(i))
        else {
            return row.into_any_element();
        };
        let on = view.model.selected == r;
        let statement = matches!(item.pick, Pick::Statement(_));
        let icon = match &item.pick {
            _ if item.current => IconName::Check,
            Pick::Statement(_) | Pick::Saved(_) => IconName::FileCode,
            Pick::Database(_) | Pick::Schema(_) => IconName::Database,
            Pick::Object(o) => match self.ws.current().and_then(|c| c.catalog.objects().get(*o)) {
                Some(x) => match x.kind {
                    rt_core::ObjectKind::View | rt_core::ObjectKind::MaterializedView => {
                        IconName::Eye
                    }
                    rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure => {
                        IconName::SquareFunction
                    }
                    _ => IconName::Table2,
                },
                None => IconName::Table2,
            },
        };
        row.px(px(metrics::SPACE[4]))
            .gap(px(metrics::SPACE[2]))
            .cursor_pointer()
            .when(on, |d| d.bg(color(p.sel)).font(fonts::ui(FontWeight::BOLD)))
            .hover(|s| s.bg(color(p.sel)))
            .child(
                Icon::new(icon)
                    .size_3p5()
                    .text_color(color(if item.current { p.line } else { p.muted })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(statement, |d| {
                        d.font(fonts::mono(if on {
                            FontWeight::BOLD
                        } else {
                            FontWeight::NORMAL
                        }))
                    })
                    .child(item.label.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font(fonts::ui(FontWeight::NORMAL))
                    .text_color(color(p.faint))
                    .child(item.detail.clone()),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(p) = this.sheet.as_mut().and_then(Sheet::picker_mut) {
                    p.model.selected = r;
                }
                this.choose(window, cx);
            }))
            .into_any_element()
    }

    /// Shows the newly current connection's filter in the field.
    pub(super) fn switched(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .ws
            .current()
            .map(|c| c.catalog.filter.clone())
            .unwrap_or_default();
        self.filter
            .update(cx, |f, cx| f.set_value(text, window, cx));
        cx.notify();
    }
}
