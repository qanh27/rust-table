//! The Explain tab: a plan as a tree with each step's share, the selected
//! step's details beside it and the plan's hints below; or the server's own
//! text (Raw). Analyze runs the plan's statement to time each step.

use super::*;
use crate::model::explain::{Explained, analyze_of};

/// A result that is a plan.
pub(super) struct PlanView {
    pub(super) columns: Vec<String>,
    pub(super) rows: Vec<Vec<Value>>,
    /// Read once its statement ended; `None` before then, or for output
    /// none of the readers knows (shown as text).
    pub(super) explained: Option<Explained>,
    /// The statement it ran and where that is in the editor: Analyze runs
    /// it again, timed.
    pub(super) source: Option<(std::ops::Range<usize>, String)>,
    pub(super) raw: bool,
    pub(super) selected: usize,
    pub(super) list: UniformListScrollHandle,
}

impl PlanView {
    pub(super) fn new(
        columns: Vec<String>,
        source: Option<(std::ops::Range<usize>, String)>,
    ) -> Self {
        Self {
            columns,
            rows: Vec::new(),
            explained: None,
            source,
            raw: false,
            selected: 0,
            list: UniformListScrollHandle::new(),
        }
    }

    /// Its statement ended: the plan is read.
    pub(super) fn ended(&mut self, d: &rt_sql::Dialect) {
        self.explained = Explained::read(d, &self.columns, &self.rows);
        // The costliest step first.
        self.selected = self
            .explained
            .as_ref()
            .and_then(|e| e.costliest.first().copied())
            .unwrap_or(0);
    }

    /// The tree shows: a plan was read and Raw isn't chosen.
    fn tree(&self) -> Option<&Explained> {
        self.explained.as_ref().filter(|_| !self.raw)
    }
}

impl WorkspaceWindow {
    /// The plan shown in the current SQL tab, and its result index.
    fn shown_plan_mut(&mut self) -> Option<&mut PlanView> {
        let editor = self.current_editor()?;
        let t = self.editors.values_mut().find(|t| t.editor == editor)?;
        let out = t.output.as_mut()?;
        let i = out.shown?;
        out.grids.get_mut(i)?.plan.as_mut()
    }

    fn shown_plan(&self) -> Option<&PlanView> {
        self.current_sql()?
            .output
            .as_ref()?
            .shown_grid()?
            .1
            .plan
            .as_ref()
    }

    /// The shown plan's step selected (tests).
    pub fn plan_selected(&self) -> Option<usize> {
        self.shown_plan().map(|v| v.selected)
    }

    /// Whether the shown plan is drawn as the server's text (tests).
    pub fn plan_is_raw(&self) -> Option<bool> {
        self.shown_plan().map(|v| v.tree().is_none())
    }

