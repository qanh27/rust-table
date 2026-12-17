//! Importing a file into a table.

use super::*;

impl WorkspaceWindow {
    /// Sidebar Import CSV…: the open panel, then the sheet for the table
    /// selected when it was asked for.
    pub(super) fn import_object(
        &mut self,
        _: &ImportCsv,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(o) = self
            .selected_object()
            .filter(|o| o.kind == rt_core::ObjectKind::Table)
            .cloned()
        else {
            return;
        };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ =
                    this.update_in(cx, |this, window, cx| this.open_import(o, path, window, cx));
            }
        })
        .detach();
    }

    /// The import sheet for the sidebar's selected table, reading `path`
    /// (what follows the open panel; tests call it directly).
    pub fn import_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(o) = self
            .selected_object()
            .filter(|o| o.kind == rt_core::ObjectKind::Table)
            .cloned()
        {
            self.open_import(o, path, window, cx);
        }
    }

    pub(super) fn open_import(
        &mut self,
        o: DbObject,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.ws.current() else { return };
        let State::Connected { handle, .. } = c.state else {
            return;
        };
        let table = c.object_ref(o.schema.as_deref(), &o.name);
        let key = c.object_key(o.schema.as_deref(), &o.name);
        // A collection takes the file's documents as they are: no columns
        // to map, no sheet; the service asks as for any import.
        if !c.runs_sql() {
            let Some(b) = cx.try_global::<Backend>() else {
                return;
            };
            let plan = rt_service::import::DocPlan {
                collection: table,
                path: path.clone(),
            };
            let job = b.service.import_documents(handle, plan);
            let s = Following {
                job,
                handle,
                connection: c.cfg.id,
                connection_name: c.cfg.name.clone(),
                path,
                name: o.name.clone(),
                key,
                batches: false,
                documents: true,
            };
            self.follow_import(s, window, cx);
            return;
        }
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        let (id, connection_name) = (c.cfg.id, c.cfg.name.clone());
        let focus = cx.focus_handle();
        let opened = self.open_sheet(
            Sheet::Import(ImportSheet {
                table: table.clone(),
                key,
                name: o.name.clone(),
                connection: id,
                connection_name,
                handle,
                path,
                size,
                columns: None,
                read: None,
                reading: 0,
                mapping: Vec::new(),
                open: None,
                grid: None,
                focus,
            }),
            window,
            cx,
        );
        if !opened {
            return;
        }
        if let Some(b) = cx.try_global::<Backend>() {
            // This sheet, not one opened since.
            let sheet = focus_of(&self.sheet);
            let events = b.load(handle, CatalogRequest::Table(table));
            cx.spawn_in(window, async move |this, cx| {
                let columns = table_schema(&events)
                    .await
                    .map(|s| s.columns.clone())
                    .map_err(|e| error_text(&e));
                let _ = this.update_in(cx, |this, window, cx| {
                    // Only the sheet they were read for: closed and opened
                    // on another table since, that one waits for its own.
                    if let Some(s) = this
                        .sheet
                        .as_mut()
                        .and_then(Sheet::import_sheet_mut)
                        .filter(|s| Some(&s.focus) == sheet.as_ref())
                    {
                        s.columns = Some(columns);
                    }
                    this.import_mapped(window, cx);
                });
            })
            .detach();
        }
        self.read_import(window, cx);
        cx.notify();
    }

    /// Reads the sheet's file again with the options shown (its preview).
    pub(super) fn read_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.sheet.as_mut().and_then(Sheet::import_sheet_mut) else {
            return;
        };
        s.read = None;
        s.grid = None;
        s.reading += 1;
        let (reading, path, csv) = (s.reading, s.path.clone(), self.import_draft.csv.clone());
        // `reading` counts per sheet: a closed sheet's late read would
        // match a new one's.
        let sheet = s.focus.clone();
        let read = cx.background_spawn(async move {
            let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            rt_service::import::preview(std::io::BufReader::new(file), &csv)
                .map_err(|e| e.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // A later read (options changed meanwhile) wins.
                match this.sheet.as_mut().and_then(Sheet::import_sheet_mut) {
                    Some(s) if s.reading == reading && s.focus == sheet => s.read = Some(read),
                    _ => return,
                }
                this.import_mapped(window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// With the columns and the file both read: each column's file column,
    /// by name (or position), and the preview.
    pub(super) fn import_mapped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let header = self.import_draft.csv.header;
        let Some(s) = self.sheet.as_mut().and_then(Sheet::import_sheet_mut) else {
            return;
        };
        if let (Some(Ok(columns)), Some(Ok(p))) = (&s.columns, &s.read) {
            s.mapping = rt_service::import::auto_map(columns, &p.columns, header);
        }
        self.import_grid(window, cx);
    }

    pub(super) fn import_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let csv = self.import_draft.csv.clone();
        let Some(s) = self.sheet.as_mut().and_then(Sheet::import_sheet_mut) else {
            return;
        };
        s.grid = match (&s.columns, &s.read) {
            (Some(Ok(columns)), Some(Ok(p))) => {
                let data =
                    crate::model::transfer::import::preview_grid(p, columns, &s.mapping, &csv);
                Some(DataGrid::state(data, Default::default(), None, window, cx))
            }
            _ => None,
        };
        cx.notify();
    }

    pub(super) fn import_choice(
        &mut self,
        a: &ImportChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.import_draft.choose(&a.0) {
            self.read_import(window, cx);
        }
        cx.notify();
    }

    /// Column `column` of the table takes the file's column `file`
    /// (`None`: Skip).
    pub fn map_import_column(
        &mut self,
        column: usize,
        file: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.sheet.as_mut().and_then(Sheet::import_sheet_mut)
            && let Some(m) = s.mapping.get_mut(column)
        {
            *m = file;
            s.open = None;
        }
        self.import_grid(window, cx);
    }

    /// What Import would run; `None`: it is unavailable.
    pub(super) fn import_plan(&self) -> Option<rt_service::import::Plan> {
        let s = self.sheet.as_ref().and_then(Sheet::import_sheet)?;
        let (Some(Ok(columns)), Some(Ok(p))) = (&s.columns, &s.read) else {
            return None;
        };
        if p.rows.is_empty() {
            return None;
        }
        self.import_draft
            .plan(&s.table, columns, &s.mapping, s.path.clone())
    }

    /// The open import sheet as it reads (tests).
    pub fn import_sheet(&self) -> Option<ImportShown> {
        let s = self.sheet.as_ref().and_then(Sheet::import_sheet)?;
        let header = self.import_draft.csv.header;
        let (lines, summary) = match (&s.columns, &s.read) {
            (Some(Ok(columns)), Some(Ok(p))) => (
                columns
                    .iter()
                    .zip(&s.mapping)
                    .map(|(c, m)| (c.name.clone(), mapping_label(c, *m, p, header)))
                    .collect(),
                Some(crate::model::transfer::import::mapped_line(
                    s.mapping.iter().flatten().count(),
                    columns.len(),
                )),
            ),
            _ => (Vec::new(), None),
        };
        let read = s.read.as_ref().and_then(|r| r.as_ref().ok());
        Some(ImportShown {
            title: format!("Import into {}", s.name),
            scope: self.import_scope(s),
            lines,
            summary,
            rows: read.map(|p| p.rows.len()),
            misfit: read.and_then(crate::model::transfer::import::misfit_line),
            empty: read.and_then(crate::model::transfer::import::empty_line),
            error: import_unreadable(s).map(|(t, r)| format!("{t}: {r}")),
            can_import: self.import_plan().is_some(),
        })
    }

    pub(super) fn import_scope(&self, s: &ImportSheet) -> String {
        format!(
            "{} · {} · {}",
            s.connection_name,
            file_name(&s.path),
            crate::model::transfer::import::size_text(s.size)
        )
    }

    /// Import: the service's import job, then the IMPORT cell follows it.
    pub(super) fn start_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.import_plan() else {
            return;
        };
        let Some(s) = take_sheet(&mut self.sheet, Sheet::into_import_sheet) else {
            return;
        };
        self.focus.focus(window, cx);
        cx.notify();
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let job = b.service.import(s.handle, plan);
        let f = Following {
            job,
            handle: s.handle,
            connection: s.connection,
            connection_name: s.connection_name,
            path: s.path,
            name: s.name,
            key: s.key,
            batches: self.import_draft.batches,
            documents: false,
        };
        self.follow_import(f, window, cx);
    }

    /// An import's events: its count, its confirmation, its progress in
    /// the title block, then how it ended (a failure raised with the row
    /// it stopped at) and its table's page read again.
    pub(super) fn follow_import(
        &mut self,
        f: Following,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let job = f.job;
        let events = b.watch(job);
        let way = crate::model::transfer::export::Way::Import;
        self.exports.start(way, f.connection, f.handle, job, f.path);
        let (batches, documents) = (f.batches, f.documents);
        let title = format!("Couldn't import into {}", f.name);
        let (connection, name, key) = (f.connection_name, f.name, f.key);
        cx.spawn_in(window, async move |this, cx| {
            let (mut counted, mut stopped) = (0, None);
            let end = crate::backend::follow(&events, |e| match e {
                EventKind::Counted { rows } => counted = rows,
                EventKind::ConfirmRequired {
                    statements, typed, ..
                } => {
                    let note = if documents {
                        crate::model::transfer::import::documents_note(counted, &name)
                    } else {
                        crate::model::transfer::import::confirm_note(counted, &name, batches)
                    };
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.ask(job, statements, typed, Some(note), window, cx);
                    });
                }
                EventKind::Progress { rows } => {
                    let _ = this.update(cx, |this, cx| {
                        this.exports.progress(job, rows);
                        cx.notify();
                    });
                }
                EventKind::Imported { skipped, .. } => {
                    let _ = this.update(cx, |this, _| this.exports.counts(job, skipped, 0));
                }
                EventKind::ImportStopped { row, kept } => {
                    stopped = Some((row, kept));
                    let _ = this.update(cx, |this, _| this.exports.counts(job, 0, kept));
                }
                _ => {}
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.asked_job_ended(job, window, cx);
                use crate::model::transfer::export::State as S;
                let kept = stopped.map_or(0, |(_, kept)| kept);
                match (end, stopped) {
                    (Ok(()), _) => this.exports.ended(job, Some(S::Done)),
                    // Not run: the confirmation's Cancel.
                    (Err(DbError::Cancelled), None) => this.exports.ended(job, None),
                    (Err(DbError::Cancelled), Some(_)) => {
                        this.exports.ended(job, Some(S::Cancelled))
                    }
                    (Err(error), stopped) => {
                        this.exports.ended(job, None);
                        let (row, after) = match stopped {
                            // Saved or not isn't known: no row, and no
                            // "Nothing was imported."
                            Some((_, kept)) if error == DbError::CommitUnknown => {
                                (None, crate::model::transfer::import::commit_unknown(kept))
                            }
                            Some((row, kept)) => {
                                let (row, after) =
                                    crate::model::transfer::import::stopped(row, kept);
                                // A misfit's message names its row already.
                                let named = error_text(&error).starts_with("Row ");
                                ((!named).then_some(row), Some(after))
                            }
                            None => (None, None),
                        };
                        let failure = Failure {
                            row,
                            after,
                            ..Failure::new(title, connection, error, cx)
                        };
                        this.raise_failure(failure, window, cx);
                    }
                }
                // What went in shows: its open tab reads its page again.
                if stopped.is_none() || kept > 0 {
                    this.reload_table(&key, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The table page `key`, if open, read again where it is.
    pub(super) fn reload_table(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.tables.get(key).map(|tv| tv.pager.page) {
            self.load_page(key, page, window, cx);
        }
    }

    /// The IMPORT cell of the connection shown (tests): its text.
    pub fn import_cell(&self) -> Option<String> {
        let c = self.ws.current()?;
        let (e, _) = self
            .exports
            .shown(crate::model::transfer::export::Way::Import, c.cfg.id)?;
        Some(e.text())
    }

    /// Closes the import sheet unrun (its Cancel; tests call it directly).
    pub fn close_import_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        close_sheet(self, Sheet::into_import_sheet, window, cx);
    }

    pub(super) fn cancel_import(
        &mut self,
        _: &CancelImport,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_transfer(crate::model::transfer::export::Way::Import, cx);
    }

    pub(super) fn dismiss_import(
        &mut self,
        _: &DismissImport,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = self.ws.current() {
            self.exports
                .dismiss(crate::model::transfer::export::Way::Import, c.cfg.id);
            cx.notify();
        }
    }

    pub(super) fn import_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::model::transfer::import::Choice as C;
        let s = self.sheet.as_ref().and_then(Sheet::import_sheet)?;
        let d = &self.import_draft;
        let mut body =
            div()
                .flex()
                .flex_col()
                .gap(px(metrics::SPACE[3]))
                .children(csv_option_rows(
                    &d.csv,
                    "First row is the header",
                    |c| Box::new(ImportChoice(C::Csv(c))),
                    p,
                ));
        let alert = |text: SharedString, p: &Palette| {
            div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .text_color(color(p.err))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3p5()
                        .text_color(color(p.err)),
                )
                .child(text)
        };
        if let Some((title, reason)) = import_unreadable(s) {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(metrics::SPACE[0]))
                    .child(alert(title.into(), p).font(fonts::ui(FontWeight::BOLD)))
                    .child(div().text_color(color(p.muted)).child(reason)),
            );
        } else if let (Some(Ok(columns)), Some(Ok(preview))) = (&s.columns, &s.read) {
            let header = d.csv.header;
            let mut lines = div()
                .id("import-columns")
                .flex()
                .flex_col()
                .max_h(px(32. * 7.))
                .overflow_y_scroll();
            for (i, c) in columns.iter().enumerate() {
                let m = s.mapping.get(i).copied().flatten();
                let what: AnyElement = if c.generated {
                    div()
                        .text_color(color(p.faint))
                        .child("generated")
                        .into_any_element()
                } else {
                    let mut choices = vec![popup::Choice::new(
                        div().child("Skip").into_any_element(),
                        m.is_none(),
                        std::rc::Rc::new(move |this: &mut Self, window, cx| {
                            this.map_import_column(i, None, window, cx)
                        }),
                    )];
                    for (f, name) in preview.columns.iter().enumerate() {
                        choices.push(popup::Choice::new(
                            div()
                                .child(crate::model::transfer::import::file_column(f, name, header))
                                .into_any_element(),
                            m == Some(f),
                            std::rc::Rc::new(move |this: &mut Self, window, cx| {
                                this.map_import_column(i, Some(f), window, cx)
                            }),
                        ));
                    }
                    let steps = popup::steps(&choices, cx);
                    let menu = (s.open == Some(i)).then(|| {
                        popup::menu(
                            choices,
                            |this: &mut Self| {
                                if let Some(s) =
                                    this.sheet.as_mut().and_then(Sheet::import_sheet_mut)
                                {
                                    s.open = None;
                                }
                            },
                            p,
                            cx,
                        )
                    });
                    let current = mapping_label(c, m, preview, header);
                    div()
                        .w(px(metrics::MAPPING_SOURCE))
                        .flex_none()
                        .child(
                            popup::trigger(
                                ("import-map", i),
                                div().truncate().child(current).into_any_element(),
                                p,
                            )
                            .on_key_down(steps)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(s) =
                                    this.sheet.as_mut().and_then(Sheet::import_sheet_mut)
                                {
                                    s.open = if s.open == Some(i) { None } else { Some(i) };
                                }
                                cx.notify();
                            }))
                            .when_some(menu, |d, m| d.child(m)),
                        )
                        .into_any_element()
                };
                lines = lines.child(
                    div()
                        .h(px(metrics::MAPPING_ROW))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(metrics::SPACE[3]))
                        .child(
                            div()
                                .w(px(metrics::MAPPING_TARGET))
                                .flex_none()
                                .flex()
                                .gap(px(metrics::SPACE[1]))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .font(fonts::mono(FontWeight::NORMAL))
                                        .text_color(color(p.ink))
                                        .truncate()
                                        .child(c.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(color(p.faint))
                                        .child(c.ty.engine_name.to_lowercase()),
                                ),
                        )
                        .child(what),
                );
            }
            let mapped = s.mapping.iter().flatten().count();
            body = body
                .child(block_label("Columns", p))
                .child(lines)
                .child(div().text_color(color(p.muted)).child(
                    crate::model::transfer::import::mapped_line(mapped, columns.len()),
                ))
                .child(block_label("Preview · first 100 rows", p))
                .child(
                    div()
                        .h(px(metrics::PREVIEW))
                        .flex()
                        .flex_col()
                        .relative()
                        .border_1()
                        .border_color(color(p.rule))
                        .when_some(s.grid.as_ref(), |d, g| d.child(data_grid::table(g)))
                        .when_some(
                            crate::model::transfer::import::empty_line(preview),
                            |d, line| {
                                // Over the grid's empty body, under its header.
                                d.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .top(px(metrics::GRID_HEADER))
                                        .p(px(metrics::SPACE[3]))
                                        .text_color(color(p.muted))
                                        .child(line),
                                )
                            },
                        ),
                )
                .when_some(
                    crate::model::transfer::import::misfit_line(preview),
                    |d, line| d.child(alert(line.into(), p).h(px(metrics::ROW))),
                );
            let choice = |c: C| Some(Box::new(ImportChoice(c)) as Box<dyn Action>);
            body = body
                .child(sheet_row(
                    "On error",
                    crate::components::segmented(
                        "import-on-error",
                        vec![
                            ("Stop", !d.skip_bad, choice(C::SkipBad(false))),
                            ("Skip the row", d.skip_bad, choice(C::SkipBad(true))),
                        ],
                        p,
                    )
                    .into_any_element(),
                    p,
                ))
                .child(sheet_row(
                    "Transaction",
                    crate::components::segmented(
                        "import-transaction",
                        vec![
                            ("One", !d.batches, choice(C::Batches(false))),
                            ("Batches of 1,000", d.batches, choice(C::Batches(true))),
                        ],
                        p,
                    )
                    .into_any_element(),
                    p,
                ))
                .when(d.batches, |d| {
                    d.child(
                        div()
                            .text_color(color(p.muted))
                            .child("A failure leaves the batches before it in the table."),
                    )
                });
        } else {
            body = body.child(
                div()
                    .text_color(color(p.muted))
                    .child(format!("Reading {}…", file_name(&s.path))),
            );
        }
        let dialog = ConfirmDialog {
            choice: if self.import_plan().is_some() {
                Choice::On
            } else {
                Choice::Off
            },
            width: 760.,
            ..ConfirmDialog::new(
                format!("Import into {}", s.name).into(),
                self.import_scope(s).into(),
                // Taller than a small window: the body scrolls, the footer stays.
                div()
                    .id("import-body")
                    .max_h(px(IMPORT_BODY_MAX))
                    .overflow_y_scroll()
                    .child(body)
                    .into_any_element(),
                "Import".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| this.close_import_sheet(window, cx),
                Some(|this, window, cx| this.start_import(window, cx)),
            )
            .child(dialog.render(&s.focus, p))
            .into_any_element(),
        )
    }
}

