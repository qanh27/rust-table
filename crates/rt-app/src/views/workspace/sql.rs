//! SQL tabs: editors, running statements, renaming.

use super::*;

/// What a run of the editor's statements does with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Run,
    /// ⌘⌥E: their plans, nothing run.
    Explain,
    /// ⌘⌥⇧E: their plans with each step timed: a read runs.
    Analyze,
}

impl WorkspaceWindow {
    /// ⌘E: "SQL Query N" (on a document connection "Query N", its
    /// statements the shell's), the lowest N the connection's tabs don't
    /// use.
    pub(super) fn new_sql_tab(
        &mut self,
        _: &NewSqlTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sql_tab(None, "", window, cx);
    }

    /// A new SQL tab holding `text`, its editor focused: named `name`, or
    /// "SQL Query N" with the lowest N no tab and no saved query has.
    /// `text` in a new SQL tab of connection `id`, brought forward; false
    /// when it isn't open here.
    pub fn open_sql_on(
        &mut self,
        id: rt_core::ConnectionId,
        name: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ws.find(id).is_none() {
            return false;
        }
        self.show_connection(id, cx);
        self.open_sql_tab(Some(name), text, window, cx);
        true
    }

    /// The connected connections as schema diff sides.
    pub fn diff_sides(&self) -> Vec<crate::model::schema_diff::Side> {
        self.ws
            .connections
            .iter()
            .filter(|c| c.is_connected())
            .filter_map(|c| {
                let info = c.cfg.engine.info();
                Some(crate::model::schema_diff::Side::Connection {
                    id: c.cfg.id,
                    name: c.cfg.name.clone(),
                    database: c.listed_database()?,
                    schema: info.schemas_in_database.then(|| {
                        c.catalog
                            .schema
                            .clone()
                            .or_else(|| info.default_schema.map(str::to_string))
                            .unwrap_or_default()
                    }),
                })
            })
            .collect()
    }

    /// Connection `id`'s handle, while it is connected.
    pub fn connected_handle(
        &self,
        id: rt_core::ConnectionId,
    ) -> Option<rt_service::ConnectionHandle> {
        let c = &self.ws.connections[self.ws.find(id)?];
        c.is_connected().then(|| c.handle()).flatten()
    }

    /// File › Schema Diff… from the main window: the current connection is
    /// the source.
    pub(super) fn schema_diff(
        &mut self,
        _: &OpenSchemaDiff,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.ws.current().map(|c| c.cfg.id);
        let side = self
            .diff_sides()
            .into_iter()
            .find(|s| matches!(s, crate::model::schema_diff::Side::Connection { id, .. } if Some(*id) == current));
        crate::views::show_schema_diff(side, cx);
    }

    /// Window › Audit Log for This Connection.
    pub(super) fn audit_log_for_connection(
        &mut self,
        _: &AuditLogForConnection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = self.ws.current().map(|c| (c.cfg.id, c.cfg.name.clone()));
        crate::views::show_audit(connection, cx);
    }

    pub(super) fn open_sql_tab(
        &mut self,
        name: Option<&str>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.ws.current() else { return };
        let saved: Vec<String> = self
            .saved_queries(c.cfg.id, cx)
            .into_iter()
            .map(|q| q.name)
            .collect();
        if !c.is_connected() {
            return;
        }
        let stem = if c.runs_sql() { "SQL Query" } else { "Query" };
        let name = match name {
            Some(n) => n.to_string(),
            None => (1..)
                .map(|n| format!("{stem} {n}"))
                .find(|name| !c.tabs.iter().any(|t| &t.name == name) && !saved.contains(name))
                .unwrap_or_default(),
        };
        self.ws
            .open_new_tab(ObjectTab::new(ObjectKind::Sql, None, name));
        self.ensure_editor(window, cx);
        if let Some(e) = self.current_editor() {
            e.update(cx, |e, cx| {
                if !text.is_empty() {
                    e.set_value(text.to_string(), window, cx);
                }
                e.focus(window, cx);
            });
        }
        self.save_sql(cx);
        cx.notify();
    }