    /// The plan tree takes the focus, as a click on a step gives it (tests).
    pub fn focus_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plan_focus.focus(window, cx);
    }

    /// The shown plan as read, if it was (tests).
    pub fn plan_explained(&self) -> Option<Explained> {
        self.shown_plan()?.explained.clone()
    }

    pub(super) fn show_plan_tree(
        &mut self,
        _: &ShowPlanTree,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.shown_plan_mut() {
            v.raw = false;
        }
        cx.notify();
    }

    pub(super) fn show_plan_raw(
        &mut self,
        _: &ShowPlanRaw,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.shown_plan_mut() {
            v.raw = true;
        }
        // The tree goes: focus left on it would take later actions nowhere.
        if self.plan_focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn select_step(&mut self, step: usize, cx: &mut Context<Self>) {
        if let Some(v) = self.shown_plan_mut()
            && let Some(len) = v.explained.as_ref().map(Explained::len)
        {
            v.selected = step.min(len.saturating_sub(1));
            v.list.scroll_to_item(v.selected, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub(super) fn plan_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let next = self.plan_selected().map_or(0, |s| s + 1);
        self.select_step(next, cx);
    }

    pub(super) fn plan_previous(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.plan_selected().map_or(0, |s| s.saturating_sub(1));
        self.select_step(previous, cx);
    }

    pub(super) fn copy_hint_sql(
        &mut self,
        a: &CopyHintSql,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = self
            .shown_plan()
            .and_then(|v| v.explained.as_ref())
            .and_then(|e| e.hints.get(a.index))
            .and_then(|h| h.sql.clone());
        if let Some(sql) = sql {
            cx.write_to_clipboard(ClipboardItem::new_string(sql));
        }
    }

    /// The Analyze statement for the shown plan, and where its statement
    /// is in the editor, when it can be timed.
    fn shown_analyze(&self) -> Option<(std::ops::Range<usize>, String)> {
        let d = self.ws.current()?.dialect()?;
        let v = self.shown_plan()?;
        let (range, sql) = v.source.as_ref()?;
        Some((range.clone(), analyze_of(&d, sql, v.explained.as_ref())?))
    }

    /// ⌘⌥⇧E: the shown plan's statement timed; with no plan shown, those
    /// ⌘⌥E would explain.
    pub(super) fn analyze_plan(
        &mut self,
        _: &AnalyzePlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.shown_analyze() {
            Some((range, sql)) => {
                let Some(editor) = self.current_editor() else {
                    return;
                };
                // The text may have changed since: its range is highlighted
                // only while it still holds the statement.
                let text = editor.read(cx).value().to_string();
                let explained = self
                    .shown_plan()
                    .and_then(|v| v.source.as_ref())
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();
                let statement = self
                    .ws
                    .current()
                    .and_then(|c| c.dialect())
                    .and_then(|d| {
                        rt_sql::classify::explained_statement(&d, &explained).map(str::to_string)
                    })
                    .unwrap_or_default();
                let range = if text.get(range.clone()) == Some(statement.as_str()) {
                    range
                } else {
                    0..0
                };
                self.start_run(editor, VecDeque::from([(range, sql)]), true, window, cx);
            }
            None if self.shown_plan().is_some() => {}
            None => self.run_editor(false, Mode::Analyze, window, cx),
        }
    }

    /// The Explain tab's body.
    pub(super) fn plan_body(
        &self,
        v: &PlanView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let analyze = self.shown_analyze().is_some();
        let bar = div()
            .flex_none()
            .h(px(metrics::TOOLBAR))
            .px(px(metrics::SPACE[4]))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[4]))
            .border_b_1()
            .border_color(color(p.hair))
            .bg(color(p.ground))
            .child(crate::components::segmented(
                "plan-view",
                vec![
                    (
                        "Tree",
                        v.tree().is_some(),
                        v.explained
                            .as_ref()
                            .map(|_| Box::new(ShowPlanTree) as Box<dyn Action>),
                    ),
                    ("Raw", v.tree().is_none(), Some(Box::new(ShowPlanRaw))),
                ],
                p,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(p.muted))
                    .child(match &v.explained {
                        Some(e) => e.summary(),
                        None if v.rows.is_empty() => String::new(),
                        None => "The server's plan, as it gave it".into(),
                    }),
            )
            .when(analyze, |d| {
                d.child(crate::components::button(
                    "plan-analyze",
                    "Analyze",
                    Some(IconName::Play),
                    crate::components::ButtonKind::Normal,
                    Box::new(AnalyzePlan),
                    p,
                ))
            });
        let main = match v.tree() {
            Some(e) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .id("plan-tree")
                        .track_focus(&self.plan_focus)
                        .key_context(PLAN)
                        .on_action(cx.listener(Self::plan_next))
                        .on_action(cx.listener(Self::plan_previous))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .bg(color(p.panel))
                        .child(
                            uniform_list(
                                "plan-steps",
                                e.len(),
                                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                    let p = Theme::get(cx).palette();
                                    range.map(|i| this.plan_row(i, p, cx)).collect::<Vec<_>>()
                                }),
                            )
                            .track_scroll(&v.list)
                            .flex_1(),
                        ),
                )
                .child(details(e, v.selected, p))
                .into_any_element(),
            None => raw(v, p),
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(bar)
            .child(main)
            .children(
                v.tree()
                    .filter(|e| !e.hints.is_empty())
                    .map(|e| hints(e, v.selected, p, cx)),
            )
            .into_any_element()
    }

    /// One line of the tree: its step, indented, its rows and its share.
    fn plan_row(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let line = div().id(("plan-step", i)).h(px(metrics::ROW)).w_full();
        let Some(v) = self.shown_plan() else {
            return line.into_any_element();
        };
        let Some(row) = v.explained.as_ref().and_then(|e| e.row(i)) else {
            return line.into_any_element();
        };
        let on = v.selected == i;
        let share = row.share.unwrap_or(0.0) as f32;
        line.flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .pr(px(metrics::SPACE[4]))
            .pl(px(
                metrics::SPACE[4] + metrics::PLAN_INDENT * row.depth as f32
            ))
            .cursor_pointer()
            .when(on, |d| d.bg(color(p.sel)))
            .hover(|s| s.bg(color(p.sel)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font(fonts::mono(if row.costly {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    }))
                    .text_size(px(type_scale::CODE))
                    .text_color(color(p.ink))
                    .child(row.name),
            )
            .when(row.hinted, |d| {
                d.child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3p5()
                        .text_color(color(p.warn)),
                )
            })
            .child(
                div()
                    .flex_none()
                    .w(px(metrics::PLAN_ROWS))
                    .flex()
                    .justify_end()
                    .text_color(color(p.muted))
                    .text_size(px(type_scale::META))
                    .child(row.rows),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(metrics::PLAN_BAR))
                    .h(px(metrics::SPACE[2]))
                    .bg(color(p.hair))
                    .child(
                        div()
                            .h_full()
                            .w(px(metrics::PLAN_BAR * share))
                            .bg(color(if row.costly { p.warn } else { p.line })),
                    ),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.plan_focus.focus(window, cx);
                this.select_step(i, cx);
            }))
            .into_any_element()
    }
}

