//! Exporting a table or a result to a file.

use super::*;

impl WorkspaceWindow {
    /// Sidebar Export…: the selected table or view, all its rows.
    pub(super) fn export_object(
        &mut self,
        _: &ExportObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(o) = self.selected_object().cloned() else {
            return;
        };
        use rt_core::ObjectKind as K;
        if !matches!(o.kind, K::Table | K::View | K::MaterializedView) {
            return;
        }
        let Some(c) = self.ws.current() else { return };
        let Some(handle) = c.handle() else {
            return;
        };
        let table = c.object_ref(o.schema.as_deref(), &o.name);
        let source = rt_service::Exported::Table(rt_service::Rows {
            table: table.clone(),
            filters: Default::default(),
            sort: Vec::new(),
            key: Vec::new(),
        });
        let all = crate::model::transfer::export::Scope::Table {
            filters: 0,
            sorted_by: None,
        };
        let target = ExportTarget {
            name: o.name.clone(),
            scope: crate::model::transfer::export::scope(&c.cfg.name, &all),
            connection: c.cfg.id,
            connection_name: c.cfg.name.clone(),
            handle,
            source,
            table: Some(table),
            documents: !c.runs_sql(),
        };
        self.open_export(target, window, cx);
    }

    /// ⌘⇧E: what the tab shows. A table tab's rows under its filters and
    /// sort, every page; a SQL tab's shown result, its statement run again.
    pub(super) fn export_shown(&mut self, _: &Export, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let Some(handle) = c.handle() else {
            return;
        };
        let (connection, connection_name) = (c.cfg.id, c.cfg.name.clone());
        let target = if let Some(t) = c.browsing() {
            let (key, table) = (c.table_key(t), c.table_ref(t));
            let Some(tv) = self.tables.get(&key) else {
                return;
            };
            let filters = applied(tv, cx);
            let key_columns = tv.order.clone().unwrap_or_default();
            let what = crate::model::transfer::export::Scope::Table {
                filters: if filters.raw.is_some() {
                    1
                } else {
                    filters.items.len()
                },
                sorted_by: tv.sort.first().map(|k| k.column.clone()),
            };
            ExportTarget {
                name: table.name.clone(),
                scope: crate::model::transfer::export::scope(&connection_name, &what),
                connection,
                connection_name,
                handle,
                source: rt_service::Exported::Table(rt_service::Rows {
                    table: table.clone(),
                    filters,
                    sort: tv.sort.clone(),
                    key: key_columns,
                }),
                table: Some(table),
                documents: !c.runs_sql(),
            }
        } else {
            let Some(out) = self.current_sql().and_then(|t| t.output.as_ref()) else {
                return;
            };
            let Some((i, g)) = out.shown_grid() else {
                return;
            };
            // Only a read that has ended has its statement kept.
            let Some(text) = g.sql.clone() else { return };
            ExportTarget {
                name: format!("Result {}", i + 1),
                scope: crate::model::transfer::export::scope(
                    &connection_name,
                    &crate::model::transfer::export::Scope::Result,
                ),
                connection,
                connection_name,
                handle,
                source: rt_service::Exported::Statement {
                    sql: text,
                    params: Vec::new(),
                },
                table: g.table.clone(),
                documents: !c.runs_sql(),
            }
        };
        self.open_export(target, window, cx);
    }