    pub(super) fn run_statement(
        &mut self,
        _: &RunStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_editor(false, Mode::Run, window, cx);
    }

    pub(super) fn run_all(&mut self, _: &RunAll, window: &mut Window, cx: &mut Context<Self>) {
        self.run_editor(true, Mode::Run, window, cx);
    }

    pub(super) fn explain_statement(
        &mut self,
        _: &ExplainStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_editor(false, Mode::Explain, window, cx);
    }

    /// ⌘⌥F: the tab's text,
    /// or the selection's statements, through `rt_sql::format`; undoable.
    pub(super) fn format_sql(
        &mut self,
        _: &FormatSql,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.current_editor() else {
            return;
        };
        let Some(c) = self.ws.current() else { return };
        let Some(d) = c.dialect() else {
            return;
        };
        let (text, selected) = {
            let e = editor.read(cx);
            (e.value().to_string(), e.selected_range())
        };
        let formatted = match text.get(selected.clone()).filter(|s| !s.is_empty()) {
            Some(part) => format!(
                "{}{}{}",
                &text[..selected.start],
                rt_sql::format::format(&d, part),
                &text[selected.end..]
            ),
            None => rt_sql::format::format(&d, &text),
        };
        if formatted != text {
            editor.update(cx, |e, cx| e.replace_all(formatted, window, cx));
        }
    }

