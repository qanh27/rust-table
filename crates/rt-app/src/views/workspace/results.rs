//! A SQL tab's results and messages as they stream in.

use super::*;
use rt_sql::classify::StatementKind;

impl WorkspaceWindow {
    pub(super) fn output_of(
        &mut self,
        editor: &Entity<EditorState>,
        run: u64,
    ) -> Option<&mut RunOutput> {
        self.editors
            .values_mut()
            .find(|t| &t.editor == editor && t.run == run)
            .and_then(|t| t.output.as_mut())
    }

    /// A result event of the statement running in `editor`'s run `run`, as
    /// it comes: every result set fills a grid, a write's RETURNING
    /// or a procedure's rows too.
    pub(super) fn streamed(
        &mut self,
        editor: &Entity<EditorState>,
        run: u64,
        e: EventKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(out) = self.output_of(editor, run) else {
            return;
        };
        match e {
            EventKind::ResultStarted(columns) => {
                out.tally.with_rows = true;
                let data = GridData {
                    columns: columns
                        .iter()
                        .map(|m| GridColumn::from_meta(m, false))
                        .collect(),
                    rows: Vec::new(),
                };
                let grid = DataGrid::state(data, Default::default(), None, window, cx);
                let plan = out.plan.then(|| {
                    PlanView::new(
                        columns.iter().map(|m| m.name.clone()).collect(),
                        out.statement.clone(),
                    )
                });
                out.grids.push(ResultGrid {
                    grid,
                    rows: 0,
                    took: None,
                    measured: false,
                    plan,
                    meta: columns.clone(),
                    sql: None,
                    table: None,
                    read_only: None,
                    _watch: None,
                });
                out.open_grid = Some(out.grids.len() - 1);
                if out.grids.len() == 1 && !out.failed {
                    out.shown = Some(0);
                }
            }
            EventKind::Rows(batch) => {
                out.tally.returned += batch.len() as u64;
                if let Some(g) = out.open_grid.and_then(|i| out.grids.get_mut(i)) {
                    g.rows += batch.len();
                    if let Some(v) = &mut g.plan {
                        v.rows.extend(batch.iter().cloned());
                    }
                    if g.measured {
                        data_grid::append_rows(&g.grid, batch, cx);
                    } else {
                        // Widths are measured from the first batch.
                        let columns = g.grid.read(cx).delegate().data().columns.clone();
                        let data = GridData {
                            columns,
                            rows: batch,
                        };
                        data_grid::set_data(&g.grid, data, window, cx);
                        g.measured = true;
                    }
                }
            }
            EventKind::ResultDone { affected } => {
                out.open_grid = None;
                if let Some(n) = affected {
                    out.tally.affected = Some(out.tally.affected.unwrap_or(0) + n);
                }
            }
            EventKind::Notice(n) => out.tally.notices.push(n),
            _ => {}
        }
        cx.notify();
    }