    pub(super) fn open_export(
        &mut self,
        t: ExportTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A result with no table can't take SQL: CSV instead; documents
        // JSON.
        use crate::model::transfer::export::Kind;
        if self.export_draft.kind == Kind::Sql {
            if t.documents {
                self.export_draft.kind = Kind::Json;
            } else if t.table.is_none() {
                self.export_draft.kind = Kind::Csv;
            }
        }
        let focus = cx.focus_handle();
        let batch = cx.new(|cx| InputState::new(window, cx));
        let text = self.export_draft.batch.clone();
        batch.update(cx, |f, cx| f.set_value(text, window, cx));
        let _typing = cx.subscribe(&batch, |_, _, _: &InputEvent, cx| cx.notify());
        self.open_sheet(
            Sheet::Export(ExportSheet {
                target: t,
                batch,
                focus,
                _typing,
            }),
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn export_choice(
        &mut self,
        a: &ExportChoice,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_draft.choose(&a.0);
        cx.notify();
    }

    /// The open export sheet: its title, scope line, and the format it
    /// would write (`None`: Export… is off) (tests).
    pub fn export_sheet(
        &self,
        cx: &App,
    ) -> Option<(String, String, Option<rt_service::formats::Format>)> {
        let s = self.sheet.as_ref().and_then(Sheet::export_sheet)?;
        let format = self.export_format(s, cx);
        Some((
            format!("Export {}", s.target.name),
            s.target.scope.clone(),
            format,
        ))
    }

    /// What the sheet would write, its batch field as typed; `None`:
    /// Export… is off.
    pub(super) fn export_format(
        &self,
        s: &ExportSheet,
        cx: &App,
    ) -> Option<rt_service::formats::Format> {
        let mut d = self.export_draft.clone();
        d.batch = s.batch.read(cx).value().to_string();
        d.format(s.target.table.as_ref().filter(|_| !s.target.documents))
    }

    /// Closes the sheet, keeping its batch field's text for the next.
    pub(super) fn close_export_sheet(&mut self, cx: &App) -> Option<ExportSheet> {
        let s = take_sheet(&mut self.sheet, Sheet::into_export_sheet)?;
        self.export_draft.batch = s.batch.read(cx).value().to_string();
        Some(s)
    }

    /// Types into the sheet's Rows per INSERT field (tests).
    pub fn type_export_batch(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.sheet.as_ref().and_then(Sheet::export_sheet) {
            s.batch
                .update(cx, |f, cx| f.set_value(text.to_string(), window, cx));
        }
        cx.notify();
    }

    /// Export…: the save panel, then the export to the file chosen.
    pub(super) fn choose_export_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.sheet.as_ref().and_then(Sheet::export_sheet) else {
            return;
        };
        if self.export_format(s, cx).is_none() {
            return;
        }
        let name = self.export_draft.file_name(&s.target.name);
        let dir = self
            .export_dir
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let chosen = cx.prompt_for_new_path(&dir, Some(&name));
        // The sheet the panel was opened for: closed and another opened
        // meanwhile, that one isn't exported.
        let sheet = s.focus.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let same = this
                        .sheet
                        .as_ref()
                        .and_then(Sheet::export_sheet)
                        .is_some_and(|s| s.focus == sheet);
                    if same {
                        this.export_to(path, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// The open sheet's export, written to `path` (the save panel's
    /// choice; tests call it directly).
    pub fn export_to(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(format) = self
            .sheet
            .as_ref()
            .and_then(Sheet::export_sheet)
            .and_then(|s| self.export_format(s, cx))
        else {
            return;
        };
        let Some(s) = self.close_export_sheet(cx) else {
            return;
        };
        self.export_dir = path.parent().map(std::path::Path::to_path_buf);
        self.focus.focus(window, cx);
        cx.notify();
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let job = b
            .service
            .export_from(s.target.handle, s.target.source, path.clone(), format);
        let events = b.watch(job);
        self.exports.start(
            crate::model::transfer::export::Way::Export,
            s.target.connection,
            s.target.handle,
            job,
            path,
        );
        let (title, connection) = (
            format!("Couldn't export {}", s.target.name),
            s.target.connection_name,
        );
        cx.spawn_in(window, async move |this, cx| {
            let end = crate::backend::follow(&events, |e| match e {
                EventKind::Progress { rows } => {
                    let _ = this.update(cx, |this, cx| {
                        this.exports.progress(job, rows);
                        cx.notify();
                    });
                }
                // A statement the gate asks about (a function call it
                // can't tell is a read).
                EventKind::ConfirmRequired {
                    statements, typed, ..
                } => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.ask(job, statements, typed, None, window, cx)
                    });
                }
                _ => {}
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.asked_job_ended(job, window, cx);
                use crate::model::transfer::export::State as S;
                match end {
                    Ok(()) => this.exports.ended(job, Some(S::Done)),
                    Err(DbError::Cancelled) => this.exports.ended(job, Some(S::Cancelled)),
                    Err(error) => {
                        this.exports.ended(job, None);
                        let failure = Failure::new(title, connection, error, cx);
                        this.raise_failure(failure, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The EXPORT cell of the connection shown (tests): its text.
    pub fn export_cell(&self) -> Option<String> {
        let c = self.ws.current()?;
        let (e, more) = self
            .exports
            .shown(crate::model::transfer::export::Way::Export, c.cfg.id)?;
        Some(match more {
            0 => e.text(),
            n => format!("{} +{n} more", e.text()),
        })
    }

    pub(super) fn cancel_export(
        &mut self,
        _: &CancelExport,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_transfer(crate::model::transfer::export::Way::Export, cx);
    }

    /// The cell's Cancel: the running export or import it shows.
    pub(super) fn cancel_transfer(
        &mut self,
        way: crate::model::transfer::export::Way,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.ws.current() else { return };
        let Some((e, _)) = self.exports.shown(way, c.cfg.id) else {
            return;
        };
        if e.state == crate::model::transfer::export::State::Running
            && let Some(b) = cx.try_global::<Backend>()
        {
            b.service.cancel(e.job);
        }
    }

    pub(super) fn dismiss_export(
        &mut self,
        _: &DismissExport,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = self.ws.current() {
            self.exports
                .dismiss(crate::model::transfer::export::Way::Export, c.cfg.id);
            cx.notify();
        }
    }

    pub(super) fn reveal_export(
        &mut self,
        _: &RevealExport,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.ws.current() else { return };
        if let Some((e, _)) = self
            .exports
            .shown(crate::model::transfer::export::Way::Export, c.cfg.id)
            && e.state == crate::model::transfer::export::State::Done
        {
            cx.reveal_path(&e.path);
        }
    }

    pub(super) fn export_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::model::transfer::export::{Choice as C, Kind};
        let s = self.sheet.as_ref().and_then(Sheet::export_sheet)?;
        let d = &self.export_draft;
        let format = self.export_format(s, cx);
        let choice = |c: C| Some(Box::new(ExportChoice(c)) as Box<dyn Action>);
        let kinds = crate::components::segmented(
            "export-format",
            vec![
                ("CSV", d.kind == Kind::Csv, choice(C::Kind(Kind::Csv))),
                ("JSON", d.kind == Kind::Json, choice(C::Kind(Kind::Json))),
                (
                    "JSON Lines",
                    d.kind == Kind::JsonLines,
                    choice(C::Kind(Kind::JsonLines)),
                ),
                (
                    "SQL",
                    d.kind == Kind::Sql,
                    s.target
                        .table
                        .as_ref()
                        .filter(|_| !s.target.documents)
                        .and_then(|_| choice(C::Kind(Kind::Sql))),
                ),
            ],
            p,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[3]))
            .child(sheet_row("Format", kinds.into_any_element(), p));
        if s.target.table.is_none() && !s.target.documents {
            body = body.child(
                div()
                    .text_color(color(p.muted))
                    .child("SQL needs a table: this result isn't from one table with its key."),
            );
        }
        body = match d.kind {
            Kind::Csv => body.children(csv_option_rows(
                &d.csv,
                "Header row",
                |c| Box::new(ExportChoice(C::Csv(c))),
                p,
            )),
            Kind::Json | Kind::JsonLines => {
                let what = match (d.kind, s.target.documents) {
                    (Kind::Json, false) => {
                        "An array of objects, one per row. Numbers as the server writes them; \
                         binary as base64."
                    }
                    (_, false) => {
                        "One object per line, one per row. Numbers as the server writes them; \
                         binary as base64."
                    }
                    (Kind::Json, true) => {
                        "An array of the documents, each whole, as relaxed Extended JSON \
                         ({\"$oid\": …}, {\"$date\": …})."
                    }
                    (_, true) => {
                        "One document per line, each whole, as relaxed Extended JSON \
                         ({\"$oid\": …}, {\"$date\": …})."
                    }
                };
                body.child(div().text_color(color(p.muted)).child(what))
            }
            Kind::Sql => body
                .child(sheet_row(
                    "Rows per INSERT",
                    form::field(p)
                        .w(px(metrics::BATCH_FIELD))
                        .child(Input::new(&s.batch).appearance(false))
                        .into_any_element(),
                    p,
                ))
                .child(sheet_row(
                    "",
                    form::checkbox("export-create", d.create_table, "Include CREATE TABLE", p)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ExportChoice(C::ToggleCreateTable)), cx)
                        })
                        .into_any_element(),
                    p,
                )),
        };
        let dialog = ConfirmDialog {
            choice: if format.is_some() {
                Choice::On
            } else {
                Choice::Off
            },
            width: 480.,
            ..ConfirmDialog::new(
                format!("Export {}", s.target.name).into(),
                s.target.scope.clone().into(),
                body.into_any_element(),
                "Export…".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| {
                    this.close_export_sheet(cx);
                    this.focus.focus(window, cx);
                    cx.notify();
                },
                Some(|this, window, cx| this.choose_export_file(window, cx)),
            )
            .child(dialog.render(&s.focus, p))
            .into_any_element(),
        )
    }
}

/// A sheet's Field: a 92px `muted` label, right-aligned, then `content`.
pub(super) fn sheet_row(label: &'static str, content: AnyElement, p: &Palette) -> Div {
    form::row(label, 92., content, p)
}

/// The CSV options of the export and import sheets: Delimiter, Quote,
/// NULL as, then the header checkbox (`header` its label). Each choice
/// dispatches `wrap` of it.
pub(super) fn csv_option_rows(
    o: &rt_service::formats::CsvOptions,
    header: &'static str,
    wrap: fn(crate::model::transfer::export::CsvChoice) -> Box<dyn Action>,
    p: &Palette,
) -> Vec<Div> {
    use crate::model::transfer::export::CsvChoice as C;
    let segs = |id: &'static str, items: Vec<(&'static str, bool, C)>| {
        crate::components::segmented(
            id,
            items
                .into_iter()
                .map(|(label, on, c)| (label, on, Some(wrap(c))))
                .collect(),
            p,
        )
        .into_any_element()
    };
    let delimiters = [
        ("Comma", ','),
        ("Semicolon", ';'),
        ("Tab", '\t'),
        ("Pipe", '|'),
    ];
    let backslash = o.null == rt_service::formats::NullAs::BackslashN;
    vec![
        sheet_row(
            "Delimiter",
            segs(
                "csv-delimiter",
                delimiters
                    .into_iter()
                    .map(|(l, c)| (l, o.delimiter == c, C::Delimiter(c)))
                    .collect(),
            ),
            p,
        ),
        sheet_row(
            "Quote",
            segs(
                "csv-quote",
                vec![
                    ("\"", o.quote == '"', C::Quote('"')),
                    ("'", o.quote == '\'', C::Quote('\'')),
                ],
            ),
            p,
        ),
        sheet_row(
            "NULL as",
            segs(
                "csv-null",
                vec![
                    ("Empty", !backslash, C::BackslashN(false)),
                    ("\\N", backslash, C::BackslashN(true)),
                ],
            ),
            p,
        ),
        sheet_row(
            "",
            form::checkbox("csv-header", o.header, header, p)
                .on_click(move |_, window, cx| window.dispatch_action(wrap(C::ToggleHeader), cx))
                .into_any_element(),
            p,
        ),
    ]
}

/// The title block's EXPORT or IMPORT cell: running, the file and its rows
/// so far, and Cancel; done (an export with Show in Finder); cancelled. An
/// ended one has the close control.
pub(super) fn export_cell(
    e: &crate::model::transfer::export::Exporting,
    more: usize,
    p: &Palette,
) -> AnyElement {
    let import = e.way == crate::model::transfer::export::Way::Import;
    let quiet = |id, label, action| crate::components::quiet_button(id, label, action, p);
    let close = div()
        .id("export-close")
        .flex_none()
        .cursor_pointer()
        .child(
            Icon::new(IconName::Close)
                .size_3()
                .text_color(color(p.faint)),
        )
        .on_click(move |_, window, cx| {
            let dismiss: Box<dyn Action> = if import {
                Box::new(DismissImport)
            } else {
                Box::new(DismissExport)
            };
            window.dispatch_action(dismiss, cx)
        });
    let row = div()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[2]))
        .min_w_0();
    let ended = |row: Div| row.child(div().text_color(color(p.muted)).child(e.text()));
    match e.state {
        crate::model::transfer::export::State::Running => row
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font(fonts::mono(FontWeight::NORMAL))
                    .child(e.file()),
            )
            .child(div().flex_none().child(format!("· {}", e.rows_text())))
            .when(more > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(color(p.faint))
                        .child(format!("+{more} more")),
                )
            })
            .child(if import {
                quiet("cancel-import", "Cancel", Box::new(CancelImport))
            } else {
                quiet("cancel-export", "Cancel", Box::new(CancelExport))
            }),
        crate::model::transfer::export::State::Done if import => ended(row).child(close),
        crate::model::transfer::export::State::Done => ended(row)
            .child(quiet(
                "reveal-export",
                "Show in Finder",
                Box::new(RevealExport),
            ))
            .child(close),
        crate::model::transfer::export::State::Cancelled => ended(row).child(close),
    }
    .into_any_element()
}
