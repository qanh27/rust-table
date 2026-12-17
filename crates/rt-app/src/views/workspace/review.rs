//! Confirmation sheets the safety gate asks for, and issuing a revision.

use super::*;

/// How long the review sheet waits for its delete counts.
const EFFECTS_TIME: std::time::Duration = std::time::Duration::from_secs(3);

impl WorkspaceWindow {
    /// Shows the SQL preview sheet for `job`; `note` is its `muted` line,
    /// where the job says more than its statements (an import's rows).
    pub(super) fn ask(
        &mut self,
        job: rt_service::JobId,
        statements: Vec<String>,
        typed: Option<String>,
        note: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing runs while the sheet waits, or waits its turn: no clock.
        if let Some(p) = self.phase(job) {
            *p = Phase::Asking;
        }
        // Another sheet is up (another job's question, or one the user
        // opened): this one waits its turn rather than replace it, which
        // could leave a job waiting for an answer for ever.
        let own = self.asking(job);
        if self.sheet.is_some() && !own {
            self.queued.push_back(Waiting::Ask {
                job,
                statements,
                typed,
                note,
            });
            return;
        }
        // A name to type: its field takes the focus, and Run follows it.
        let (typed, _typing) = match typed {
            Some(name) => {
                let field = cx.new(|cx| InputState::new(window, cx));
                let sub = cx.subscribe(&field, |_, _, _: &InputEvent, cx| cx.notify());
                (Some((name, field)), Some(sub))
            }
            None => (None, None),
        };
        self.sheet = None;
        self.open_sheet(
            Sheet::Confirming(Confirming {
                job,
                statements,
                focus: cx.focus_handle(),
                typed,
                _typing,
                note,
                armed: false,
            }),
            window,
            cx,
        );
    }

    /// `job` ended: its sheet (if up) or its place in line goes, and the
    /// next sheet waiting is shown.
    pub(super) fn asked_job_ended(
        &mut self,
        job: rt_service::JobId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.queued
            .retain(|w| !matches!(w, Waiting::Ask { job: j, .. } if *j == job));
        let own = self.asking(job);
        if own {
            self.sheet = None;
            self.show_waiting(window, cx);
        }
    }

    /// The open confirmation's `muted` line, when the job set one (tests).
    pub fn confirm_note(&self) -> Option<String> {
        self.sheet
            .as_ref()
            .and_then(Sheet::confirming)?
            .note
            .clone()
    }

    /// Whether the sheet's name, if it asks for one, is typed.
    pub(super) fn typed_ok(c: &Confirming, cx: &App) -> bool {
        c.typed
            .as_ref()
            .is_none_or(|(name, field)| field.read(cx).value().as_ref() == name.as_str())
    }