/// The selected step's numbers and text, labelled.
fn details(e: &Explained, step: usize, p: &Palette) -> impl IntoElement {
    div()
        .id("plan-details")
        .flex_none()
        .w(px(metrics::PLAN_DETAILS))
        .h_full()
        .overflow_y_scroll()
        .border_l_1()
        .border_color(color(p.rule))
        .bg(color(p.side))
        .p(px(metrics::SPACE[4]))
        .flex()
        .flex_col()
        .gap(px(metrics::SPACE[1]))
        .children(e.details(step).into_iter().map(|(label, value)| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(type_scale::BLOCK_LABEL))
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_color(color(p.faint))
                        .child(label.to_uppercase()),
                )
                .child(
                    div()
                        .font(fonts::mono(FontWeight::NORMAL))
                        .text_size(px(type_scale::CODE))
                        .text_color(color(p.ink))
                        .child(value),
                )
        }))
}

/// The plan's hints, each naming its step; a click selects the step.
fn hints(
    e: &Explained,
    selected: usize,
    p: &Palette,
    cx: &mut Context<WorkspaceWindow>,
) -> impl IntoElement {
    div()
        .id("plan-hints")
        .flex_none()
        .max_h(px(metrics::PLAN_HINTS))
        .overflow_y_scroll()
        .border_t_1()
        .border_color(color(p.rule))
        .bg(color(p.ground))
        .py(px(metrics::SPACE[2]))
        .children(e.hints.iter().enumerate().map(|(i, h)| {
            let step = h.step;
            let name = e.row(step).map(|r| r.name).unwrap_or_default();
            div()
                .id(("plan-hint", i))
                .px(px(metrics::SPACE[5]))
                .py(px(metrics::SPACE[1]))
                .flex()
                .items_start()
                .gap(px(metrics::SPACE[3]))
                .cursor_pointer()
                .when(step == selected, |d| d.bg(color(p.sel)))
                .hover(|s| s.bg(color(p.sel)))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3p5()
                        .text_color(color(p.warn)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_color(color(p.ink)).child(h.text.clone()))
                        .child(
                            div()
                                .text_size(px(type_scale::META))
                                .text_color(color(p.faint))
                                .child(name),
                        )
                        .children(h.sql.clone().map(|sql| {
                            div()
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_size(px(type_scale::CODE))
                                .text_color(color(p.muted))
                                .child(sql)
                        })),
                )
                .when(h.sql.is_some(), |d| {
                    d.child(crate::components::button(
                        ("plan-hint-copy", i),
                        "Copy SQL",
                        None,
                        crate::components::ButtonKind::Normal,
                        Box::new(CopyHintSql { index: i }),
                        p,
                    ))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.select_step(step, cx)))
        }))
}

/// The server's plan as it gave it: mono on `panel`, scrolling both ways.
fn raw(v: &PlanView, p: &Palette) -> AnyElement {
    div()
        .id("run-plan")
        .flex_1()
        .min_h_0()
        .overflow_scroll()
        .bg(color(p.panel))
        .p(px(metrics::SPACE[5]))
        .font(fonts::mono(FontWeight::NORMAL))
        .text_color(color(p.ink))
        .children(
            workspace::plan_text(&v.columns, &v.rows)
                .lines()
                .map(|l| div().whitespace_nowrap().child(l.to_string()))
                .collect::<Vec<_>>(),
        )
        .into_any_element()
}