    /// The statements ⌘↩ (`all`: ⌘⇧↩) runs, split by the connection's
    /// dialect, then runs them in turn; ⌘⌥E and ⌘⌥⇧E their plans.
    pub(super) fn run_editor(
        &mut self,
        all: bool,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.current_editor() else {
            return;
        };
        // A run closes the completion list, as Esc does: it stayed over the
        // editor, and the next ↵ took its name.
        editor.update(cx, |e, cx| e.dismiss_completion_overlay(cx));
        // Results with pending lines ask first.
        if !self.go_on(
            self.shown_key(),
            move |w, window, cx| w.run_editor(all, mode, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        let Some(c) = self.ws.current().filter(|c| c.is_connected()) else {
            return;
        };
        let Some(d) = c.dialect() else {
            self.run_documents(editor, all, mode, window, cx);
            return;
        };
        let (text, selected) = {
            let e = editor.read(cx);
            (e.value().to_string(), e.selected_range())
        };
        let spans: Vec<std::ops::Range<usize>> = if all {
            rt_sql::split::split(&d, &text)
                .into_iter()
                .map(|s| s.sql)
                .collect()
        } else if !selected.is_empty() {
            let at = selected.start;
            rt_sql::split::split(&d, &text[selected])
                .into_iter()
                .map(|s| s.sql.start + at..s.sql.end + at)
                .collect()
        } else {
            rt_sql::split::statement_at(&d, &text, selected.start)
                .map(|s| s.sql)
                .into_iter()
                .collect()
        };
        // ⌘⌥E: each behind the dialect's EXPLAIN; ⌘⌥⇧E behind its EXPLAIN
        // ANALYZE where it is a read, else explained without running.
        let statements = spans
            .into_iter()
            .map(|r| {
                let sql = &text[r.clone()];
                let explain = || rt_sql::classify::explain_statement(&d, sql);
                let sql = match mode {
                    Mode::Run => sql.to_string(),
                    Mode::Explain => explain(),
                    Mode::Analyze => {
                        rt_sql::classify::analyze_statement(&d, sql).unwrap_or_else(explain)
                    }
                };
                (r, sql)
            })
            .collect::<VecDeque<_>>();
        self.start_run(editor, statements, mode != Mode::Run, window, cx);
    }

    /// `run_editor` on a document connection: statements split as the
    /// shell's (`rt_service::shell::split`); ⌘⌥E and ⌘⌥⇧E end each with
    /// `.explain()` (its plan) or `.explain("executionStats")` (the query
    /// runs; a write's changes aren't made). The plan shows as the reply.
    fn run_documents(
        &mut self,
        editor: Entity<EditorState>,
        all: bool,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use rt_service::shell;
        let (text, selected) = {
            let e = editor.read(cx);
            (e.value().to_string(), e.selected_range())
        };
        let spans: Vec<std::ops::Range<usize>> = if all {
            shell::split(&text)
        } else if !selected.is_empty() {
            let at = selected.start;
            shell::split(&text[selected])
                .into_iter()
                .map(|s| s.start + at..s.end + at)
                .collect()
        } else {
            shell::statement_at(&text, selected.start)
                .into_iter()
                .collect()
        };
        let statements = spans
            .into_iter()
            .map(|r| {
                let statement = text[r.clone()].to_string();
                let statement = match mode {
                    Mode::Run => statement,
                    Mode::Explain => format!("{statement}.explain()"),
                    Mode::Analyze => format!("{statement}.explain(\"executionStats\")"),
                };
                (r, statement)
            })
            .collect::<VecDeque<_>>();
        self.start_run(editor, statements, false, window, cx);
    }

    /// A new run of `editor`'s tab: `statements` in turn, their results
    /// plans where `plan`. Nothing starts while another statement runs; a
    /// run paused at the row cap is dropped for it.
    pub(super) fn start_run(
        &mut self,
        editor: Entity<EditorState>,
        statements: VecDeque<(std::ops::Range<usize>, String)>,
        plan: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing to run: nothing changes.
        if statements.is_empty() {
            return;
        }
        let Some(c) = self.ws.current() else { return };
        let State::Connected { server, .. } = &c.state else {
            return;
        };
        let dropped = match *c.activity() {
            Activity::Running {
                job,
                phase: Phase::Paused { .. },
                ..
            } => Some(job),
            Activity::Running { .. } => return,
            _ => None,
        };
        // `None`: a document connection's statements.
        let d = rt_sql::dialect::Dialect::for_server(server);
        if let (Some(job), Some(b)) = (dropped, cx.try_global::<Backend>()) {
            b.service.cancel(job);
        }
        self.set_failure(&editor, None, cx);
        self.next_run += 1;
        let run = self.next_run;
        if let Some(t) = self.editors.values_mut().find(|t| t.editor == editor) {
            t.output = Some(RunOutput {
                plan,
                ..RunOutput::default()
            });
            t.run = run;
        }
        self.run_next(editor, run, d, statements, window, cx);
    }

    /// Runs the first of `rest` with its text highlighted, then the others
    /// unless it failed or was cancelled, or the tab is no longer shown.
    pub(super) fn run_next(
        &mut self,
        editor: Entity<EditorState>,
        run: u64,
        d: Option<rt_sql::dialect::Dialect>,
        mut rest: std::collections::VecDeque<(std::ops::Range<usize>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_editor().as_ref() != Some(&editor) {
            return;
        }
        let Some((range, sql)) = rest.pop_front() else {
            return;
        };
        self.mark_running(&editor, Some(range.clone()), cx);
        if let Some(out) = self.output_of(&editor, run) {
            out.statement = Some((range.clone(), sql.clone()));
        }
        let kind = match &d {
            Some(d) => rt_sql::classify::classify(d, &sql),
            // Unparsed, it fails before anything is sent; counted as a
            // write meanwhile, as an unknown statement is.
            None => {
                let database = self
                    .ws
                    .current()
                    .and_then(|c| c.catalog.database.clone())
                    .unwrap_or_default();
                rt_service::shell::parse(&sql, &database)
                    .map_or(rt_sql::classify::StatementKind::Unknown, |c| c.kind)
            }
        };
        let read = kind.is_read();
        let to = editor.clone();
        let text = sql.clone();
        let stream: Stream = Box::new(move |this, e, window, cx| {
            // Paused at the row cap: its result can be edited meanwhile.
            if read && matches!(e, EventKind::Paused { .. }) {
                this.paused_result(&to, run, &text, cx);
            }
            this.streamed(&to, run, e, window, cx)
        });
        self.query_with(
            rt_sql::Sql::new(sql.clone(), Vec::new()),
            Some((crate::storage::settings::current(cx).row_cap, stream)),
            window,
            cx,
            move |this, result, took, window, cx| {
                this.save_history(cx);
                // A run dropped for a newer one: nothing of it shows.
                if this.output_of(&editor, run).is_none() {
                    return;
                }
                this.mark_running(&editor, None, cx);
                this.record(&editor, run, kind, &sql, &result, took, cx);
                match result {
                    Ok(_) => this.run_next(editor, run, d, rest, window, cx),
                    Err(DbError::Cancelled) => {}
                    Err(e) => {
                        let position = e.position();
                        let text = editor.read(cx).value().to_string();
                        let at = position
                            .zip(d.as_ref())
                            .and_then(|(p, d)| rt_sql::tokens::error_token(d, &sql, p))
                            // The statement ends `sql`; ⌘⌥E put EXPLAIN before it.
                            .and_then(|t| {
                                let shift = sql.len().saturating_sub(range.len());
                                (t.start >= shift).then(|| {
                                    t.start - shift + range.start..t.end - shift + range.start
                                })
                            })
                            .and_then(|t| {
                                let before = text.get(..t.start)?;
                                let line = before.matches('\n').count() + 1;
                                let column =
                                    before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                                Some((t, line, column))
                            });
                        let (class, message, code) = connect_result::statement_failed(&e);
                        let failure = StatementFailure {
                            class: class.into(),
                            message: message.into(),
                            code: code.map(Into::into),
                            at,
                        };
                        this.set_failure(&editor, Some(failure), cx);
                    }
                }
            },
        );
        // Its log entry becomes a history row when it finishes.
        if let Some(c) = self.ws.current()
            && let Activity::Running { job, .. } = *c.activity()
        {
            self.history_jobs
                .insert(job, (c.cfg.id, c.cfg.name.clone(), kind));
        }
    }

    /// Writes the history rows of editor statements that have finished, from
    /// the service's log (its entries for those jobs; internal ones left
    /// out), then forgets those jobs.
    pub(super) fn save_history(&mut self, cx: &mut Context<Self>) {
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let entries = b.service.log_since(self.history_seq);
        let Some(last) = entries.last() else { return };
        self.history_seq = last.seq;
        let history = cx.try_global::<History>();
        for e in entries.iter().filter(|e| !e.internal) {
            let Some((connection, connection_name, kind)) = self.history_jobs.remove(&e.job) else {
                continue;
            };
            let Some(h) = history else { continue };
            let entry = crate::storage::history::Entry {
                connection,
                connection_name,
                sql: e.sql.clone(),
                started: e.started,
                duration: e.duration,
                rows: history_rows(kind, e.rows, e.affected),
                outcome: match &e.error {
                    None => crate::storage::history::Outcome::Ran,
                    Some(DbError::Cancelled) => crate::storage::history::Outcome::Cancelled,
                    Some(_) => crate::storage::history::Outcome::Failed,
                },
            };
            if let Err(err) = h.add(&entry) {
                tracing::warn!("saving to the query history failed: {err:#}");
            }
        }
    }

    /// Shows (or with `None`, clears) the running statement's background.
    pub(super) fn mark_running(
        &mut self,
        editor: &Entity<EditorState>,
        range: Option<std::ops::Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let sel = Theme::get(cx).palette().sel;
        let Some(t) = self.editors.values_mut().find(|t| &t.editor == editor) else {
            return;
        };
        match &range {
            Some(r) => t.running.set(
                vec![
                    RangeDecoration::new(r.clone())
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(color(sel).into()),
                ],
                cx,
            ),
            None => t.running.clear(cx),
        }
        t.running_range = range;
    }

    /// The output of `editor`'s run `run`, if it is still its current one.
    /// The open tab whose guard key is `key`, and its connection: where an
    /// answer that comes later belongs, whatever tab is in front by then.
    pub(super) fn tab_of(&self, key: &str) -> Option<(&workspace::OpenConnection, &ObjectTab)> {
        self.ws
            .connections
            .iter()
            .find_map(|c| Some((c, c.tabs.iter().find(|t| tab_key(c, t) == key)?)))
    }

    /// The SQL tab `editor` belongs to.
    pub(super) fn editor_tab(
        &self,
        editor: &Entity<EditorState>,
    ) -> Option<(&workspace::OpenConnection, &ObjectTab)> {
        let key = self
            .editors
            .iter()
            .find_map(|(k, t)| (&t.editor == editor).then_some(k))?;
        self.tab_of(key)
    }

    /// The session of the SQL tab `editor` belongs to.
    pub(super) fn editor_session(
        &self,
        editor: &Entity<EditorState>,
    ) -> Option<rt_service::SessionId> {
        self.editor_tab(editor)?.1.session
    }

    /// The current tab's editor, if it is a SQL tab.
    pub(super) fn current_editor(&self) -> Option<Entity<EditorState>> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        (t.kind == ObjectKind::Sql)
            .then(|| self.editors.get(&sql_key(c.cfg.id, &t.name)))
            .flatten()
            .map(|e| e.editor.clone())
    }

    /// The current SQL tab's editor, made on first show with its saved text.
    /// A tab just shown (a click on it, Ctrl-Tab): a SQL tab's editor takes
    /// the caret, as a new one's does; any other tab leaves the keys to the
    /// window, where the grid's actions are.
    pub(super) fn focus_shown_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_editor(window, cx);
        match self.current_editor() {
            Some(e) => e.update(cx, |e, cx| e.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }

    pub(super) fn ensure_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let Some(t) = c.current_tab() else {
            return;
        };
        let key = sql_key(c.cfg.id, &t.name);
        if t.kind != ObjectKind::Sql || self.editors.contains_key(&key) {
            return;
        }
        let text = self.sql_text.remove(&key).unwrap_or_default();
        let provider = Rc::new(crate::model::completion::SqlCompletions {
            view: cx.weak_entity(),
            connection: c.cfg.id,
        });
        let editor = sql_editor::state(&text, Some(provider), window, cx);
        let _events = cx.subscribe(&editor, |this, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this._sql_save = Some(cx.spawn(async |this, cx| {
                    cx.background_executor().timer(SQL_SAVE_DELAY).await;
                    let _ = this.update(cx, |this, cx| this.save_sql(cx));
                }));
            }
        });
        let (running, error_mark) = editor.update(cx, |e, cx| {
            (
                e.create_range_decorations_collection(Vec::new(), cx),
                e.create_decorations_collection(Vec::new(), cx),
            )
        });
        self.editors.insert(
            key,
            SqlTab {
                editor,
                running,
                running_range: None,
                failure: None,
                error_mark,
                output: None,
                run: 0,
                _events,
            },
        );
    }