    /// Types into the open sheet's name field (tests).
    pub fn type_name(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, field)) = self
            .sheet
            .as_ref()
            .and_then(Sheet::confirming)
            .and_then(|c| c.typed.as_ref())
        {
            field.update(cx, |f, cx| f.set_value(text.to_string(), window, cx));
        }
        cx.notify();
    }

    /// The name the open sheet asks to be typed (tests).
    pub fn typed_name(&self) -> Option<String> {
        Some(
            self.sheet
                .as_ref()
                .and_then(Sheet::confirming)?
                .typed
                .as_ref()?
                .0
                .clone(),
        )
    }

    /// The sheet's answer: Run sends the statements, Cancel nothing.
    pub(super) fn answer(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Run waits for the name.
        if run
            && !self
                .sheet
                .as_ref()
                .and_then(Sheet::confirming)
                .is_some_and(|c| Self::typed_ok(c, cx))
        {
            return;
        }
        // A revision that can't be rolled back together: the first Issue
        // arms the second.
        if run
            && let Some(Sheet::Confirming(c)) = self.sheet.as_mut()
            && c.note.is_some()
            && !c.armed
            && self.issuing.as_ref().is_some_and(|i| i.job == c.job)
        {
            c.armed = true;
            cx.notify();
            return;
        }
        let Some(c) = take_sheet(&mut self.sheet, Sheet::into_confirming) else {
            return;
        };
        if let Some(b) = cx.try_global::<Backend>() {
            if run {
                b.service.confirm(c.job);
                if let Some(p) = self.phase(c.job) {
                    *p = Phase::Running {
                        since: Instant::now(),
                    };
                }
            } else {
                b.service.reject(c.job);
            }
        }
        self.focus.focus(window, cx);
        self.show_waiting(window, cx);
        cx.notify();
    }

    /// ⌥⌘Z or the toolbar's Discard: asks first.
    pub(super) fn discard_revision(
        &mut self,
        _: &DiscardRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.as_ref().and_then(Sheet::guard).is_some() {
            return;
        }
        let Some(key) = self.shown_key() else {
            return;
        };
        let lines = self.lines_in(&key, cx);
        if lines == 0 {
            return;
        }
        let focus = cx.focus_handle();
        self.open_sheet(
            Sheet::Guard(Guard {
                tables: vec![key],
                lines,
                then: None,
                cancel: None,
                focus,
                discard: true,
            }),
            window,
            cx,
        );
        cx.notify();
    }

    /// ⌘S, the toolbar's or the guard's Issue revision.
    pub(super) fn issue_revision(
        &mut self,
        _: &IssueRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // From the guard: what it asked goes on once the revision commits.
        let mut then = None;
        // Already issuing: the guard stays up, its action kept, rather than
        // go with nothing done (`issue` would return at once).
        if self.issuing.is_some() && self.sheet.as_ref().and_then(Sheet::guard).is_some() {
            return;
        }
        if let Some(mut g) = take_sheet(&mut self.sheet, Sheet::into_guard) {
            if g.tables != self.shown_key().into_iter().collect::<Vec<_>>() {
                self.sheet = Some(Sheet::Guard(g));
                return;
            }
            then = g.then.take();
            self.focus.focus(window, cx);
        }
        self.issue(then, window, cx);
    }

    /// Sends the shown table's revision to the service, whose safety gate
    /// asks first (the review sheet); `then` runs once it commits.
    pub(super) fn issue(
        &mut self,
        then: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.issuing.is_some() {
            return;
        }
        let Some((grid, table, source)) = self.revision_grid() else {
            return;
        };
        let Some(c) = self.ws.current() else { return };
        let connection = c.cfg.id;
        let sql = c.runs_sql();
        // A run paused at the row cap is dropped first, as a new run does.
        if let Activity::Running {
            job,
            phase: Phase::Paused { .. },
            ..
        } = *c.activity()
            && let Some(b) = cx.try_global::<Backend>()
        {
            b.service.cancel(job);
        }
        // ⌘S with a cell still being typed: the revision includes it.
        data_grid::stage_open_edit(&grid, window, cx);
        let d = grid.read(cx).delegate();
        let lines = d.lines(&table.name);
        let Some((columns, changes)) = d.revision() else {
            return;
        };
        if lines.is_empty() {
            return;
        }
        let n = lines.len();
        let title = format!(
            "Revision {} · {}",
            self.revision_number(),
            crate::model::text::plural(n as u64, "line")
        );
        let for_effects = (table.clone(), columns.clone(), changes.clone());
        let job = Job::Commit {
            table: table.clone(),
            columns,
            changes: changes.clone(),
            only_if_unchanged: self.only_if_unchanged,
        };
        self.sent += 1;
        let sent = self.sent;
        let job = self.submit_job(
            job,
            title,
            None,
            window,
            cx,
            move |this, result, _, window, cx| this.issue_ended(sent, result.err(), window, cx),
        );
        if let Some(job) = job {
            self.issuing = Some(Issuing {
                sent,
                job,
                connection,
                grid,
                source,
                table: table.name,
                lines: lines.to_vec(),
                changes,
                then,
                stopped: None,
                effects: Effects::default(),
            });
            // Triggers and keys are a SQL table's.
            if sql {
                let (table, columns, changes) = for_effects;
                self.read_effects(sent, table, columns, changes, cx);
            }
        }
    }

    /// Reads the review sheet's notes for the revision `sent`: the
    /// table's triggers it fires (from its cached structure), and the rows
    /// its deletes reach through other tables' keys, each counted within
    /// [`EFFECTS_TIME`]. Notes only: what is sent doesn't change.
    fn read_effects(
        &mut self,
        sent: u64,
        table: rt_core::TableRef,
        columns: Vec<rt_core::Column>,
        changes: rt_core::ChangeSet,
        cx: &mut Context<Self>,
    ) {
        use crate::model::effects::{self, Count};
        let Some(c) = self.ws.current() else { return };
        let Some(handle) = c.handle() else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        if let Some(CatalogData::Table(s)) = b
            .service
            .cached(handle, &CatalogRequest::Table(table.clone()))
            && let Some(i) = self.issuing.as_mut().filter(|i| i.sent == sent)
        {
            i.effects.triggers = effects::fired(&s.triggers, &changes);
        }
        let key = changes.key().to_vec();
        let keys: Vec<Vec<Value>> = changes
            .deletes()
            .map(|row| key.iter().map(|&k| row[k].clone()).collect())
            .collect();
        let database = table
            .database
            .clone()
            .or_else(|| c.catalog.database.clone());
        let (false, Some(database)) = (keys.is_empty(), database) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let request = CatalogRequest::Relations { database };
            let cached = cx.update(|cx| cx.global::<Backend>().service.cached(handle, &request));
            let relations = match cached {
                Some(CatalogData::Relations(r)) => r,
                _ => {
                    let events = cx.update(|cx| cx.global::<Backend>().load(handle, request));
                    match catalog(&events).await {
                        Ok(CatalogData::Relations(r)) => r,
                        _ => return,
                    }
                }
            };
            let reach = effects::delete_reach(&relations, &table, effects::REACH_DEPTH);
            let keys: Vec<Vec<rt_service::KeyValue>> = keys
                .into_iter()
                .map(|k| {
                    key.iter()
                        .zip(k)
                        .map(|(&i, value)| rt_service::KeyValue {
                            column: columns[i].name.clone(),
                            ty: columns[i].ty.clone(),
                            value,
                        })
                        .collect()
                })
                .collect();
            let reads: Vec<Option<rt_service::Read>> = reach
                .iter()
                .map(|r| {
                    (!r.links.is_empty()).then(|| rt_service::Read::Reached {
                        links: r.links.clone(),
                        keys: keys.clone(),
                    })
                })
                .collect();
            let watching = this.update(cx, |this, cx| {
                let i = this.issuing.as_mut().filter(|i| i.sent == sent)?;
                let b = cx.global::<Backend>();
                let mut watching = Vec::new();
                for (k, (r, read)) in reach.into_iter().zip(reads).enumerate() {
                    let count = match read {
                        Some(read) => {
                            let job = b.service.fetch(handle, read);
                            i.effects.jobs.push(job);
                            watching.push((k, b.watch(job)));
                            Count::Counting
                        }
                        None => Count::Unknown,
                    };
                    i.effects.reach.push((r, count));
                }
                cx.notify();
                Some(watching)
            });
            let Ok(Some(watching)) = watching else { return };
            // Past the time limit, what is still counting is given up.
            let late = this.clone();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(EFFECTS_TIME).await;
                let _ = late.update(cx, |this, cx| {
                    let Some(i) = this.issuing.as_mut().filter(|i| i.sent == sent) else {
                        return;
                    };
                    for (_, count) in &mut i.effects.reach {
                        if *count == Count::Counting {
                            *count = Count::Unknown;
                        }
                    }
                    let b = cx.global::<Backend>();
                    for &job in &i.effects.jobs {
                        b.service.cancel(job);
                    }
                    cx.notify();
                });
            })
            .detach();
            for (k, events) in watching {
                let rows = fetch(&events)
                    .await
                    .ok()
                    .and_then(|f| f.rows().first()?.first()?.as_text()?.parse::<u64>().ok());
                let _ = this.update(cx, |this, cx| {
                    let Some(i) = this.issuing.as_mut().filter(|i| i.sent == sent) else {
                        return;
                    };
                    if let Some((_, count)) = i.effects.reach.get_mut(k)
                        && *count == Count::Counting
                    {
                        *count = rows.map_or(Count::Unknown, Count::Rows);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// The review sheet's notes for `i`, in the order shown.
    fn effect_notes(i: &Issuing) -> Vec<(bool, String)> {
        let triggers = i.effects.triggers.iter().map(|t| (false, t.clone()));
        let reach = i
            .effects
            .reach
            .iter()
            .filter_map(|(r, count)| crate::model::effects::reach_note(r, *count))
            .map(|n| (true, n));
        triggers.chain(reach).collect()
    }

    /// Cancels `i`'s count reads still running.
    fn drop_effects(i: &Issuing, cx: &App) {
        if let Some(b) = cx.try_global::<Backend>() {
            for &job in &i.effects.jobs {
                b.service.cancel(job);
            }
        }
    }

    /// The revision `sent` ended. Committed: its lines go and the page is
    /// read again (or what the guard asked goes on). Otherwise the lines
    /// stay.
    pub(super) fn issue_ended(
        &mut self,
        sent: u64,
        failed: Option<DbError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.issuing.as_ref().is_none_or(|i| i.sent != sent) {
            return;
        }
        let Some(mut i) = self.issuing.take() else {
            return;
        };
        Self::drop_effects(&i, cx);
        if let Some(e) = failed {
            // Rolled back at a statement: its lines are marked.
            let lines = i.stopped.and_then(|k| {
                crate::model::grid::revision::statements(&i.lines)
                    .get(k)
                    .map(|g| g.iter().map(|&n| i.lines[n].target.clone()).collect())
            });
            if let Some(lines) = lines {
                let grid = i.grid.clone();
                let access = match &i.source {
                    Source::Page(key) => self.tables.get(key).and_then(|t| t.access.clone()),
                    Source::Result { .. } => None,
                };
                let note = match e {
                    DbError::Permission(m) => {
                        crate::model::grid::read_only::denied(&m, &i.table, access.as_deref())
                    }
                    DbError::NotOneRow { affected } => {
                        format!(
                            "{} affected, expected 1",
                            crate::model::text::plural(affected, "row")
                        )
                    }
                    e => e.to_string(),
                };
                data_grid::set_failed(&grid, data_grid::Failed { lines, note }, cx);
            }
            return;
        }
        *self.issued.entry(i.connection).or_default() += 1;
        // Only what was sent: edits made while it ran stay staged.
        data_grid::issued(&i.grid, &i.changes, cx);
        match (i.then.take(), i.source) {
            (Some(then), _) => then(self, window, cx),
            (None, Source::Page(key)) => {
                if let Some(page) = self.tables.get(&key).map(|tv| tv.pager.page) {
                    self.load_page(&key, page, window, cx);
                }
            }
            (None, Source::Result { editor, run, index }) => {
                self.rerun_result(editor, run, index, window, cx)
            }
        }
    }

    /// The checkbox: a revision under review is asked for again with the
    /// other statements.
    pub(super) fn toggle_only_if_unchanged(
        &mut self,
        _: &ToggleOnlyIfUnchanged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.only_if_unchanged = !self.only_if_unchanged;
        if self.reviewing() {
            let then = self.issuing.take().and_then(|mut i| {
                Self::drop_effects(&i, cx);
                i.then.take()
            });
            self.answer(false, window, cx);
            self.issue(then, window, cx);
        }
        cx.notify();
    }

    /// Copy SQL: the statements the sheet shows, each ending in ";".
    pub(super) fn copy_revision_sql(
        &mut self,
        _: &CopyRevisionSql,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = self.sheet.as_ref().and_then(Sheet::confirming) {
            let text: Vec<String> = c.statements.iter().map(|s| format!("{s};")).collect();
            cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n\n")));
        }
    }

    /// Whether the confirmation sheet up is `job`'s question.
    fn asking(&self, job: rt_service::JobId) -> bool {
        self.sheet
            .as_ref()
            .and_then(Sheet::confirming)
            .is_some_and(|c| c.job == job)
    }

    /// Whether the open sheet is a revision's review sheet.
    pub fn reviewing(&self) -> bool {
        match (
            &self.issuing,
            self.sheet.as_ref().and_then(Sheet::confirming),
        ) {
            (Some(i), Some(c)) => i.job == c.job,
            _ => false,
        }
    }

    /// Whether focus is in the open confirmation sheet (tests).
    pub fn focus_in_sheet(&self, window: &Window, cx: &App) -> bool {
        self.sheet
            .as_ref()
            .and_then(Sheet::confirming)
            .is_some_and(|c| c.focus.contains_focused(window, cx))
    }

    /// The review sheet.
    pub(super) fn review_overlay(
        &self,
        c: &Confirming,
        i: &Issuing,
        window: &Window,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let conn = self
            .ws
            .connections
            .iter()
            .find(|k| k.cfg.id == i.connection)?;
        let production = conn.cfg.env == rt_core::EnvTag::Production;
        let documents = !conn.runs_sql();
        // Set only where the server can't roll the revision back together.
        let alone = c.note.as_ref().filter(|_| documents);
        let revision = self.revision_number_of(i.connection);
        let n = i.lines.len();
        let notes = Self::effect_notes(i);
        let mut groups = crate::model::grid::revision::statements(&i.lines);
        // Lines that don't match the statements one to one aren't shown.
        if groups.len() != c.statements.len() {
            groups = vec![Vec::new(); c.statements.len()];
        }
        let rows = c
            .statements
            .iter()
            .zip(groups)
            .enumerate()
            .map(|(k, (sql, lines))| {
                div()
                    .flex()
                    .gap(px(metrics::SPACE[3]))
                    .py(px(metrics::SPACE[3]))
                    .when(k > 0, |d| d.border_t_1().border_color(color(p.rule)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(metrics::REVIEW_NUMBER))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(metrics::SPACE[1]))
                            .children(lines.iter().map(|&l| crate::components::delta(l + 1, p))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(metrics::SPACE[1]))
                            .children(lines.iter().map(|&l| {
                                let line = &i.lines[l];
                                div().child(format!("{}: {}", line.title, line.detail))
                            }))
                            .child(
                                crate::components::code_box(type_scale::CODE, p)
                                    .p(px(metrics::SPACE[2]))
                                    .whitespace_normal()
                                    .child(sql.clone()),
                            ),
                    )
            });
        let only = form::checkbox(
            "only-if-unchanged",
            self.only_if_unchanged,
            "Only if rows are unchanged since loaded",
            p,
        )
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleOnlyIfUnchanged), cx));
        let dialog = ConfirmDialog {
            production,
            aside: Some(only.into_any_element()),
            width: 760.,
            extra: Some((
                if documents { "Copy" } else { "Copy SQL" }.into(),
                Box::new(CopyRevisionSql),
            )),
            ..ConfirmDialog::new(
                format!("Issue revision {revision} to {}", conn.cfg.name).into(),
                format!(
                    "{} · {} · {} · {}",
                    env_label(conn.cfg.env),
                    crate::model::text::plural(n as u64, "line"),
                    i.table,
                    if alone.is_some() {
                        "saved one document at a time"
                    } else {
                        "all or nothing: one failing line rolls the whole revision back"
                    }
                )
                .into(),
                div()
                    .id("review-rows")
                    .max_h(window.viewport_size().height * 0.6)
                    .overflow_y_scroll()
                    .when_some(alone, |d, note| {
                        d.child(
                            div()
                                .pb(px(metrics::SPACE[3]))
                                .text_color(color(p.warn))
                                .child(note.clone())
                                .when(c.armed, |d| {
                                    d.child(
                                        div()
                                            .font(crate::shell::fonts::ui(FontWeight::BOLD))
                                            .child(
                                                "Click Issue without rollback to save them anyway.",
                                            ),
                                    )
                                }),
                        )
                    })
                    .when(!notes.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(metrics::SPACE[1]))
                                .pb(px(metrics::SPACE[3]))
                                .children(notes.into_iter().map(|(reach, n)| {
                                    div()
                                        .text_color(color(if reach { p.warn } else { p.muted }))
                                        .child(n)
                                })),
                        )
                    })
                    .children(rows)
                    .into_any_element(),
                match (alone.is_some() && c.armed, production) {
                    (true, _) => "Issue without rollback",
                    (false, true) => "Issue on production",
                    (false, false) => "Issue revision",
                }
                .into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| this.answer(false, window, cx),
                Some(|this, window, cx| this.answer(true, window, cx)),
            )
            .child(dialog.render(&c.focus, p))
            .into_any_element(),
        )
    }

    /// The statements the open SQL preview sheet shows (tests).
    /// The review sheet's notes: triggers fired and rows reached (tests).
    pub fn review_notes(&self) -> Vec<String> {
        self.issuing
            .as_ref()
            .map(|i| Self::effect_notes(i).into_iter().map(|(_, n)| n).collect())
            .unwrap_or_default()
    }

    pub fn confirming(&self) -> Option<Vec<String>> {
        self.sheet
            .as_ref()
            .and_then(Sheet::confirming)
            .map(|c| c.statements.clone())
    }

    pub(super) fn confirm_overlay(
        &self,
        window: &Window,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let c = self.sheet.as_ref().and_then(Sheet::confirming)?;
        if let Some(i) = self.issuing.as_ref().filter(|i| i.job == c.job) {
            return self.review_overlay(c, i, window, p, cx);
        }
        let conn = self
            .ws
            .connections
            .iter()
            .find(|k| {
                k.tabs
                    .iter()
                    .any(|t| matches!(t.activity, Activity::Running { job, .. } if job == c.job))
            })
            .or_else(|| self.ws.current())?;
        let n = c.statements.len();
        let dialog = ConfirmDialog {
            choice: if Self::typed_ok(c, cx) {
                Choice::On
            } else {
                Choice::Off
            },
            destructive: true,
            width: 640.,
            ..ConfirmDialog::new(
                format!("Run on {}?", conn.cfg.name).into(),
                c.note
                    .clone()
                    .unwrap_or_else(|| {
                        format!(
                            "{} · {} · {}",
                            env_label(conn.cfg.env),
                            safe_mode_label(conn.cfg.safe_mode),
                            crate::model::text::plural(n as u64, "statement")
                        )
                    })
                    .into(),
                div()
                    .child(
                        crate::components::code_box(type_scale::CODE, p)
                            .id("confirm-sql")
                            .max_h(window.viewport_size().height * 0.6)
                            .overflow_y_scroll()
                            .p(px(metrics::SPACE[3]))
                            .whitespace_normal()
                            .child(c.statements.join("\n\n")),
                    )
                    .child(
                        div()
                            .mt(px(metrics::SPACE[2]))
                            .text_color(color(p.muted))
                            .child("Nothing is sent until you choose Run."),
                    )
                    .children(c.typed.as_ref().map(|(name, field)| {
                        div()
                            .mt(px(metrics::SPACE[3]))
                            .flex()
                            .flex_col()
                            .gap(px(metrics::SPACE[1]))
                            .child(format!("Type {name} to confirm"))
                            .child(form::field(p).child(Input::new(field).appearance(false)))
                    }))
                    .into_any_element(),
                "Run".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| this.answer(false, window, cx),
                Some(|this, window, cx| this.answer(true, window, cx)),
            )
            .child(dialog.render(&c.focus, p))
            .into_any_element(),
        )
    }
}
