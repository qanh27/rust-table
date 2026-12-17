//! The row detail and query log panels.

use super::*;

impl WorkspaceWindow {
    pub(super) fn toggle_row_detail(
        &mut self,
        _: &ToggleRowDetail,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.detail = !self.detail;
        self.refresh_referenced(cx);
        cx.notify();
    }

    pub(super) fn toggle_query_log(
        &mut self,
        _: &ToggleQueryLog,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.log = match self.log {
            Some(_) => None,
            None => Some(LogPanel {
                lines: Vec::new(),
                seen: 0,
                app: true,
                selected: None,
                tz: jiff::tz::TimeZone::system(),
                list: UniformListScrollHandle::new(),
            }),
        };
        self.read_log(cx);
        cx.notify();
    }

    pub(super) fn toggle_app_statements(
        &mut self,
        _: &ToggleAppStatements,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(l) = &mut self.log {
            l.app = !l.app;
        }
        cx.notify();
    }

    pub(super) fn copy_log_statement(
        &mut self,
        _: &CopyLogStatement,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(l) = &self.log else { return };
        if let Some(line) = l.lines.iter().find(|line| Some(line.seq) == l.selected) {
            cx.write_to_clipboard(ClipboardItem::new_string(line.statement.clone()));
        }
    }

    /// The service's log entries since the last read, of this window's
    /// connections, into the panel.
    pub(super) fn read_log(&mut self, cx: &App) {
        let (Some(l), Some(b)) = (&mut self.log, cx.try_global::<Backend>()) else {
            return;
        };
        for e in b.service.log_since(l.seen) {
            l.seen = e.seq;
            let Some(c) = self
                .ws
                .connections
                .iter()
                .find(|c| c.handle() == Some(e.connection))
            else {
                continue;
            };
            let kind = match &c.state {
                State::Connected { server, .. } => rt_sql::Dialect::for_server(server)
                    .map_or(rt_sql::classify::StatementKind::Unknown, |d| {
                        rt_sql::classify::classify(&d, &e.sql)
                    }),
                _ => rt_sql::classify::StatementKind::Unknown,
            };
            l.lines
                .push(workspace::log_line(&e, kind, &c.cfg.name, &l.tz));
        }
        // The panel keeps the newest lines only.
        if l.lines.len() > LOG_LINES {
            let over = l.lines.len() - LOG_LINES;
            l.lines.drain(..over);
        }
    }

    /// The query log panel's rows as shown (tests): "app" before the app's
    /// own, then the statement on one line and what happened.
    pub fn log_rows(&self) -> Option<Vec<String>> {
        let l = self.log.as_ref()?;
        Some(
            l.shown()
                .into_iter()
                .map(|line| {
                    let app = if line.internal { "app " } else { "" };
                    format!("{app}{} — {}", line.line, line.what)
                })
                .collect(),
        )
    }

    /// Selects the query log's row `i` as shown (tests; a click does it).
    pub fn select_log_row(&mut self, i: usize) {
        if let Some(l) = &mut self.log {
            l.selected = l.shown().get(i).map(|line| line.seq);
        }
    }

    /// The query log panel.
    pub(super) fn query_log(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let l = self.log.as_ref()?;
        let n = l.shown().len();
        let header = div()
            .flex_none()
            .h(px(metrics::LOG_HEADER))
            .px(px(metrics::SPACE[5]))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[2]))
            .border_b_1()
            .border_color(color(p.hair))
            .child(div().font(fonts::ui(FontWeight::BOLD)).child("Query Log"))
            .child(
                div()
                    .flex_1()
                    .text_color(color(p.faint))
                    .child(crate::model::text::plural(n as u64, "statement")),
            )
            .child(button(
                "log-app",
                if l.app {
                    "Hide App Statements"
                } else {
                    "Show App Statements"
                },
                None,
                ButtonKind::Ghost,
                Box::new(ToggleAppStatements),
                p,
            ))
            .child(if l.selected.is_some() {
                button(
                    "log-copy",
                    "Copy",
                    None,
                    ButtonKind::Ghost,
                    Box::new(CopyLogStatement),
                    p,
                )
            } else {
                button_off("log-copy", "Copy", None, ButtonKind::Ghost, p)
            });
        let rows = if n == 0 {
            div()
                .px(px(metrics::SPACE[5]))
                .py(px(metrics::SPACE[2]))
                .text_color(color(p.muted))
                .child("No statements yet")
                .into_any_element()
        } else {
            uniform_list(
                "query-log",
                n,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let p = Theme::get(cx).palette();
                    // The lines in view, found once per frame, not once
                    // per row.
                    let lines: Vec<LogLine> = this
                        .log
                        .as_ref()
                        .map(|l| {
                            l.shown()
                                .into_iter()
                                .skip(range.start)
                                .take(range.len())
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    lines
                        .iter()
                        .filter_map(|line| this.log_row(line, p, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&l.list)
            .flex_1()
            .into_any_element()
        };
        Some(
            div()
                .id("query-log-panel")
                .flex_none()
                .h(px(metrics::LOG_PANEL))
                .flex()
                .flex_col()
                .bg(color(p.ground))
                .border_t_1()
                .border_color(color(p.rule))
                .child(header)
                .child(rows),
        )
    }

    /// The query log's row `i` as shown, newest first.
    pub(super) fn log_row(
        &self,
        line: &LogLine,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let l = self.log.as_ref()?;
        let seq = line.seq;
        let fixed = |w: f32, d: Div| d.flex_none().w(px(w)).truncate();
        Some(
            div()
                .id(("log-row", seq))
                .w_full()
                .h(px(metrics::ROW))
                .px(px(metrics::SPACE[5]))
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[4]))
                .border_b_1()
                .border_color(color(p.hair))
                .when(l.selected == Some(seq), |d| d.bg(color(p.sel)))
                .child(fixed(
                    64.,
                    div()
                        .font(fonts::mono(FontWeight::NORMAL))
                        .text_color(color(p.faint))
                        .child(line.time.clone()),
                ))
                .child(fixed(
                    120.,
                    div()
                        .text_color(color(p.muted))
                        .child(line.connection.clone()),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .gap(px(metrics::SPACE[1]))
                        .when(line.internal, |d| {
                            d.child(div().flex_none().text_color(color(p.faint)).child("app"))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_color(color(if line.internal { p.muted } else { p.ink }))
                                .child(line.line.clone()),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(color(if line.failed { p.err } else { p.muted }))
                        .child(line.what.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(metrics::TIME_COLUMN))
                        .flex()
                        .justify_end()
                        .text_color(color(p.faint))
                        .child(line.took.clone()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(l) = &mut this.log {
                        l.selected = Some(seq);
                    }
                    cx.notify();
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(l) = &mut this.log {
                            l.selected = Some(seq);
                        }
                        cx.notify();
                    }),
                )
                .context_menu({
                    let focus = self.focus.clone();
                    move |menu, _, _| {
                        menu.action_context(focus.clone())
                            .menu("Copy Statement", Box::new(CopyLogStatement))
                    }
                })
                .into_any_element(),
        )
    }
}
