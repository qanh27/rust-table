//! Closing tabs and connections: transactions and pending revisions.

use super::*;

impl WorkspaceWindow {
    pub(super) fn tx_state(&mut self, session: rt_service::SessionId, open: bool) {
        if open {
            self.open_tx.insert(session);
        } else {
            self.open_tx.remove(&session);
        }
    }

    /// The tabs `closing` would close that hold an open transaction.
    pub(super) fn open_in(&self, closing: Closing) -> Vec<(rt_service::SessionId, String, String)> {
        self.ws
            .connections
            .iter()
            .filter(|c| match closing {
                Closing::Connection(id) => c.cfg.id == id,
                _ => true,
            })
            .flat_map(|c| {
                c.tabs.iter().filter_map(move |t| {
                    let s = t.session?;
                    let hit = self.open_tx.contains(&s)
                        && match closing {
                            Closing::Tab(only) => s == only,
                            _ => true,
                        };
                    hit.then(|| (s, t.name.clone(), c.cfg.name.clone()))
                })
            })
            .collect()
    }

    /// Closes what `closing` names, asking first when a transaction is
    /// open in it. False when it asked.
    pub(super) fn request_close(
        &mut self,
        closing: Closing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Tables with pending lines in what closes ask first.
        let keys: Vec<String> = self
            .ws
            .connections
            .iter()
            .filter(|c| match closing {
                Closing::Connection(id) => c.cfg.id == id,
                Closing::Window => true,
                Closing::Tab(_) => false,
            })
            .flat_map(|c| c.tabs.iter().map(|t| tab_key(c, t)))
            .collect();
        if !self.go_on_all(
            keys,
            Box::new(move |w, window, cx| {
                w.request_close(closing, window, cx);
            }),
            None,
            window,
            cx,
        ) {
            return false;
        }
        let tabs = self.open_in(closing);
        if tabs.is_empty() {
            self.close_now(closing, window, cx);
            return true;
        }
        let focus = cx.focus_handle();
        self.open_sheet(
            Sheet::Ending(Ending {
                closing,
                tabs,
                focus,
            }),
            window,
            cx,
        );
        cx.notify();
        false
    }

    pub(super) fn close_now(
        &mut self,
        closing: Closing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match closing {
            Closing::Tab(s) => {
                let closed = self.ws.close_tab_on(s);
                self.close(closed, cx);
            }
            Closing::Connection(id) => {
                if let Some(i) = self.ws.find(id) {
                    // Its SQL tabs' last typing is kept for the next time it
                    // opens: saved now, while they are still open.
                    if self._sql_save.is_some() {
                        self.save_sql(cx);
                    }
                    let closed = self.ws.close_connection(i);
                    self.close(closed, cx);
                }
            }
            Closing::Window => {
                self.flush(cx);
                self.open_tx.clear();
                window.remove_window();
            }
        }
    }

