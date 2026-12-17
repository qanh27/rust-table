//! Submitting jobs to the service and following their events; the tab clock.

use super::*;

/// Shown with the statement that found its session gone while a
/// transaction was open.
/// The confirmation's line for an EXPLAIN that runs its statement.
pub(crate) const RUNS_TO_TIME: &str = "This runs the statement to time each step of its plan: it takes as long as the statement does, and what it changes stays changed.";

pub(crate) const LOST_TRANSACTION: &str = "The connection was lost with a transaction open: its changes \
     weren't committed. Statements run now aren't in a transaction.";

impl WorkspaceWindow {
    /// `RUNS_TO_TIME` where one of `statements` is an EXPLAIN that runs.
    fn runs_note(&self, id: rt_core::ConnectionId, statements: &[String]) -> Option<String> {
        let d = self
            .ws
            .find(id)
            .and_then(|i| self.ws.connections[i].dialect())?;
        statements
            .iter()
            .any(|s| rt_sql::classify::explain_runs(&d, s))
            .then(|| RUNS_TO_TIME.to_string())
    }

    /// Runs a statement on the current object tab's session, shown in the
    /// title block; `done` gets its first result.
    pub(super) fn query(
        &mut self,
        sql: rt_sql::Sql,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(
            &mut Self,
            Result<Fetched, DbError>,
            // `None`: cancelled at its confirmation sheet, never sent.
            Option<Duration>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        self.query_with(sql, None, window, cx, done);
    }

    /// As `query`, of a read the service builds (`Job::Read`): a table
    /// tab's page or count. Its statement stands for it in the title block.
    pub(super) fn read(
        &mut self,
        read: rt_service::Read,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(
            &mut Self,
            Result<Fetched, DbError>,
            Option<Duration>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        let line = match self.ws.current().map(|c| &c.state) {
            Some(State::Connected { server, .. }) => read
                .statement(server)
                .map(|s| crate::model::text::one_line(&s.text()))
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.submit_job(Job::Read(read), line, None, window, cx, done);
    }

    /// As `query`; with `stream`, a SQL tab's run: the job pauses
    /// after `cap` rows, and its results go to the stream as they come
    /// rather than into the `Fetched` handed to `done`.
    pub(super) fn query_with(
        &mut self,
        sql: rt_sql::Sql,
        stream: Option<(u64, Stream)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(
            &mut Self,
            Result<Fetched, DbError>,
            // `None`: cancelled at its confirmation sheet, never sent.
            Option<Duration>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        let line = crate::model::text::one_line(&sql.text);
        let job = Job::Query {
            sql: sql.text,
            params: sql.params,
        };
        self.submit_job(job, line, stream, window, cx, done);
    }

    /// Runs `job` on the current tab's session, `line` standing for it in
    /// the title block; its id, when it was sent.
    pub(super) fn submit_job(
        &mut self,
        job: Job,
        line: String,
        stream: Option<(u64, Stream)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(
            &mut Self,
            Result<Fetched, DbError>,
            // `None`: cancelled at its confirmation sheet, never sent.
            Option<Duration>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) -> Option<rt_service::JobId> {
        let backend = cx.try_global::<Backend>()?;
        let service = backend.service.clone();
        let switched = self
            .ws
            .active
            .and_then(|i| self.ws.switched_database(i))
            .map(str::to_string);
        let conn = self.ws.current_mut()?;
        let t = conn.active_tab.filter(|&t| t < conn.tabs.len());
        let (State::Connected { handle, .. }, Some(t)) = (&conn.state, t) else {
            return None;
        };
        let handle = *handle;
        let session = match conn.tabs[t].session {
            Some(s) => s,
            None => {
                let s = service.open_session(handle);
                conn.tabs[t].session = Some(s);
                // Queued first: a new session runs on the database ⌘K
                // chose, not the profile's.
                if let Some(db) = switched {
                    service.submit(s, Job::UseDatabase(db));
                }
                s
            }
        };
        let (job, mut stream) = match stream {
            Some((cap, s)) => (service.submit_capped(session, job, cap), Some(s)),
            None => (service.submit(session, job), None),
        };
        let events = cx.global::<Backend>().watch(job);
        let id = conn.cfg.id;
        let started = Instant::now();
        conn.tabs[t].activity = Activity::Running {
            job,
            sql: line.clone(),
            phase: Phase::Running { since: started },
        };
        self.tick(window, cx);
        let keep = stream.is_none();
        cx.spawn_in(window, async move |this, cx| {
            // A statement changed the schema: the list is read again once
            // the job ends, not once per statement of a script.
            let schema = std::cell::Cell::new(false);
            let result = fetch_events(&events, keep, |e| {
                let _ = this.update_in(cx, |this, window, cx| match e {
                    EventKind::ConfirmRequired {
                        statements,
                        typed,
                        note,
                    } => {
                        let note = note.or_else(|| this.runs_note(id, &statements));
                        this.ask(job, statements, typed, note, window, cx)
                    }
                    // The tab's session just opened (its first run): the
                    // statement's time starts now, not with the connect.
                    EventKind::Connected(_) => {
                        if let Some(p @ Phase::Running { .. }) = this.phase(job) {
                            *p = Phase::Running {
                                since: Instant::now(),
                            };
                        }
                    }
                    EventKind::TxState { open } => this.tx_state(session, open),
                    // The session is gone, and an open transaction with it:
                    // the next statement would run outside it.
                    EventKind::Disconnected { in_transaction } => {
                        this.tx_state(session, false);
                        if in_transaction && let Some(s) = stream.as_mut() {
                            s(this, EventKind::Notice(LOST_TRANSACTION.into()), window, cx);
                        }
                    }
                    EventKind::SchemaChanged => schema.set(true),
                    EventKind::CommitStopped { statement } => {
                        if let Some(i) = this.issuing.as_mut().filter(|i| i.job == job) {
                            i.stopped = statement;
                        }
                    }
                    e => {
                        if let EventKind::Paused { rows } = e {
                            this.paused(id, job, Some(rows));
                        }
                        if let Some(s) = stream.as_mut() {
                            s(this, e, window, cx);
                        }
                    }
                });
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The job ended while asked (its tab or connection closed).
                this.asked_job_ended(job, window, cx);
                let mut took = started.elapsed();
                let mut asked = false;
                // A job dropped for a newer one (a run paused at the row cap)
                // leaves that one's state alone.
                let tab = this
                    .ws
                    .find(id)
                    .and_then(|i| this.ws.connections[i].running_tab(job));
                if let Some(tab) = tab {
                    // The tab's clock skips the time a confirmation sheet
                    // waited and the connect (`Phase`).
                    if let Activity::Running { phase, .. } = &tab.activity {
                        took = phase.elapsed();
                        asked = matches!(phase, Phase::Asking);
                    }
                    tab.activity = match &result {
                        Ok(_) => Activity::Done { sql: line, took },
                        Err(DbError::Cancelled) => Activity::Cancelled {
                            took: (!asked).then_some(took),
                        },
                        // A statement's class ("The statement timed out."),
                        // as its banner says it.
                        Err(e) => Activity::Failed {
                            title: connect_result::statement_failed(e).0,
                        },
                    };
                }
                if !this.any_running() {
                    this._ticker = None;
                }
                // Our own DDL (CREATE, ALTER, DROP…) listed nothing new
                // until ⌘R.
                if schema.get() {
                    this.schema_changed(id, cx);
                }
                done(this, result, (!asked).then_some(took), window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        Some(job)
    }

    /// The phase of `job`, when a tab runs it (an export or import has
    /// none).
    pub(super) fn phase(&mut self, job: rt_service::JobId) -> Option<&mut Phase> {
        self.ws
            .connections
            .iter_mut()
            .find_map(|c| c.running_tab(job))
            .and_then(|t| match &mut t.activity {
                Activity::Running { phase, .. } => Some(phase),
                _ => None,
            })
    }

    /// Whether a tab of this window has a job reading (not paused).
    pub(super) fn any_running(&self) -> bool {
        self.ws.connections.iter().flat_map(|c| &c.tabs).any(|t| {
            matches!(
                t.activity,
                Activity::Running {
                    phase: Phase::Running { .. },
                    ..
                }
            )
        })
    }

    /// Repaints the title block's clock while a query runs.
    pub(super) fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    /// Marks `job` on connection `id` as paused at the row cap after `rows`
    /// (`None`: reading again).
    pub(super) fn paused(&mut self, id: ConnectionId, job: rt_service::JobId, rows: Option<u64>) {
        let Some(i) = self.ws.find(id) else { return };
        if let Some(t) = self.ws.connections[i].running_tab(job)
            && let Activity::Running { phase, .. } = &mut t.activity
            && let Phase::Running { since } | Phase::Paused { since, .. } = *phase
        {
            *phase = match rows {
                Some(rows) => Phase::Paused { since, rows },
                None => Phase::Running { since },
            };
            if rows.is_some() && !self.any_running() {
                // Nothing runs while paused: no clock.
                self._ticker = None;
            }
        }
    }

    pub(super) fn load_more_rows(
        &mut self,
        _: &LoadMoreRows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cap = crate::storage::settings::current(cx).row_cap;
        self.resume(cap, window, cx);
    }

    pub(super) fn load_all_rows(
        &mut self,
        _: &LoadAllRows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resume(u64::MAX, window, cx);
    }

    /// The current connection's run paused at the row cap reads `rows` more.
    pub(super) fn resume(&mut self, rows: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let Activity::Running {
            job,
            phase: Phase::Paused { .. },
            ..
        } = *c.activity()
        else {
            return;
        };
        let id = c.cfg.id;
        if let Some(b) = cx.try_global::<Backend>() {
            b.service.more(job, rows);
        }
        self.paused(id, job, None);
        self.tick(window, cx);
        cx.notify();
    }

    /// Runs a statement the user typed on the current tab's session.
    pub fn run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query(
            rt_sql::Sql::new(sql, Vec::new()),
            window,
            cx,
            |_, _, _, _, _| {},
        );
    }
}
