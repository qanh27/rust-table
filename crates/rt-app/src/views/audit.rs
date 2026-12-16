//! The Audit Log window (Window › Audit Log): every change the app made, newest
//! first, filtered by connection, source, outcome, period and text; the
//! selected entry's details, its undo SQL (opened in a SQL tab, never run
//! here) and export of what is shown. Read only: entries are written as
//! changes end (`Backend::store_audit`).

use std::path::PathBuf;
use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{AuditEntry, AuditSource, ConnectionId};

use crate::components::{ButtonKind, Segment, button, error_banner, form, segmented, window_title};
use crate::model::audit::{self, Choice, Filters, Outcome, Period};
use crate::shell::actions::{
    AUDIT, AuditChoice, AuditNext, AuditPrevious, CloseAuditLog, CopyUndoSql, ExportAuditCsv,
    ExportAuditJson, OpenUndoSql,
};
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, metrics, type_scale};
use crate::storage::history::History;

const WIDTH: f32 = 1_180.;
const HEIGHT: f32 = 760.;
const LIST: f32 = 520.;

pub struct AuditWindow {
    focus: FocusHandle,
    filters: Filters,
    search: Entity<InputState>,
    entries: Vec<AuditEntry>,
    selected: Option<usize>,
    list: ScrollHandle,
    /// Why the list couldn't be read, or the last action's note.
    error: Option<String>,
    note: Option<String>,
    tz: jiff::tz::TimeZone,
    _subscriptions: Vec<Subscription>,
}