    /// The open-transaction sheet's answer: commit or roll back each tab's
    /// transaction, then close; a failure closes nothing.
    pub(super) fn end_transactions(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(e), Some(b)) = (
            take_sheet(&mut self.sheet, Sheet::into_ending),
            cx.try_global::<Backend>(),
        ) else {
            return;
        };
        let jobs: Vec<_> = e
            .tabs
            .iter()
            .map(|(s, _, _)| {
                let job = b.service.submit(
                    *s,
                    Job::Query {
                        sql: rt_sql::session::end_transaction(commit).to_string(),
                        params: Vec::new(),
                    },
                );
                (*s, b.watch(job))
            })
            .collect();
        self.focus.focus(window, cx);
        let closing = e.closing;
        cx.spawn_in(window, async move |this, cx| {
            let mut failed = None;
            for (s, events) in jobs {
                let result = fetch_with(&events, |ev| {
                    if let EventKind::TxState { open } = ev {
                        let _ = this.update(cx, |this, _| this.tx_state(s, open));
                    }
                })
                .await;
                if let Err(err) = result {
                    failed.get_or_insert((s, err));
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                match failed {
                    None => this.close_now(closing, window, cx),
                    Some((s, err)) => {
                        if let Some(t) = this
                            .ws
                            .connections
                            .iter_mut()
                            .flat_map(|c| c.tabs.iter_mut())
                            .find(|t| t.session == Some(s))
                        {
                            t.activity = Activity::Failed {
                                title: match connect_result::failed(&err) {
                                    connect_result::Note::Failed { title, .. } => title,
                                    connect_result::Note::Ok(t) => t,
                                },
                            };
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The pending lines of table `key`'s grid.
    pub(super) fn lines_in(&self, key: &str, cx: &App) -> usize {
        self.grids_of(key)
            .iter()
            .map(|g| g.read(cx).delegate().lines("").len())
            .sum()
    }

    /// The grids a guard key names: a table tab's page, or each result of
    /// a SQL tab.
    pub(super) fn grids_of(&self, key: &str) -> Vec<Entity<TableState<DataGrid>>> {
        if let Some(tv) = self.tables.get(key) {
            return tv.grid.iter().cloned().collect();
        }
        self.editors
            .get(key)
            .and_then(|t| t.output.as_ref())
            .map(|o| o.grids.iter().map(|g| g.grid.clone()).collect())
            .unwrap_or_default()
    }

    /// The guard key of the tab shown: its table's page, or its SQL tab.
    pub(super) fn shown_key(&self) -> Option<String> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        match t.kind {
            ObjectKind::Sql => Some(sql_key(c.cfg.id, &t.name)),
            _ => self.browsing_key(),
        }
    }

    /// The grid whose revision the window shows, the table its rows are
    /// edited in, and where its rows came from: the table tab's page, or
    /// the SQL tab's shown result once it can be edited.
    pub(super) fn revision_grid(
        &self,
    ) -> Option<(Entity<TableState<DataGrid>>, rt_core::TableRef, Source)> {
        let c = self.ws.current()?;
        let tab = c.current_tab()?;
        if let Some(key) = self.browsing_key() {
            let grid = self.tables.get(&key)?.grid.clone()?;
            return Some((grid, c.table_ref(tab), Source::Page(key)));
        }
        let t = self.current_sql()?;
        let out = t.output.as_ref()?;
        let index = out.shown?;
        let g = out.grids.get(index)?;
        let table = g.table.clone()?;
        Some((
            g.grid.clone(),
            table,
            Source::Result {
                editor: t.editor.clone(),
                run: t.run,
                index,
            },
        ))
    }

    /// Whether to go on with what drops table `key`'s rows; when it has
    /// pending lines, asks first (the guard) and does `then` after Discard.
    pub(super) fn go_on(
        &mut self,
        key: Option<String>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cancel: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.go_on_all(
            key.into_iter().collect(),
            Box::new(then),
            cancel,
            window,
            cx,
        )
    }

    pub(super) fn go_on_all(
        &mut self,
        keys: Vec<String>,
        then: Then,
        cancel: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tables: Vec<String> = keys
            .into_iter()
            .filter(|k| self.lines_in(k, cx) > 0)
            .collect();
        if tables.is_empty() {
            return true;
        }
        let lines = tables.iter().map(|k| self.lines_in(k, cx)).sum();
        let focus = cx.focus_handle();
        self.open_sheet(
            Sheet::Guard(Guard {
                tables,
                lines,
                then: Some(then),
                cancel,
                focus,
                discard: false,
            }),
            window,
            cx,
        );
        cx.notify();
        false
    }

    /// The guard's Discard: the lines go, then what was asked goes on.
    pub(super) fn discard_and_go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut g) = take_sheet(&mut self.sheet, Sheet::into_guard) else {
            return;
        };
        for k in &g.tables {
            for grid in self.grids_of(k) {
                data_grid::discard(&grid, cx);
            }
        }
        self.focus.focus(window, cx);
        if let Some(then) = g.then.take() {
            then(self, window, cx);
        }
        cx.notify();
    }

    pub(super) fn guard_cancelled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut g) = take_sheet(&mut self.sheet, Sheet::into_guard) else {
            return;
        };
        if let Some(cancel) = g.cancel.take() {
            cancel(self, window, cx);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// The pending lines guard's sheet, while it asks (tests): its title.
    pub fn guard_title(&self) -> Option<String> {
        let g = self.sheet.as_ref().and_then(Sheet::guard)?;
        Some(self.guard_heading(g))
    }

    pub(super) fn guard_heading(&self, g: &Guard) -> String {
        let revision = self.revision_number();
        if g.discard {
            return format!("Discard revision {revision}?");
        }
        format!(
            "Revision {revision} has {}",
            crate::model::text::plural(g.lines as u64, "pending line")
        )
    }

    /// The number the pending revision of the connection shown will have.
    pub(super) fn revision_number(&self) -> u32 {
        self.ws
            .current()
            .map_or(1, |c| self.revision_number_of(c.cfg.id))
    }

    /// The number the next revision on `connection` will have.
    pub(super) fn revision_number_of(&self, connection: rt_core::ConnectionId) -> u32 {
        self.issued.get(&connection).copied().unwrap_or(0) + 1
    }

    pub(super) fn guard_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = self.sheet.as_ref().and_then(Sheet::guard)?;
        let names: Vec<String> = g
            .tables
            .iter()
            .filter_map(|k| {
                self.ws.connections.iter().find_map(|c| {
                    c.tabs
                        .iter()
                        .find(|t| tab_key(c, t) == *k)
                        .map(|t| t.name.clone())
                })
            })
            .collect();
        let dialog = ConfirmDialog {
            destructive: true,
            // Only the shown table's lines can be issued from here.
            extra: (!g.discard && g.tables == self.shown_key().into_iter().collect::<Vec<_>>())
                .then(|| {
                    (
                        "Issue revision".into(),
                        Box::new(IssueRevision) as Box<dyn Action>,
                    )
                }),
            ..ConfirmDialog::new(
                self.guard_heading(g).into(),
                names.join(", ").into(),
                div()
                    .child(if g.discard {
                        format!(
                            "Its {} go{}. Nothing is sent to the server.",
                            crate::model::text::plural(g.lines as u64, "pending line"),
                            if g.lines == 1 { "es" } else { "" }
                        )
                    } else {
                        "Going on drops them. Issue the revision first to keep them.".into()
                    })
                    .into_any_element(),
                "Discard".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| this.guard_cancelled(window, cx),
                Some(|this, window, cx| this.discard_and_go_on(window, cx)),
            )
            .child(dialog.render(&g.focus, p))
            .into_any_element(),
        )
    }

    /// The table tab shown's pending revision, when it has lines.
    pub(super) fn pending(&self, cx: &App) -> Option<Pending> {
        let (grid, table, _) = self.revision_grid()?;
        let d = grid.read(cx).delegate();
        let table = table.name;
        let lines = d.lines(&table);
        if lines.is_empty() {
            return None;
        }
        let line_being_edited = d
            .editor()
            .and_then(|(row, col, _)| d.line_number(row, Some(col)));
        let failed = d.failed().map(|f| {
            let numbers = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| f.lines.contains(&l.target))
                .map(|(n, _)| n + 1)
                .collect();
            (numbers, f.note.clone())
        });
        Some(Pending {
            revision: self.revision_number(),
            table,
            key: d.key_names(),
            lines,
            line_being_edited,
            failed,
        })
    }

    /// The failed statement's line numbers and note, as the revision
    /// table shows them (tests).
    pub fn failed_lines(&self, cx: &App) -> Option<(Vec<usize>, String)> {
        self.pending(cx)?.failed
    }

    /// Pending lines on the table tab shown (tests).
    pub fn pending_lines(&self, cx: &App) -> usize {
        self.pending(cx).map_or(0, |p| p.lines.len())
    }

    pub(super) fn show_revision_line(
        &mut self,
        a: &ShowRevisionLine,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((grid, _, _)) = self.revision_grid() else {
            return;
        };
        let target = grid
            .read(cx)
            .delegate()
            .lines("")
            .get(a.line.saturating_sub(1))
            .map(|l| l.target.clone());
        if let Some(t) = target {
            data_grid::select_line(&grid, &t, cx);
        }
    }

    /// The tabs the open-transaction sheet names (tests).
    pub fn ending(&self) -> Option<Vec<String>> {
        self.sheet
            .as_ref()
            .and_then(Sheet::ending)
            .map(|e| e.tabs.iter().map(|(_, t, _)| t.clone()).collect())
    }

    /// Whether the current tab's session has a transaction open.
    pub fn in_transaction(&self) -> bool {
        self.ws
            .current()
            .and_then(|c| c.current_tab().and_then(|t| t.session))
            .is_some_and(|s| self.open_tx.contains(&s))
    }

    pub(super) fn ending_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.sheet.as_ref().and_then(Sheet::ending)?;
        let several = e.tabs.len() > 1;
        let names: Vec<&str> = e.tabs.iter().map(|(_, t, _)| t.as_str()).collect();
        let mut conns: Vec<&str> = e.tabs.iter().map(|(_, _, c)| c.as_str()).collect();
        conns.dedup();
        let dialog = ConfirmDialog {
            extra: Some(("Roll back".into(), Box::new(RollBack))),
            ..ConfirmDialog::new(
                if several {
                "Commit the open transactions?"
            } else {
                "Commit the open transaction?"
            }
            .into(),
                format!("{} · {}", names.join(", "), conns.join(", ")).into(),
                div()
                .child(format!(
                    "A transaction is open in {}. Closing ends it: commit what it changed, or roll it back.",
                    names.join(", ")
                ))
                .into_any_element(),
                "Commit".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| {
                    close_sheet(this, Sheet::into_ending, window, cx);
                },
                Some(|this, window, cx| this.end_transactions(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &RollBack, window, cx| {
                this.end_transactions(false, window, cx)
            }))
            .child(dialog.render(&e.focus, p))
            .into_any_element(),
        )
    }

    pub(super) fn close(&mut self, closed: workspace::Closed, cx: &mut Context<Self>) {
        for s in &closed.sessions {
            self.open_tx.remove(s);
        }
        if let Some(b) = cx.try_global::<Backend>() {
            for s in closed.sessions {
                b.service.close_session(s);
            }
            if let Some(c) = closed.connection {
                // Exports run on sessions of their own: stopped here.
                for job in self.exports.running(c) {
                    b.service.cancel(job);
                }
                b.service.close_connection(c);
            }
        }
        // Rows of tabs no longer open are dropped.
        let open: Vec<String> = self
            .ws
            .connections
            .iter()
            .flat_map(|c| c.tabs.iter().map(|t| c.table_key(t)))
            .collect();
        for (k, tv) in &self.tables {
            if !open.contains(k)
                && let Some(g) = &tv.grid
            {
                self.closed_focus.push(g.read(cx).focus_handle(cx));
            }
        }
        self.tables.retain(|k, _| open.contains(k));
        self.structures.retain(|k, _| open.contains(k));
        // A closed SQL tab's text goes; a closed connection's are kept.
        let sql_open: Vec<String> = self
            .ws
            .connections
            .iter()
            .flat_map(|c| c.tabs.iter().map(|t| sql_key(c.cfg.id, &t.name)))
            .collect();
        for (k, t) in &self.editors {
            if !sql_open.contains(k) {
                self.closed_focus.push(t.editor.read(cx).focus_handle(cx));
            }
        }
        self.editors.retain(|k, _| sql_open.contains(k));
        self.sql_text.retain(|k, _| sql_open.contains(k));
        if self.renaming.is_some() {
            self.renaming = None;
        }
        self.save_sql(cx);
        let ids: Vec<ConnectionId> = self.ws.connections.iter().map(|c| c.cfg.id).collect();
        self.sql_restored.retain(|id| ids.contains(id));
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        // A table tab with pending lines asks first.
        let shown = self.ws.current().and_then(|c| {
            let t = c.current_tab()?;
            Some(tab_key(c, t))
        });
        if shown.is_some()
            && !self.go_on(
                shown,
                |w, window, cx| w.close_tab(&CloseTab, window, cx),
                None,
                window,
                cx,
            )
        {
            return;
        }
        let tab = self
            .ws
            .current()
            .and_then(|c| c.current_tab().map(|t| t.session));
        match (tab, self.ws.current().map(|c| c.cfg.id)) {
            (Some(Some(s)), _) => {
                self.request_close(Closing::Tab(s), window, cx);
            }
            (None, Some(id)) => {
                self.request_close(Closing::Connection(id), window, cx);
            }
            _ => {
                let closed = self.ws.close_current();
                self.close(closed, cx);
            }
        }
    }

    pub(super) fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.ws.step_tab(1);
        self.focus_shown_tab(window, cx);
        cx.notify();
    }

    pub(super) fn previous_tab(
        &mut self,
        _: &PreviousTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ws.step_tab(-1);
        self.focus_shown_tab(window, cx);
        cx.notify();
    }

    pub(super) fn cancel_query(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(Activity::Running { job, .. }) = self.ws.current().map(|c| c.activity())
            && let Some(b) = cx.try_global::<Backend>()
        {
            b.service.cancel(*job);
        }
    }

    pub(super) fn retry(&mut self, _: &RetryConnect, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.ws.active
            && matches!(self.ws.connections[i].state, State::Failed(_))
        {
            self.start(i, window, cx);
            cx.notify();
        }
    }

    /// Trust and connect: records the SSH host's key, then connects again.
    pub(super) fn trust_host(
        &mut self,
        _: &TrustHostAndConnect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(i) = self.ws.active else { return };
        let State::Failed(DbError::Ssh(rt_core::SshError::UnknownHost {
            host, port, key, ..
        })) = &self.ws.connections[i].state
        else {
            return;
        };
        let trusted = match cx.try_global::<Backend>() {
            Some(b) => b.drivers.trust_host(host, *port, key),
            None => return,
        };
        match trusted {
            Ok(()) => self.start(i, window, cx),
            Err(e) => self.ws.connections[i].state = State::Failed(e),
        }
        cx.notify();
    }

    pub(super) fn edit(&mut self, _: &EditConnection, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.ws.current() {
            cx.emit(WorkspaceEvent::Edit(c.cfg.id));
        }
    }
}