    /// A finished statement's Messages line, from what it streamed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record(
        &mut self,
        editor: &Entity<EditorState>,
        run: u64,
        kind: StatementKind,
        sql: &str,
        result: &Result<Fetched, DbError>,
        // `None`: never sent (cancelled at its confirmation sheet).
        took: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        // The result's own connection's, not the one in front now.
        let dialect = self.editor_tab(editor).and_then(|(c, _)| c.dialect());
        let Some(out) = self.output_of(editor, run) else {
            return;
        };
        let read = kind.is_read();
        let tally = std::mem::take(&mut out.tally);
        out.open_grid = None;
        // Its results, as a read that ended, are checked for editing.
        let ended: Vec<usize> = out
            .grids
            .iter()
            .enumerate()
            .filter(|(_, g)| g.took.is_none())
            .map(|(i, _)| i)
            .collect();
        let check = read && result.is_ok() && !out.plan;
        // A plan is read once all of it has come.
        if let Some(d) = dialect.filter(|_| out.plan) {
            for g in out.grids.iter_mut().filter(|g| g.took.is_none()) {
                if let Some(v) = &mut g.plan {
                    v.ended(&d);
                }
            }
        }
        let ended: Vec<usize> = ended
            .into_iter()
            .filter(|&i| {
                out.grids[i].took = took;
                // Checked when it paused at the row cap.
                let unchecked = out.grids[i].sql.is_none();
                if check && unchecked {
                    out.grids[i].sql = Some(sql.to_string());
                }
                unchecked
            })
            .collect();
        let (what, failed) = match result {
            Ok(_) => (outcome(kind, &tally), false),
            Err(DbError::Cancelled) => ("Cancelled".to_string(), false),
            Err(e) => (connect_result::statement_failed(e).0, true),
        };
        out.messages.push(RunMessage {
            sql: sql.trim().lines().next().unwrap_or_default().to_string(),
            what,
            failed,
            notices: tally.notices,
            took,
        });
        out.took += took.unwrap_or_default();
        out.failed |= failed;
        if out.failed {
            out.shown = None;
        }
        if check {
            for i in ended {
                self.check_result(editor, run, i, sql, cx);
            }
        }
        cx.notify();
    }

    /// The result of `editor`'s run `run` paused at the row cap is checked
    /// for editing, as one that ended.
    pub(super) fn paused_result(
        &mut self,
        editor: &Entity<EditorState>,
        run: u64,
        sql: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(out) = self.output_of(editor, run) else {
            return;
        };
        if out.plan {
            return;
        }
        let Some(i) = out.open_grid.filter(|&i| out.grids[i].sql.is_none()) else {
            return;
        };
        out.grids[i].sql = Some(sql.to_string());
        self.check_result(editor, run, i, sql, cx);
    }

    /// Whether result `index` of `editor`'s run `run` can be edited:
    /// the row-key rule over its columns' origins and its table's structure,
    /// read in the background.
    pub(super) fn check_result(
        &mut self,
        editor: &Entity<EditorState>,
        run: u64,
        index: usize,
        sql: &str,
        cx: &mut Context<Self>,
    ) {
        // The result's own connection, not the one in front now.
        let Some((c, _)) = self.editor_tab(editor) else {
            return;
        };
        let (Some(handle), Some(d)) = (c.handle(), c.dialect()) else {
            return;
        };
        // Safe mode Read only: no result is editable.
        let refused = crate::model::grid::read_only::refused(&c.cfg)
            .then(|| crate::model::grid::read_only::safe_mode(&c.cfg.name));
        let Some(meta) = self
            .output_of(editor, run)
            .and_then(|o| o.grids.get(index))
            .map(|g| g.meta.clone())
        else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let mut oids: Vec<u32> = meta
            .iter()
            .filter_map(|c| match c.origin {
                Some(rt_core::ColumnOrigin::PgAttribute { table_oid, .. }) => Some(table_oid),
                _ => None,
            })
            .collect();
        oids.sort_unstable();
        oids.dedup();
        let origins_read =
            (!oids.is_empty()).then(|| b.load(handle, CatalogRequest::Origins(oids)));
        let (editor, sql) = (editor.clone(), sql.to_string());
        cx.spawn(async move |this, cx| {
            let resolved = match origins_read {
                None => Vec::new(),
                Some(events) => match catalog(&events).await {
                    Ok(CatalogData::Origins(o)) => o,
                    // Unreadable origins: it stays read-only.
                    _ => return,
                },
            };
            let origins = rt_core::result_origins(&meta, &resolved);
            let verdict = match rt_sql::write::result_table(&d, &sql, &origins) {
                Err(why) => {
                    let table = rt_core::result_table(&origins).map_or("", |t| t.name.as_str());
                    Err((
                        Some(why),
                        crate::model::grid::read_only::reason(why, table, &[]),
                    ))
                }
                Ok(table) => {
                    let request = CatalogRequest::Table(table.clone());
                    let Ok(events) =
                        this.update(cx, |_, cx| cx.global::<Backend>().load(handle, request))
                    else {
                        return;
                    };
                    match table_schema(&events).await {
                        Ok(schema) => rt_core::result_key(&origins, &schema)
                            .map(|k| (schema.table.clone(), k))
                            .map_err(|why| {
                                let key = rt_core::RowKey::for_table(&schema)
                                    .columns()
                                    .map(<[String]>::to_vec)
                                    .unwrap_or_default();
                                let text = crate::model::grid::read_only::reason(
                                    why,
                                    &schema.table.name,
                                    &key,
                                );
                                (Some(why), text)
                            }),
                        _ => return,
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                let Some(g) = this
                    .output_of(&editor, run)
                    .and_then(|o| o.grids.get_mut(index))
                else {
                    return;
                };
                let verdict = match (refused, verdict) {
                    (Some(text), _) => Err((None, text)),
                    (None, v) => v,
                };
                match verdict {
                    Ok((table, k)) => {
                        g.table = Some(table.clone());
                        let grid = g.grid.clone();
                        let into = data_grid::InsertInto {
                            dialect: d,
                            table: table.clone(),
                            columns: k.columns.clone(),
                        };
                        data_grid::set_insert_into(&grid, Some(into), cx);
                        let columns = k.columns.into_iter().map(Some).collect();
                        data_grid::set_editable(&grid, Some(d), columns, k.key, cx);
                        // Its pending lines show in the toolbar and title block.
                        g._watch = Some(watch(&grid, cx));
                    }
                    Err(why) => g.read_only = Some(why),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The shown result's read-only reason, once checked (tests).
    pub fn result_read_only(&self) -> Option<rt_core::ReadOnlyReason> {
        let out = self.current_sql()?.output.as_ref()?;
        out.shown_grid()?.1.read_only.as_ref()?.0
    }

    /// The read-only banner's sentence over the grid shown, if any.
    pub fn read_only_banner(&self, cx: &App) -> Option<String> {
        if let Some(key) = self.browsing_key() {
            return self.page_read_only(self.tables.get(&key)?, cx);
        }
        let out = self.current_sql()?.output.as_ref()?;
        Some(out.shown_grid()?.1.read_only.as_ref()?.1.clone())
    }

    /// Why the table page shown can't be edited, once its structure is
    /// read.
    pub(super) fn page_read_only(&self, tv: &TableView, cx: &App) -> Option<String> {
        let c = self.ws.current()?;
        let grid = tv.grid.as_ref()?;
        if crate::model::grid::read_only::refused(&c.cfg) {
            return Some(crate::model::grid::read_only::safe_mode(&c.cfg.name));
        }
        let schema = tv.schema.as_ref()?;
        let name = &schema.table.name;
        if let Some(a) = tv.access.as_ref() {
            if !a.may_change() {
                return Some(crate::model::grid::read_only::no_privilege(name, &a.user));
            }
            let locked: Vec<&str> = tv
                .columns
                .iter()
                .map(|(c, _)| c.as_str())
                .filter(|c| !a.may_update(c))
                .collect();
            if !locked.is_empty() && grid.read(cx).delegate().is_editable() {
                return Some(crate::model::grid::read_only::locked_columns(
                    name, &a.user, &locked,
                ));
            }
        }
        if grid.read(cx).delegate().is_editable() {
            return None;
        }
        Some(match RowKey::for_table(schema) {
            RowKey::None(why) => crate::model::grid::read_only::reason(why, name, &[]),
            // Its key isn't all on the page.
            RowKey::Columns(key) => crate::model::grid::read_only::reason(
                rt_core::ReadOnlyReason::KeyNotSelected,
                name,
                &key,
            ),
        })
    }

    /// Sets the current connection's safe mode (tests; the connection form
    /// does it for the user).
    pub fn set_safe_mode(&mut self, mode: rt_core::SafeMode, cx: &mut Context<Self>) {
        if let Some(c) = self.ws.current_mut() {
            c.cfg.safe_mode = mode;
        }
        cx.notify();
    }

    /// Runs result `index`'s statement again after its revision committed:
    /// its rows replace the result's, up to those it showed or the
    /// row cap, whichever is more.
    pub(super) fn rerun_result(
        &mut self,
        editor: Entity<EditorState>,
        run: u64,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cap = crate::storage::settings::current(cx).row_cap;
        let Some(g) = self
            .output_of(&editor, run)
            .and_then(|o| o.grids.get(index))
        else {
            return;
        };
        let (Some(sql), cap) = (g.sql.clone(), cap.max(g.rows as u64)) else {
            return;
        };
        // The result's own tab, wherever the user has gone since it was
        // issued: never the tab now in front, on another connection.
        let Some(session) = self.editor_session(&editor) else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let service = b.service.clone();
        let job = service.submit_capped(
            session,
            Job::Query {
                sql,
                params: Vec::new(),
            },
            cap,
        );
        let events = b.watch(job);
        cx.spawn_in(window, async move |this, cx| {
            let (mut rows, mut results) = (Vec::new(), 0);
            let end = crate::backend::follow(&events, |e| match e {
                EventKind::ResultStarted(_) => results += 1,
                EventKind::Rows(r) if results == 1 => rows.extend(r),
                // At the cap: reading stops there.
                EventKind::Paused { .. } => service.cancel(job),
                _ => {}
            })
            .await;
            if !matches!(end, Ok(()) | Err(DbError::Cancelled)) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(g) = this
                    .output_of(&editor, run)
                    .and_then(|o| o.grids.get_mut(index))
                else {
                    return;
                };
                g.rows = rows.len();
                let grid = g.grid.clone();
                let columns = grid.read(cx).delegate().data().columns.clone();
                data_grid::set_data(&grid, GridData { columns, rows }, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The row cap for runs started from now (tests).
    /// The current tab's SQL editor state, if it is a SQL tab.
    pub(super) fn current_sql(&self) -> Option<&SqlTab> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        self.editors.get(&sql_key(c.cfg.id, &t.name))
    }

    /// The current SQL tab's result tabs (tests): "Result 1 · 2 rows", …,
    /// "Messages", and which is shown.
    pub fn result_tabs(&self) -> Option<(Vec<String>, Option<usize>)> {
        let out = self.current_sql()?.output.as_ref()?;
        let mut tabs: Vec<String> = out
            .grids
            .iter()
            .enumerate()
            .map(|(i, g)| match &g.plan {
                Some(_) => format!("Plan {}", i + 1),
                None => format!("Result {} · {}", i + 1, rows_text(g.rows as u64)),
            })
            .collect();
        tabs.push("Messages".into());
        Some((tabs, out.shown))
    }

    /// The current SQL tab's run summary, as the strip's right shows it
    /// (tests).
    pub fn run_summary(&self) -> Option<String> {
        summary(self.current_sql()?.output.as_ref()?)
    }

    /// The current SQL tab's Messages lines (tests): "statement — what",
    /// each followed by its notices, indented.
    pub fn run_messages(&self) -> Vec<String> {
        self.current_sql()
            .and_then(|t| t.output.as_ref())
            .map(|o| {
                o.messages
                    .iter()
                    .flat_map(|m| {
                        std::iter::once(format!("{} — {}", m.sql, m.what))
                            .chain(m.notices.iter().map(|n| format!("  {n}")))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The current SQL tab's plan `i` as shown (tests).
    pub fn plan_shown(&self, i: usize) -> Option<String> {
        let out = self.current_sql()?.output.as_ref()?;
        let v = out.grids.get(i)?.plan.as_ref()?;
        Some(workspace::plan_text(&v.columns, &v.rows))
    }

    /// The current SQL tab's result `i`'s grid (tests).
    pub fn result_grid(&self, i: usize) -> Option<Entity<TableState<DataGrid>>> {
        let out = self.current_sql()?.output.as_ref()?;
        out.grids.get(i).map(|g| g.grid.clone())
    }

    /// The rows of the current SQL tab's result `i` (tests).
    pub fn result_rows(&self, i: usize, cx: &App) -> Vec<Vec<Value>> {
        self.current_sql()
            .and_then(|t| t.output.as_ref())
            .and_then(|o| o.grids.get(i))
            .map(|g| g.grid.read(cx).delegate().data().rows.clone())
            .unwrap_or_default()
    }

    /// Shows a result tab (`None`: Messages).
    pub(super) fn show_result(&mut self, shown: Option<usize>, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let Some(t) = c.current_tab() else {
            return;
        };
        let key = sql_key(c.cfg.id, &t.name);
        if let Some(out) = self.editors.get_mut(&key).and_then(|t| t.output.as_mut()) {
            out.shown = shown;
            cx.notify();
        }
    }

    /// Shows (or with `None`, clears) a run's failure: the banner and the
    /// underline.
    pub(super) fn set_failure(
        &mut self,
        editor: &Entity<EditorState>,
        failure: Option<StatementFailure>,
        cx: &mut Context<Self>,
    ) {
        let err = Theme::get(cx).palette().err;
        let Some(t) = self.editors.values_mut().find(|t| &t.editor == editor) else {
            return;
        };
        match failure.as_ref().and_then(|f| f.at.as_ref()) {
            Some((r, ..)) => t.error_mark.set(
                vec![TextDecoration::new(
                    r.clone(),
                    HighlightStyle {
                        underline: Some(gpui_kit::UnderlineStyle {
                            thickness: px(1.),
                            color: Some(color(err).into()),
                            wavy: true,
                        }),
                        ..Default::default()
                    },
                )],
                cx,
            ),
            None => t.error_mark.clear(cx),
        }
        t.failure = failure;
        cx.notify();
    }

    /// The current SQL tab's failure (tests): the class, the code and the
    /// range the editor underlines.
    pub fn statement_failure(
        &self,
        cx: &App,
    ) -> Option<(String, Option<String>, Option<std::ops::Range<usize>>)> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        let tab = self.editors.get(&sql_key(c.cfg.id, &t.name))?;
        let underline = tab.error_mark.get_ranges(cx).into_iter().next();
        // An underline left without a failure shows as one with no class.
        if tab.failure.is_none() && underline.is_none() {
            return None;
        }
        let f = tab.failure.as_ref();
        Some((
            f.map(|f| f.class.to_string()).unwrap_or_default(),
            f.and_then(|f| f.code.as_ref()).map(ToString::to_string),
            underline,
        ))
    }

    /// The range of the statement running in the current SQL tab (tests).
    pub fn running_range(&self) -> Option<std::ops::Range<usize>> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        self.editors
            .get(&sql_key(c.cfg.id, &t.name))?
            .running_range
            .clone()
    }

    /// What SQL completion needs of connection `id`: none until it
    /// is connected.
    pub(crate) fn completion_source(
        &mut self,
        id: ConnectionId,
    ) -> Option<crate::model::completion::Source> {
        let i = self.ws.find(id)?;
        let c = &mut self.ws.connections[i];
        Some(crate::model::completion::Source {
            dialect: c.dialect()?,
            handle: c.handle()?,
            database: c.catalog.database.clone(),
            index: c.catalog.completion_index(),
        })
    }

    /// A table's columns, read for completion on connection `id`.
    pub(crate) fn set_completion_columns(
        &mut self,
        id: ConnectionId,
        table: &rt_core::TableRef,
        columns: Vec<String>,
    ) {
        if let Some(i) = self.ws.find(id) {
            self.ws.connections[i].catalog.set_columns(table, columns);
        }
    }
}

/// What a statement did, for its Messages line: the rows it returned, or
/// those it changed, or "Done".
fn outcome(kind: StatementKind, t: &Tally) -> String {
    workspace::outcome_text(kind, t.returned, t.affected, t.with_rows)
}

/// The strip's right, once a statement has ended: "3 statements · 14 ms",
/// with no time when none was sent (cancelled at the sheet).
pub(super) fn summary(out: &RunOutput) -> Option<String> {
    let n = out.messages.len();
    (n > 0).then(|| {
        let statements = crate::model::text::plural(n as u64, "statement");
        if out.messages.iter().any(|m| m.took.is_some()) {
            format!("{statements} · {}", workspace::took(out.took))
        } else {
            statements
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{StatementKind, Tally, outcome};

    fn tally(returned: u64, affected: Option<u64>, with_rows: bool) -> Tally {
        Tally {
            returned,
            affected,
            with_rows,
            notices: Vec::new(),
        }
    }

    /// The Messages line: DDL and transaction control, which the drivers
    /// report as 0 affected, read "Done".
    #[test]
    fn outcome_reads_done_for_what_counted_nothing() {
        use StatementKind::{Ddl, Read, Transaction, Write};
        assert_eq!(outcome(Read, &tally(2, None, true)), "2 rows");
        assert_eq!(outcome(Write, &tally(0, Some(1), false)), "1 row affected");
        assert_eq!(outcome(Write, &tally(0, Some(0), false)), "0 rows affected");
        assert_eq!(outcome(Write, &tally(3, Some(3), true)), "3 rows affected");
        assert_eq!(outcome(Ddl, &tally(0, Some(0), false)), "Done");
        assert_eq!(outcome(Transaction, &tally(0, Some(0), false)), "Done");
        assert_eq!(outcome(Ddl, &tally(0, Some(5), false)), "5 rows affected");
        assert_eq!(outcome(Write, &tally(0, None, false)), "Done");
    }
}
