//! The main area and the title block.

use gpui_kit::component::resizable::HandleEdge;

use super::*;
use crate::shell::panes::{self, Pane, PaneDrag};

impl WorkspaceWindow {
    pub(super) fn body(
        &self,
        theme: &Theme,
        p: &Palette,
        sidebar: AnyElement,
        detail_editor: Option<(usize, AnyElement)>,
        revision: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Div {
        let centred = |content: AnyElement| {
            div()
                .relative()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(metrics::NOTE_TOP))
                .bg(color(p.panel))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(drafting_grid(theme.grid_line())),
                )
                .child(content)
                .into_any_element()
        };
        let main = match self.ws.current() {
            None => centred(
                empty_state(
                    "No connection open",
                    "Open one from the connections window (⇧⌘O).",
                    p,
                )
                .into_any_element(),
            ),
            Some(c) => match &c.state {
                State::Connecting { .. } => centred(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .text_color(color(p.muted))
                        .child(format!("Connecting to {}…", c.cfg.name))
                        .child(
                            div()
                                .text_color(color(p.faint))
                                .child(where_line(&c.cfg, self.home.as_deref())),
                        )
                        .into_any_element(),
                ),
                State::Failed(e) => centred(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(metrics::SPACE[4]))
                        .max_w(px(metrics::NOTE_MAX))
                        .child(note(&connect_result::failed(e), p))
                        .child(
                            div()
                                .flex()
                                .gap(px(metrics::SPACE[1]))
                                .child(button(
                                    "edit-connection",
                                    "Edit connection",
                                    None,
                                    ButtonKind::Normal,
                                    Box::new(EditConnection),
                                    p,
                                ))
                                .child(match e {
                                    // The fingerprint is in the note: the
                                    // key is recorded only when asked.
                                    DbError::Ssh(rt_core::SshError::UnknownHost { .. }) => button(
                                        "trust-host",
                                        "Trust and Connect",
                                        None,
                                        ButtonKind::Primary,
                                        Box::new(TrustHostAndConnect),
                                        p,
                                    ),
                                    _ => button(
                                        "retry",
                                        "Retry",
                                        None,
                                        ButtonKind::Primary,
                                        Box::new(RetryConnect),
                                        p,
                                    ),
                                }),
                        )
                        .into_any_element(),
                ),
                State::Connected { .. } if c.active_tab.is_none() => centred(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(metrics::SPACE[0]))
                        .child(empty_state("Open a table from the sidebar", "", p))
                        .child(
                            div()
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_size(px(type_scale::META))
                                .text_color(color(p.faint))
                                .child("⌘P open anything"),
                        )
                        .into_any_element(),
                ),
                // A SQL tab: its editor, results below.
                State::Connected { .. }
                    if let Some(t) = c
                        .active_tab
                        .and_then(|i| c.tabs.get(i))
                        .filter(|t| t.kind == ObjectKind::Sql) =>
                {
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .bg(color(p.panel))
                        .children(self.editors.get(&sql_key(c.cfg.id, &t.name)).map(|e| {
                            let size = crate::storage::settings::current(cx).editor.text_size;
                            // Its height is dragged at its bottom edge, which
                            // draws the rule above the results; a short window
                            // shrinks it before the results' least height.
                            div()
                                .relative()
                                .min_h(px(metrics::EDITOR_MIN))
                                .h(px(self.panes.editor))
                                .child(sql_editor::view(&e.editor, size))
                                .child(self.pane_edge(Pane::Editor, HandleEdge::Trailing, cx))
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(metrics::RESULTS_MIN))
                                .flex()
                                .flex_col()
                                .children(
                                    self.editors
                                        .get(&sql_key(c.cfg.id, &t.name))
                                        .and_then(|e| e.failure.as_ref())
                                        .map(|f| statement_banner(f, p)),
                                )
                                .children(
                                    self.editors
                                        .get(&sql_key(c.cfg.id, &t.name))
                                        .and_then(|e| e.output.as_ref())
                                        .map(|o| {
                                            let asking = matches!(
                                                t.activity,
                                                Activity::Running {
                                                    phase: Phase::Asking,
                                                    ..
                                                }
                                            );
                                            results(o, asking, &self.focus, p)
                                        }),
                                ),
                        )
                        .into_any_element()
                }
                // A table's or view's structure.
                State::Connected { .. }
                    if let Some(sv) =
                        self.structure_key().and_then(|k| self.structures.get(&k)) =>
                {
                    self.structure_body(sv, p)
                }
                // A function: listed, not opened, in this version.
                State::Connected { .. }
                    if let Some(t) = c
                        .active_tab
                        .and_then(|i| c.tabs.get(i))
                        .filter(|t| t.kind == ObjectKind::Function) =>
                {
                    centred(
                        empty_state(
                            format!("{} is a function", t.name),
                            "This version lists functions but doesn't open them.",
                            p,
                        )
                        .into_any_element(),
                    )
                }
                // A table's or view's rows.
                State::Connected { .. } => {
                    match c.browsing().and_then(|t| self.tables.get(&c.table_key(t))) {
                        Some(tv) => div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .child(self.table_body(tv, p, cx))
                            .map(|d| {
                                // The row detail when toggled on, else the
                                // revision table while lines are pending.
                                let panel = if self.detail {
                                    Some(self.row_detail(tv, detail_editor, p, cx))
                                } else {
                                    revision
                                };
                                d.children(panel.map(|panel| {
                                    div()
                                        .relative()
                                        .flex_none()
                                        .w(px(self.panes.right))
                                        .h_full()
                                        .child(panel)
                                        .child(self.pane_edge(Pane::Right, HandleEdge::Leading, cx))
                                }))
                            })
                            .into_any_element(),
                        None => div()
                            .flex_1()
                            .h_full()
                            .bg(color(p.panel))
                            .into_any_element(),
                    }
                }
            },
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            // Every pane edge's drag lands here: the body's box is what the
            // sizes are measured from.
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<PaneDrag>, _, cx| {
                let pane = e.drag(cx).0;
                if this.panes.drag(pane, e.event.position, e.bounds) {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(self.panes.sidebar))
                    .h_full()
                    .child(sidebar)
                    .child(self.pane_edge(Pane::Sidebar, HandleEdge::Trailing, cx)),
            )
            .child(main)
    }

    /// A pane's draggable edge; a double-click puts the pane back to its
    /// default size.
    fn pane_edge(&self, pane: Pane, edge: HandleEdge, cx: &mut Context<Self>) -> impl IntoElement {
        panes::edge(
            pane,
            edge,
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.panes.reset(pane);
                cx.notify();
            }),
        )
    }

    /// Whether the connection shown is production (its chrome).
    pub fn production_shown(&self) -> bool {
        self.ws
            .current()
            .is_some_and(|c| c.cfg.env == rt_core::EnvTag::Production)
    }

    pub(super) fn title_block(
        &self,
        pending: Option<(u32, usize)>,
        p: &Palette,
    ) -> Option<impl IntoElement> {
        let c = self.ws.current()?;
        let cell = |label: &'static str, value: AnyElement| {
            div()
                .flex_none()
                .h_full()
                .px(px(metrics::SPACE[4]))
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .border_r_1()
                .border_color(color(p.rule))
                .child(
                    div()
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_size(px(type_scale::BLOCK_LABEL))
                        .text_color(color(p.faint))
                        .child(label),
                )
                .child(value)
        };
        let env = div()
            .when(c.cfg.env == rt_core::EnvTag::Production, |d| {
                d.text_color(color(p.env_prod))
                    .font(fonts::ui(FontWeight::BOLD))
            })
            .child(crate::model::connections::connection_list::env_label(
                c.cfg.env,
            ));
        let schema = c
            .current_tab()
            .and_then(|t| t.schema.clone())
            .filter(|_| c.cfg.engine.info().schemas_in_database);
        // The database open now (⌘K on MySQL switches without a new
        // connect, SQLite's is `main`); the saved one until it is read.
        let database = match (
            c.catalog.database.as_ref().or(c.cfg.database.as_ref()),
            schema,
        ) {
            (Some(db), Some(s)) => format!("{db} / {s}"),
            (Some(db), None) => db.clone(),
            (None, _) => "none".into(),
        };
        let mono = |text: String, ink: u32| {
            div()
                .min_w_0()
                .truncate()
                .font(fonts::mono(FontWeight::NORMAL))
                .text_color(color(ink))
                .child(text)
        };
        let last: AnyElement = match (&c.state, c.activity()) {
            (State::Connecting { .. }, _) => div().child("Connecting").into_any_element(),
            (State::Failed(_), _) => div()
                .text_color(color(p.err))
                .font(fonts::ui(FontWeight::BOLD))
                .child("Not connected")
                .into_any_element(),
            (_, Activity::Idle) => div().into_any_element(),
            (
                _,
                Activity::Running {
                    sql,
                    phase: Phase::Paused { rows, .. },
                    ..
                },
            ) => {
                let quiet =
                    |id, label, action| crate::components::quiet_button(id, label, action, p);
                div()
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[2]))
                    .min_w_0()
                    .child(mono(sql.clone(), p.muted))
                    .child(div().flex_none().text_color(color(p.ink)).child(format!(
                        "Showing first {} rows",
                        crate::model::text::thousands(*rows)
                    )))
                    .child(quiet("load-more-rows", "Load more", Box::new(LoadMoreRows)))
                    .child(quiet("load-all-rows", "Load all", Box::new(LoadAllRows)))
                    .into_any_element()
            }
            // Nothing is sent until the sheet is answered: no clock, and the
            // sheet's own Cancel answers it.
            (
                _,
                Activity::Running {
                    sql,
                    phase: Phase::Asking,
                    ..
                },
            ) => div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[2]))
                .min_w_0()
                .child(mono(sql.clone(), p.muted))
                .child(
                    div()
                        .flex_none()
                        .text_color(color(p.muted))
                        .child("Waiting for confirmation"),
                )
                .into_any_element(),
            (_, Activity::Running { sql, phase, .. }) => div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[2]))
                .min_w_0()
                .child(mono(sql.clone(), p.ink))
                .child(
                    div()
                        .flex_none()
                        .text_color(color(p.ink))
                        .child(workspace::running(phase.elapsed())),
                )
                .child(
                    crate::components::quiet_button(
                        "cancel-query",
                        "Cancel",
                        Box::new(CancelQuery),
                        p,
                    )
                    .gap(px(metrics::SPACE[0]))
                    .child(
                        div()
                            .font(fonts::mono(FontWeight::NORMAL))
                            .text_color(color(p.faint))
                            .child("⌘."),
                    ),
                )
                .into_any_element(),
            (_, Activity::Done { sql, took }) => {
                mono(format!("{sql} · {}", workspace::took(*took)), p.muted).into_any_element()
            }
            (_, Activity::Cancelled { took }) => div()
                .text_color(color(p.muted))
                .child(match took {
                    Some(took) => format!("Cancelled after {}", workspace::took(*took)),
                    // Cancel at the confirmation sheet: nothing was sent.
                    None => "Cancelled".to_string(),
                })
                .into_any_element(),
            (_, Activity::Failed { title }) => div()
                .text_color(color(p.err))
                .font(fonts::ui(FontWeight::BOLD))
                .child(title.clone())
                .into_any_element(),
        };
        Some(
            div()
                .flex_none()
                .h(px(metrics::TITLE_BLOCK))
                .flex()
                .items_center()
                .border_t_2()
                .border_color(color(if self.production_shown() {
                    p.env_prod
                } else {
                    p.frame
                }))
                .bg(color(p.chrome))
                .text_size(px(type_scale::META))
                .text_color(color(p.ink))
                .child(cell(
                    "CONNECTION",
                    div().child(c.cfg.name.clone()).into_any_element(),
                ))
                .child(cell("ENV", env.into_any_element()))
                .child(cell("DATABASE", div().child(database).into_any_element()))
                .child(cell(
                    "REVISION",
                    match pending {
                        None => div().child("none"),
                        Some((revision, n)) => div().flex().child(format!("{revision} · ")).child(
                            div()
                                .font(fonts::ui(FontWeight::BOLD))
                                .text_color(color(p.rev))
                                .child(crate::model::text::plural(n as u64, "pending line")),
                        ),
                    }
                    .into_any_element(),
                ))
                .child(cell(
                    "SAFE MODE",
                    div()
                        .child(safe_mode_label(c.cfg.safe_mode))
                        .into_any_element(),
                ))
                .when(self.in_transaction(), |d| {
                    d.child(cell(
                        "TRANSACTION",
                        div()
                            .font(fonts::ui(FontWeight::BOLD))
                            .child("Open")
                            .into_any_element(),
                    ))
                })
                .when_some(
                    self.exports
                        .shown(crate::model::transfer::export::Way::Export, c.cfg.id),
                    |d, (e, more)| d.child(cell("EXPORT", export_cell(e, more, p))),
                )
                .when_some(
                    self.exports
                        .shown(crate::model::transfer::export::Way::Import, c.cfg.id),
                    |d, (e, more)| d.child(cell("IMPORT", export_cell(e, more, p))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .px(px(metrics::SPACE[4]))
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(last),
                ),
        )
    }
}