impl AuditWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search statements, tables, connections")
        });
        let subscription = cx.subscribe(&search, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.reload(cx);
            }
        });
        let mut w = AuditWindow {
            focus,
            filters: Filters::default(),
            search,
            entries: Vec::new(),
            selected: None,
            list: ScrollHandle::new(),
            error: None,
            note: None,
            tz: jiff::tz::TimeZone::system(),
            _subscriptions: vec![subscription],
        };
        w.reload(cx);
        w
    }

    /// Only `connection`'s entries (`None`: every connection's).
    pub fn show_connection(
        &mut self,
        connection: Option<(ConnectionId, String)>,
        cx: &mut Context<Self>,
    ) {
        self.filters.stored.connection = connection.as_ref().map(|c| c.0);
        self.filters.connection_name = connection.map(|c| c.1);
        self.reload(cx);
    }

    /// Reads the entries again (the filters changed, or new ones came).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.filters.stored.text = self.search.read(cx).value().to_string();
        let Some(h) = cx.try_global::<History>() else {
            self.error = Some(
                "The audit log is unavailable: the app's history file couldn't be opened.".into(),
            );
            cx.notify();
            return;
        };
        match h.audit(&self.filters.stored) {
            Ok(found) => {
                self.entries = found.into_iter().map(|(_, e)| e).collect();
                self.error = None;
            }
            Err(e) => self.error = Some(format!("The audit log couldn't be read: {e}")),
        }
        self.selected = (!self.entries.is_empty()).then_some(0);
        cx.notify();
    }

    /// The entries shown (tests).
    pub fn entries(&self) -> &[AuditEntry] {
        &self.entries
    }

    pub fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.entries.len() {
            self.selected = Some(i);
            self.list.scroll_to_item(i);
            cx.notify();
        }
    }

    pub fn choose(&mut self, c: &AuditChoice, _: &mut Window, cx: &mut Context<Self>) {
        self.filters.apply(c.0, SystemTime::now());
        self.reload(cx);
    }

    fn previous(&mut self, _: &AuditPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.selected.and_then(|i| i.checked_sub(1)) {
            self.select(i, cx);
        }
    }

    fn next(&mut self, _: &AuditNext, _: &mut Window, cx: &mut Context<Self>) {
        let i = self.selected.map_or(0, |i| i + 1);
        self.select(i, cx);
    }

    fn chosen(&self) -> Option<&AuditEntry> {
        self.entries.get(self.selected?)
    }

    fn undo_text(&self) -> Option<String> {
        let e = self.chosen()?;
        (!e.undo.is_empty()).then(|| {
            let mut text = format!(
                "-- Undo of a revision on {} at {}.\n\
                 -- Each statement changes its row only if it still holds what the\n\
                 -- revision wrote. Review before running.\n",
                e.table.as_ref().map_or("?", |t| t.name.as_str()),
                audit::time_text(e.started, &self.tz)
            );
            for s in &e.undo {
                text.push_str(s);
                text.push_str(";\n");
            }
            text
        })
    }

    fn copy_undo(&mut self, _: &CopyUndoSql, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.undo_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.note = Some("Undo SQL copied.".into());
            cx.notify();
        }
    }

    fn open_undo(&mut self, _: &OpenUndoSql, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(text), Some(e)) = (self.undo_text(), self.chosen()) else {
            return;
        };
        let (id, name) = (e.connection, e.connection_name.clone());
        self.note = Some(if super::open_sql_on(id, "Undo", &text, cx) {
            format!("Undo SQL opened in a new SQL tab of {name}.")
        } else {
            format!("Connect to {name} first: the undo SQL opens in one of its tabs.")
        });
        cx.notify();
    }

    fn export_json(&mut self, _: &ExportAuditJson, window: &mut Window, cx: &mut Context<Self>) {
        self.export(true, window, cx);
    }

    fn export_csv(&mut self, _: &ExportAuditCsv, window: &mut Window, cx: &mut Context<Self>) {
        self.export(false, window, cx);
    }

    fn export(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let name = if json {
            "audit-log.jsonl"
        } else {
            "audit-log.csv"
        };
        let chosen = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                let _ = this.update(cx, |this, cx| this.export_to(&path, json, cx));
            }
        })
        .detach();
    }

    /// Writes the entries shown to `path`: JSON lines, or CSV.
    pub fn export_to(&mut self, path: &std::path::Path, json: bool, cx: &mut Context<Self>) {
        let text = if json {
            audit::json_lines(&self.entries).map_err(|e| e.to_string())
        } else {
            audit::csv(&self.entries, &self.tz).map_err(|e| e.to_string())
        };
        let written = text.and_then(|t| std::fs::write(path, t).map_err(|e| e.to_string()));
        self.note = Some(match written {
            Ok(()) => format!(
                "Exported {} to {}.",
                crate::model::text::plural(self.entries.len() as u64, "entry"),
                path.display()
            ),
            Err(e) => format!("The export failed: {e}"),
        });
        cx.notify();
    }

    fn close(&mut self, _: &CloseAuditLog, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn filter_bar(&self, p: &Palette) -> Div {
        let f = &self.filters;
        let seg = |label: &'static str, on: bool, c: Choice| -> Segment {
            (label, on, Some(Box::new(AuditChoice(c))))
        };
        let mut sources = vec![seg("All", f.stored.source.is_none(), Choice::Source(None))];
        sources.extend(AuditSource::ALL.into_iter().map(|s| {
            seg(
                s.label(),
                f.stored.source == Some(s),
                Choice::Source(Some(s)),
            )
        }));
        let mut outcomes = vec![seg("Any", f.outcome.is_none(), Choice::Outcome(None))];
        outcomes.extend(
            Outcome::ALL
                .into_iter()
                .map(|o| seg(o.label(), f.outcome == Some(o), Choice::Outcome(Some(o)))),
        );
        let periods = Period::ALL
            .into_iter()
            .map(|x| seg(x.label(), f.period == x, Choice::Period(x)))
            .collect();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[2]))
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[3]))
            .border_b_1()
            .border_color(color(p.rule))
            .bg(color(p.ground))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[3]))
                    .child(
                        div().flex_1().child(
                            form::field(p)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size_3p5()
                                        .text_color(color(p.muted)),
                                )
                                .child(Input::new(&self.search).appearance(false)),
                        ),
                    )
                    .children(f.connection_name.as_ref().map(|name| {
                        button(
                            "audit-all-connections",
                            format!("Only {name} ×"),
                            None,
                            ButtonKind::Normal,
                            Box::new(AuditChoice(Choice::AllConnections)),
                            p,
                        )
                    }))
                    .child(segmented("audit-period", periods, p)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[3]))
                    .child(segmented("audit-source", sources, p))
                    .child(segmented("audit-outcome", outcomes, p)),
            )
    }

    fn list_view(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div()
            .id("audit-list")
            .track_scroll(&self.list)
            .flex_none()
            .w(px(LIST))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(color(p.rule));
        if self.entries.is_empty() {
            return list
                .child(
                    div()
                        .p(px(metrics::SPACE[5]))
                        .text_color(color(p.muted))
                        .child("No changes match. Every change the app makes is recorded here: revisions, writes from SQL tabs, truncates, drops and imports."),
                )
                .into_any_element();
        }
        for (i, e) in self.entries.iter().enumerate() {
            let r = audit::row(e, &self.tz);
            let on = self.selected == Some(i);
            list = list.child(
                div()
                    .id(("audit-row", i))
                    .px(px(metrics::SPACE[5]))
                    .py(px(metrics::SPACE[2]))
                    .border_b_1()
                    .border_color(color(p.rule))
                    .cursor_pointer()
                    .when(on, |d| d.bg(color(p.sel)))
                    .hover(|s| s.bg(color(p.sel)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                    .child(
                        div()
                            .flex()
                            .gap(px(metrics::SPACE[2]))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font(fonts::ui(FontWeight::BOLD))
                                    .child(r.what),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(color(if r.failed { p.err } else { p.muted }))
                                    .child(r.result),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(metrics::SPACE[2]))
                            .text_color(color(p.muted))
                            .child(div().flex_none().child(r.when))
                            .child(div().min_w_0().truncate().child(r.place)),
                    ),
            );
        }
        list.into_any_element()
    }

    fn details(&self, p: &Palette) -> AnyElement {
        let mut col = div()
            .id("audit-details")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p(px(metrics::SPACE[5]))
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[2]));
        let Some(e) = self.chosen() else {
            return col.into_any_element();
        };
        let r = audit::row(e, &self.tz);
        col = col.child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::PANEL_TITLE))
                .child(r.what),
        );
        for (label, value) in audit::facts(e, &self.tz) {
            col = col.child(form::row(
                label,
                120.,
                div().child(value).into_any_element(),
                p,
            ));
        }
        col = col.child(crate::components::group_label(
            "Statements",
            Some(e.statements.len()),
            p,
        ));
        for s in &e.statements {
            col = col.child(
                crate::components::code_box(type_scale::CODE_DDL, p)
                    .p(px(metrics::SPACE[2]))
                    .child(s.sql.clone()),
            );
            let note = audit::statement_note(s);
            if !note.is_empty() {
                col = col.child(div().text_color(color(p.muted)).child(note));
            }
        }
        if e.more > 0 {
            col = col.child(div().text_color(color(p.muted)).child(format!(
                "and {} more",
                crate::model::text::plural(e.more, "statement")
            )));
        }
        if !e.undo.is_empty() {
            col = col
                .child(crate::components::group_label("Undo", None, p))
                .child(
                    div()
                        .text_color(color(p.muted))
                        .child("Puts the old values back, row by row, only where the row still holds what this change wrote."),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(metrics::SPACE[2]))
                        .child(button(
                            "audit-open-undo",
                            "Open undo SQL",
                            Some(IconName::FileCode),
                            ButtonKind::Normal,
                            Box::new(OpenUndoSql),
                            p,
                        ))
                        .child(button(
                            "audit-copy-undo",
                            "Copy",
                            Some(IconName::Copy),
                            ButtonKind::Ghost,
                            Box::new(CopyUndoSql),
                            p,
                        )),
                );
        } else if e.source == AuditSource::Revision && !e.values_kept {
            col = col.child(div().text_color(color(p.muted)).child(
                "No undo: this connection doesn't keep values in the audit log (the connection form's Keep values).",
            ));
        }
        col.into_any_element()
    }
}