/// A block label: 700 at block label size in `faint`, upper case.
fn block_label(text: &str, p: &Palette) -> Div {
    div()
        .font(fonts::ui(FontWeight::BOLD))
        .text_size(px(type_scale::BLOCK_LABEL))
        .text_color(color(p.faint))
        .child(text.to_uppercase())
}

/// A path's file name, for the sheets' lines.
/// The open import sheet's identity.
fn focus_of(sheet: &Option<Sheet>) -> Option<FocusHandle> {
    sheet
        .as_ref()
        .and_then(Sheet::import_sheet)
        .map(|s| s.focus.clone())
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// An error in one line: the class's title, then its hint.
fn error_text(e: &DbError) -> String {
    match connect_result::failed(e) {
        connect_result::Note::Failed { title, hint, .. } if hint.is_empty() => title,
        connect_result::Note::Failed { title, hint, .. } => format!("{title} {hint}"),
        connect_result::Note::Ok(t) => t,
    }
}

/// What an import sheet's column takes, as its popup reads.
fn mapping_label(
    c: &rt_core::Column,
    m: Option<usize>,
    p: &rt_service::import::Preview,
    header: bool,
) -> String {
    if c.generated {
        return "generated".into();
    }
    match m.and_then(|i| Some((i, p.columns.get(i)?))) {
        Some((i, name)) => crate::model::transfer::import::file_column(i, name, header),
        None => "Skip".into(),
    }
}

/// Why the import sheet can't show its columns: a title and the reason.
fn import_unreadable(s: &ImportSheet) -> Option<(String, String)> {
    match (&s.columns, &s.read) {
        (Some(Err(e)), _) => Some((format!("Couldn't read {}'s columns", s.name), e.clone())),
        (_, Some(Err(e))) => Some((format!("Couldn't read {}", file_name(&s.path)), e.clone())),
        _ => None,
    }
}

/// What [`WorkspaceWindow::follow_import`] reports on.
pub(super) struct Following {
    job: rt_service::JobId,
    handle: rt_service::ConnectionHandle,
    connection: rt_core::ConnectionId,
    connection_name: String,
    path: PathBuf,
    /// The table's or collection's name.
    name: String,
    /// Its table page's key.
    key: String,
    /// Committed in batches, for the confirmation's note.
    batches: bool,
    /// Documents into a collection: no transaction.
    documents: bool,
}