/// The error banner over a SQL tab's results: the server's code and where it
/// points, in mono `muted`, at the right.
fn statement_banner(f: &StatementFailure, p: &Palette) -> Div {
    let place =
        f.at.as_ref()
            .map(|(_, line, column)| format!("line {line}, column {column}"));
    let note: Vec<String> = f
        .code
        .iter()
        .map(ToString::to_string)
        .chain(place)
        .collect();
    error_banner(f.class.clone(), f.message.clone(), p).when(!note.is_empty(), |b| {
        b.child(
            div()
                .flex_none()
                .font(fonts::mono(FontWeight::NORMAL))
                .text_color(color(p.muted))
                .child(note.join(" · ")),
        )
    })
}

/// A SQL tab's Result tabs strip and the tab shown.
/// `asking`: its job waits at a confirmation sheet, nothing sent yet.
fn results(out: &RunOutput, asking: bool, focus: &FocusHandle, p: &Palette) -> Div {
    let tab = |id: usize, on: bool, failed: bool| {
        div()
            .id(("result-tab", id))
            .h(px(if on { 29. } else { 28. }))
            .when(on, |d| d.mb(px(-1.)))
            .px(px(metrics::SPACE[3]))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[1]))
            .cursor_pointer()
            .map(|d| {
                if on {
                    d.bg(color(p.panel))
                        .border_1()
                        .border_b_0()
                        .border_color(color(p.rule))
                        .rounded_t(radius())
                        .font(fonts::ui(FontWeight::BOLD))
                } else {
                    d.border_r_1().border_color(color(p.hair))
                }
            })
            .text_color(color(if failed {
                p.err
            } else if on {
                p.ink
            } else {
                p.muted
            }))
    };
    let faint = |t: String| {
        div()
            .text_color(color(p.faint))
            .font(fonts::ui(FontWeight::NORMAL))
            .child(t)
    };
    let mut strip = div()
        .flex_none()
        .h(px(metrics::RESULT_TABS))
        .flex()
        .items_end()
        .px(px(metrics::SPACE[3]))
        .bg(color(p.ground))
        .border_b_1()
        .border_color(color(p.rule));
    for (i, g) in out.grids.iter().enumerate() {
        strip = strip.child(
            tab(i, out.shown == Some(i), false)
                .child(match g.plan {
                    Some(_) => format!("Plan {}", i + 1),
                    None => format!("Result {}", i + 1),
                })
                // Its time once its statement has ended (a plan: the time).
                .child(faint(match (g.took, &g.plan) {
                    (Some(t), Some(_)) => workspace::took(t),
                    (None, Some(_)) => String::new(),
                    (Some(t), None) => {
                        format!("{} · {}", rows_text(g.rows as u64), workspace::took(t))
                    }
                    (None, None) => rows_text(g.rows as u64),
                }))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(ShowResult { index: Some(i) }), cx)
                })
                // Its menu exports it: shown first.
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    window.dispatch_action(Box::new(ShowResult { index: Some(i) }), cx)
                })
                .context_menu({
                    let focus = focus.clone();
                    move |menu, _, _| {
                        menu.action_context(focus.clone())
                            .menu(label::EXPORT, Box::new(Export))
                    }
                }),
        );
    }
    strip = strip
        .child(
            tab(usize::MAX, out.shown.is_none(), out.failed)
                .when(out.failed, |d| {
                    d.child(
                        Icon::new(IconName::TriangleAlert)
                            .size_3p5()
                            .text_color(color(p.err)),
                    )
                })
                .child("Messages")
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(ShowResult { index: None }), cx)
                }),
        )
        .child(
            div()
                .flex_1()
                .h(px(metrics::CONTROL))
                .flex()
                .items_center()
                .justify_end()
                .text_color(color(p.muted))
                // Once a statement has ended.
                .children(super::results::summary(out)),
        );
    let body = match out.shown_grid().map(|(_, g)| g) {
        // A plan as text, mono on `panel`, scrolling both ways.
        Some(ResultGrid {
            plan: Some((columns, rows)),
            ..
        }) => div()
            .id("run-plan")
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .bg(color(p.panel))
            .p(px(metrics::SPACE[5]))
            .font(fonts::mono(FontWeight::NORMAL))
            .text_color(color(p.ink))
            .children(
                workspace::plan_text(columns, rows)
                    .lines()
                    .map(|l| div().whitespace_nowrap().child(l.to_string()))
                    .collect::<Vec<_>>(),
            )
            .into_any_element(),
        Some(g) => div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(
                g.read_only
                    .as_ref()
                    .map(|(_, why)| crate::components::read_only_banner(why.clone(), p)),
            )
            .child(div().flex_1().min_h_0().child(data_grid::grid(&g.grid)))
            .into_any_element(),
        None => div()
            .id("run-messages")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py(px(metrics::SPACE[2]))
            // Loading: no statement has ended yet.
            .when(out.messages.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(metrics::SPACE[5]))
                        .py(px(metrics::SPACE[1]))
                        .text_color(color(p.muted))
                        .child(if asking {
                            "Waiting for confirmation"
                        } else {
                            "Running…"
                        }),
                )
            })
            .children(out.messages.iter().map(|m| {
                div()
                    .px(px(metrics::SPACE[5]))
                    .py(px(metrics::SPACE[1]))
                    .border_b_1()
                    .border_color(color(p.hair))
                    .child(
                        div()
                            .flex()
                            .gap(px(metrics::SPACE[4]))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font(fonts::mono(FontWeight::NORMAL))
                                    .text_color(color(p.ink))
                                    .child(m.sql.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(color(if m.failed { p.err } else { p.muted }))
                                    .child(m.what.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(metrics::TIME_COLUMN))
                                    .flex()
                                    .justify_end()
                                    .text_color(color(p.faint))
                                    .children(m.took.map(workspace::took)),
                            ),
                    )
                    .children(
                        m.notices
                            .iter()
                            .map(|n| div().text_color(color(p.muted)).child(n.clone())),
                    )
            }))
            .into_any_element(),
    };
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(strip)
        .child(body)
}