    /// A double-click on the current SQL tab's name: edit it.
    pub fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let Some(i) = c.active_tab else { return };
        if c.tabs[i].kind != ObjectKind::Sql {
            return;
        }
        let name = c.tabs[i].name.clone();
        let connection = c.cfg.id;
        let field = cx.new(|cx| InputState::new(window, cx).default_value(name));
        field.update(cx, |f, cx| {
            f.focus(window, cx);
            f.select_all(window, cx);
        });
        let _events =
            cx.subscribe_in(
                &field,
                window,
                |this, field, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur)
                        && this.renaming.is_some()
                    {
                        let name = field.read(cx).value().to_string();
                        let Some(r) = this.renaming.take() else {
                            return;
                        };
                        // Still on the tab it started on.
                        if this.ws.current().is_some_and(|c| {
                            c.cfg.id == r.connection && c.active_tab == Some(r.tab)
                        }) {
                            this.rename_tab(&name, cx);
                        }
                        this.focus.focus(window, cx);
                        cx.notify();
                    }
                },
            );
        self.renaming = Some(Renaming {
            connection,
            tab: i,
            field,
            _events,
        });
        cx.notify();
    }

    /// Renames the current SQL tab; an empty name or one the connection's
    /// tabs already use isn't taken. False when it wasn't.
    pub fn rename_tab(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let name = name.trim();
        let Some(c) = self.ws.current_mut() else {
            return false;
        };
        let Some(i) = c.active_tab else { return false };
        if c.tabs[i].kind != ObjectKind::Sql
            || name.is_empty()
            || c.tabs
                .iter()
                .enumerate()
                .any(|(j, t)| j != i && t.name == name)
        {
            return false;
        }
        // A saved query's tab: the query is renamed too, unless another
        // saved query has the name.
        if let Some(h) = cx.try_global::<History>() {
            match h.rename_query(c.cfg.id, &c.tabs[i].name, name) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(err) => {
                    tracing::warn!("renaming the saved query failed: {err:#}");
                    return false;
                }
            }
        }
        let (old, new) = (sql_key(c.cfg.id, &c.tabs[i].name), sql_key(c.cfg.id, name));
        c.tabs[i].name = name.to_string();
        if let Some(e) = self.editors.remove(&old) {
            self.editors.insert(new.clone(), e);
        }
        if let Some(t) = self.sql_text.remove(&old) {
            self.sql_text.insert(new, t);
        }
        self.save_sql(cx);
        cx.notify();
        true
    }

    /// The text of the current connection's SQL tab `name` (tests).
    pub fn sql_text(&self, name: &str, cx: &App) -> Option<String> {
        let c = self.ws.current()?;
        let key = sql_key(c.cfg.id, name);
        c.tabs.iter().find(|t| t.is(ObjectKind::Sql, None, name))?;
        Some(match self.editors.get(&key) {
            Some(e) => e.editor.read(cx).value().to_string(),
            None => self.sql_text.get(&key).cloned().unwrap_or_default(),
        })
    }

    /// The current SQL tab's editor (tests).
    pub fn editor(&self) -> Option<Entity<EditorState>> {
        self.current_editor()
    }
}