impl Render for AuditWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        let failed = cx
            .try_global::<crate::backend::Backend>()
            .and_then(|b| b.audit_failed.borrow().clone());
        let count = crate::model::text::plural(self.entries.len() as u64, "change");
        div()
            .key_context(AUDIT)
            .track_focus(&self.focus)
            .on_any_mouse_down(super::blank_click_keeps_focus(&self.focus))
            .on_action(cx.listener(Self::choose))
            .on_action(cx.listener(Self::previous))
            .on_action(cx.listener(Self::next))
            .on_action(cx.listener(Self::copy_undo))
            .on_action(cx.listener(Self::open_undo))
            .on_action(cx.listener(Self::export_json))
            .on_action(cx.listener(Self::export_csv))
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .text_color(color(p.ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .child(window_title("Audit Log", p))
            .children(failed.map(|f| error_banner("A change wasn't recorded.", f, p)))
            .children(
                self.error
                    .clone()
                    .map(|e| error_banner("The audit log couldn't be read.", e, p)),
            )
            .child(self.filter_bar(p))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.list_view(p, cx))
                    .child(self.details(p)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[3]))
                    .px(px(metrics::SPACE[5]))
                    .py(px(metrics::SPACE[3]))
                    .border_t_1()
                    .border_color(color(p.rule))
                    .bg(color(p.ground))
                    .child(div().text_color(color(p.muted)).child(count))
                    .children(
                        self.note
                            .clone()
                            .map(|n| div().text_color(color(p.muted)).child(n)),
                    )
                    .child(div().flex_1())
                    .child(button(
                        "audit-export-json",
                        "Export JSON lines…",
                        None,
                        ButtonKind::Normal,
                        Box::new(ExportAuditJson),
                        p,
                    ))
                    .child(button(
                        "audit-export-csv",
                        "Export CSV…",
                        None,
                        ButtonKind::Normal,
                        Box::new(ExportAuditCsv),
                        p,
                    )),
            )
    }
}

/// The window's size.
pub fn window_size() -> Size<Pixels> {
    size(px(WIDTH), px(HEIGHT))
}