/// A history row's rows, as its Messages line reads them: a read's (or
/// any statement's) returned rows, else its affected count, else none
/// ("Done": DDL).
fn history_rows(
    kind: rt_sql::classify::StatementKind,
    returned: u64,
    affected: Option<u64>,
) -> Option<u64> {
    if kind.is_read() || returned > 0 {
        Some(returned)
    } else {
        workspace::counted(kind, affected)
    }
}

#[cfg(test)]
mod tests {
    use super::history_rows;
    use rt_sql::classify::StatementKind::{Ddl, Read, Transaction, Unknown, Write};

    #[test]
    fn history_rows_say_done_only_for_what_counted_nothing() {
        assert_eq!(history_rows(Read, 0, None), Some(0));
        assert_eq!(history_rows(Read, 3, None), Some(3));
        assert_eq!(history_rows(Write, 2, Some(2)), Some(2));
        assert_eq!(history_rows(Write, 0, Some(5)), Some(5));
        assert_eq!(history_rows(Write, 0, Some(0)), Some(0));
        assert_eq!(history_rows(Unknown, 0, Some(0)), Some(0));
        assert_eq!(history_rows(Write, 0, None), None);
        // The drivers report DDL and BEGIN as 0 affected: nothing counted.
        assert_eq!(history_rows(Ddl, 0, Some(0)), None);
        assert_eq!(history_rows(Transaction, 0, Some(0)), None);
        // CREATE TABLE … AS SELECT on Postgres counts its rows.
        assert_eq!(history_rows(Ddl, 0, Some(5)), Some(5));
    }
}
