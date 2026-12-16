//! The Schema Diff window (File › Schema Diff…): two sides, each an open
//! connection's database (and Postgres schema) or a snapshot file; the
//! changes that make the target match the source, grouped by object, each
//! with a checkbox, danger marked; both sides of the selected object next
//! to each other. The script of the picked changes goes to a new SQL tab
//! of the target's connection (or the clipboard): the diff never runs it.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{CatalogData, CatalogRequest, DbError, SchemaModel};
use rt_sql::Dialect;
use rt_sql::schema_diff::{self, Change, Danger, Diff, Options, Rename};

use crate::backend::{Backend, catalog};
use crate::components::popup::{self, Choice as MenuChoice};
use crate::components::{ButtonKind, Segment, button, error_banner, form, segmented, window_title};
use crate::model::schema_diff::{self as model, Choice, GROUPS, Line, Picks, Row, Side};
use crate::shell::actions::{
    CloseSchemaDiff, CompareSchemas, CopyDiffScript, DiffChoice, DiffNext, DiffPrevious,
    OpenDiffScript, SCHEMA_DIFF, SaveSourceSnapshot, SaveTargetSnapshot, SwapDiffSides,
    TogglePicked,
};
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, metrics, type_scale};

const WIDTH: f32 = 1_280.;
const HEIGHT: f32 = 800.;
const LIST: f32 = 460.;
const SIDE_NAMES: [&str; 2] = ["Source", "Target"];

pub struct SchemaDiffWindow {
    focus: FocusHandle,
    search: Entity<InputState>,
    /// Source, target.
    sides: [Option<Side>; 2],
    models: [Option<Arc<SchemaModel>>; 2],
    loading: bool,
    diff: Option<Diff>,
    /// Confirmed renames.
    renames: std::collections::BTreeSet<Rename>,
    picks: Picks,
    /// A change of the diff.
    selected: Option<usize>,
    /// Which side's picker is open.
    open: Option<usize>,
    list: ScrollHandle,
    error: Option<String>,
    note: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl SchemaDiffWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name"));
        let subscription = cx.subscribe(&search, |this, s, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.picks.text = s.read(cx).value().to_string();
                cx.notify();
            }
        });
        SchemaDiffWindow {
            focus,
            search,
            sides: [None, None],
            models: [None, None],
            loading: false,
            diff: None,
            renames: Default::default(),
            picks: Picks::default(),
            selected: None,
            open: None,
            list: ScrollHandle::new(),
            error: None,
            note: None,
            _subscriptions: vec![subscription],
        }
    }

    /// Side `i` (0: source, 1: target) is `side`; compared once both are
    /// chosen.
    pub fn choose(&mut self, i: usize, side: Side, cx: &mut Context<Self>) {
        self.sides[i] = Some(side);
        self.models[i] = None;
        self.diff = None;
        self.open = None;
        if self.sides.iter().all(Option::is_some) {
            self.compare(cx);
        }
        cx.notify();
    }

    /// The diff shown (tests).
    pub fn diff(&self) -> Option<&Diff> {
        self.diff.as_ref()
    }

    /// Whether both sides are being read (tests).
    pub fn loading(&self) -> bool {
        self.loading
    }

    fn compare_action(&mut self, _: &CompareSchemas, _: &mut Window, cx: &mut Context<Self>) {
        self.compare(cx);
    }

    /// Reads both sides, then compares them.
    pub fn compare(&mut self, cx: &mut Context<Self>) {
        let [Some(a), Some(b)] = self.sides.clone() else {
            return;
        };
        self.loading = true;
        self.error = None;
        self.note = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            // Both at once: each side is its own connection or file.
            let other = cx.spawn(async move |cx| read(b, cx).await);
            let ra = read(a, cx).await;
            let rb = other.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match (ra, rb) {
                    (Ok(a), Ok(b)) => {
                        this.models = [Some(a), Some(b)];
                        this.renames.clear();
                        this.recompute();
                    }
                    (Err(e), _) | (_, Err(e)) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The target's dialect: the script is for its server.
    fn dialect(&self) -> Option<Dialect> {
        let b = self.models[1].as_ref()?;
        Some(Dialect::for_server(&b.server_info()?))
    }

    /// Compares the models again (they were read, or the options or
    /// renames changed). Picks are by index, so they start over.
    fn recompute(&mut self) {
        let (Some(a), Some(b), Some(d)) = (&self.models[0], &self.models[1], self.dialect()) else {
            return;
        };
        let o = Options {
            ignore_whitespace: self.picks.ignore_whitespace,
            ignore_comments: self.picks.ignore_comments,
            renames: self.renames.clone(),
        };
        match schema_diff::diff(&d, a, b, &o) {
            Ok(diff) => {
                self.picks.reset(&diff);
                self.selected = model::rows(&diff, &self.picks)
                    .into_iter()
                    .find_map(|r| match r {
                        Row::Change(i) => Some(i),
                        Row::Heading(..) => None,
                    });
                self.diff = Some(diff);
                self.error = None;
            }
            Err(e) => {
                self.diff = None;
                self.error = Some(e.to_string());
            }
        }
    }

    pub fn pick(&mut self, c: &DiffChoice, _: &mut Window, cx: &mut Context<Self>) {
        match c.0 {
            Choice::Group(g) => self.picks.group = g,
            Choice::IgnoreWhitespace => {
                self.picks.ignore_whitespace = !self.picks.ignore_whitespace;
                self.recompute();
            }
            Choice::IgnoreComments => {
                self.picks.ignore_comments = !self.picks.ignore_comments;
                self.recompute();
            }
            Choice::PickAll => {
                if let Some(d) = &self.diff {
                    self.picks.picked = (0..d.changes.len()).collect();
                }
            }
            Choice::PickNone => self.picks.picked.clear(),
            Choice::Pick(i) => {
                if !self.picks.picked.remove(&i) {
                    self.picks.picked.insert(i);
                }
            }
            Choice::Rename(i) => {
                if let Some(r) = self.diff.as_ref().and_then(|d| d.renames.get(i)).cloned() {
                    if !self.renames.remove(&r) {
                        self.renames.insert(r);
                    }
                    self.recompute();
                }
            }
        }
        cx.notify();
    }

    fn shown(&self) -> Vec<usize> {
        self.diff.as_ref().map_or_else(Vec::new, |d| {
            model::rows(d, &self.picks)
                .into_iter()
                .filter_map(|r| match r {
                    Row::Change(i) => Some(i),
                    Row::Heading(..) => None,
                })
                .collect()
        })
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let shown = self.shown();
        let at = self
            .selected
            .and_then(|s| shown.iter().position(|i| *i == s));
        let to = match at {
            None => 0,
            Some(at) => at
                .saturating_add_signed(by)
                .min(shown.len().saturating_sub(1)),
        };
        if let Some(i) = shown.get(to) {
            self.selected = Some(*i);
            cx.notify();
        }
    }

    fn previous(&mut self, _: &DiffPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, cx);
    }

    fn next(&mut self, _: &DiffNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step(1, cx);
    }

    fn toggle(&mut self, _: &TogglePicked, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.selected {
            self.pick(&DiffChoice(Choice::Pick(i)), window, cx);
        }
    }

    fn swap(&mut self, _: &SwapDiffSides, _: &mut Window, cx: &mut Context<Self>) {
        self.sides.swap(0, 1);
        self.models.swap(0, 1);
        self.renames.clear();
        self.recompute();
        cx.notify();
    }

    /// The picked changes' script.
    pub fn script(&self) -> Result<String, String> {
        let (Some(a), Some(b), Some(d), Some(diff)) =
            (&self.models[0], &self.models[1], self.dialect(), &self.diff)
        else {
            return Err("Compare two schemas first.".into());
        };
        let picked: Vec<&Change> = diff
            .changes
            .iter()
            .enumerate()
            .filter(|(i, _)| self.picks.picked.contains(i))
            .map(|(_, c)| c)
            .collect();
        let label = |i: usize| self.sides[i].as_ref().map(Side::label).unwrap_or_default();
        let now = crate::model::audit::time_text(
            std::time::SystemTime::now(),
            &jiff::tz::TimeZone::system(),
        );
        let header = model::header(&label(0), &label(1), [a, b], &now);
        schema_diff::script(&d, &picked, a, b, &header).map_err(|e| e.to_string())
    }

    fn copy_script(&mut self, _: &CopyDiffScript, _: &mut Window, cx: &mut Context<Self>) {
        self.note = Some(match self.script() {
            Ok(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                "Script copied.".into()
            }
            Err(e) => e,
        });
        cx.notify();
    }

    fn open_script(&mut self, _: &OpenDiffScript, _: &mut Window, cx: &mut Context<Self>) {
        let text = match self.script() {
            Ok(t) => t,
            Err(e) => {
                self.note = Some(e);
                cx.notify();
                return;
            }
        };
        self.note = Some(match &self.sides[1] {
            Some(Side::Connection { id, name, .. }) => {
                if super::open_sql_on(*id, "Schema diff", &text, cx) {
                    format!(
                        "The script is in a new SQL tab of {name}. Review it there before running."
                    )
                } else {
                    format!("Connect to {name} first: the script opens in one of its tabs.")
                }
            }
            _ => "The target is a snapshot: copy the script instead.".into(),
        });
        cx.notify();
    }

    fn save_source(&mut self, _: &SaveSourceSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.save(0, window, cx);
    }

    fn save_target(&mut self, _: &SaveTargetSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.save(1, window, cx);
    }

    fn save(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.models[i].clone() else {
            return;
        };
        let dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let day: String = crate::model::audit::time_text(
            std::time::SystemTime::now(),
            &jiff::tz::TimeZone::system(),
        )
        .chars()
        .take(10)
        .collect();
        let chosen = cx.prompt_for_new_path(&dir, Some(&model::snapshot_name(&m, &day)));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                let _ = this.update(cx, |this, cx| this.save_to(i, &path, cx));
            }
        })
        .detach();
    }

    /// Writes side `i`'s model to `path` as a snapshot file.
    pub fn save_to(&mut self, i: usize, path: &std::path::Path, cx: &mut Context<Self>) {
        let Some(m) = &self.models[i] else { return };
        let written = model::snapshot_text(m)
            .and_then(|t| std::fs::write(path, t).map_err(|e| e.to_string()));
        self.note = Some(match written {
            Ok(()) => format!("Snapshot saved to {}.", path.display()),
            Err(e) => format!("The snapshot wasn't saved: {e}"),
        });
        cx.notify();
    }

    fn choose_file(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.choose(i, Side::Snapshot(path), cx));
            }
        })
        .detach();
    }

    fn close(&mut self, _: &CloseSchemaDiff, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn side_picker(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> Div {
        let current = self.sides[i]
            .as_ref()
            .map_or_else(|| "Choose…".to_string(), Side::label);
        let mut trigger = popup::trigger(
            ("diff-side", i),
            div().truncate().child(current).into_any_element(),
            p,
        )
        .w_full()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.open = if this.open == Some(i) { None } else { Some(i) };
            cx.notify();
        }));
        if self.open == Some(i) {
            let mut choices: Vec<MenuChoice<Self>> = super::diff_sides(cx)
                .into_iter()
                .map(|side| {
                    let chosen = self.sides[i].as_ref() == Some(&side);
                    let label = div().child(side.label()).into_any_element();
                    MenuChoice::new(
                        label,
                        chosen,
                        std::rc::Rc::new(
                            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                                this.choose(i, side.clone(), cx)
                            },
                        ),
                    )
                })
                .collect();
            let mut file = MenuChoice::new(
                div().child("Snapshot file…").into_any_element(),
                false,
                std::rc::Rc::new(
                    move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                        this.choose_file(i, window, cx)
                    },
                ),
            );
            file.rule_above = !choices.is_empty();
            choices.push(file);
            trigger = trigger.child(popup::menu(
                choices,
                |this: &mut Self| this.open = None,
                p,
                cx,
            ));
        }
        let read = self.models[i].as_ref().map(|m| {
            format!(
                "{} · {}",
                m.server,
                crate::model::text::plural(
                    (m.tables.len() + m.definitions.len() + m.enums.len()) as u64,
                    "object"
                )
            )
        });
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[1]))
            .child(
                div()
                    .text_color(color(p.muted))
                    .font(fonts::ui(FontWeight::BOLD))
                    .child(SIDE_NAMES[i]),
            )
            .child(trigger)
            .child(
                div()
                    .text_color(color(p.muted))
                    .child(read.unwrap_or_else(|| "\u{00a0}".into())),
            )
    }

    fn sides_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[4]))
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[3]))
            .border_b_1()
            .border_color(color(p.rule))
            .bg(color(p.ground))
            .child(self.side_picker(0, p, cx))
            .child(button(
                "diff-swap",
                "⇄",
                None,
                ButtonKind::Ghost,
                Box::new(SwapDiffSides),
                p,
            ))
            .child(self.side_picker(1, p, cx))
            .child(button(
                "diff-compare",
                if self.loading {
                    "Reading…"
                } else {
                    "Compare"
                },
                None,
                ButtonKind::Primary,
                Box::new(CompareSchemas),
                p,
            ))
    }

    fn options_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let seg = |label: &'static str, on: bool, c: Choice| -> Segment {
            (label, on, Some(Box::new(DiffChoice(c))))
        };
        let mut groups = vec![seg("All", self.picks.group.is_none(), Choice::Group(None))];
        groups.extend(GROUPS.iter().enumerate().map(|(g, group)| {
            seg(
                short(*group),
                self.picks.group == Some(g),
                Choice::Group(Some(g)),
            )
        }));
        let check = |id: &'static str, on: bool, text: &str, c: Choice| {
            form::checkbox(id, on, text, p).on_click(
                cx.listener(move |this, _, window, cx| this.pick(&DiffChoice(c), window, cx)),
            )
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[2]))
            .border_b_1()
            .border_color(color(p.rule))
            .child(
                div().w(px(LIST - 2. * metrics::SPACE[5])).child(
                    form::field(p)
                        .child(
                            Icon::new(IconName::Search)
                                .size_3p5()
                                .text_color(color(p.muted)),
                        )
                        .child(Input::new(&self.search).appearance(false)),
                ),
            )
            .child(segmented("diff-groups", groups, p))
            .child(div().flex_1())
            .child(check(
                "diff-whitespace",
                self.picks.ignore_whitespace,
                "Ignore whitespace",
                Choice::IgnoreWhitespace,
            ))
            .child(check(
                "diff-comments",
                self.picks.ignore_comments,
                "Ignore comments",
                Choice::IgnoreComments,
            ))
    }

    fn change_row(
        &self,
        i: usize,
        c: &Change,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let on = self.selected == Some(i);
        let picked = self.picks.picked.contains(&i);
        let (mark, why) = match c.danger {
            Danger::LosesData(w) => (Some(p.rev), Some(w)),
            Danger::Slow(w) => (Some(p.warn), Some(w)),
            Danger::None => (None, None),
        };
        div()
            .id(("diff-row", i))
            .flex()
            .items_start()
            .gap(px(metrics::SPACE[2]))
            .pl(px(metrics::SPACE[5]))
            .pr(px(metrics::SPACE[3]))
            .py(px(metrics::SPACE[1]))
            .cursor_pointer()
            .when(on, |d| d.bg(color(p.sel)))
            .hover(|s| s.bg(color(p.sel)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(i);
                cx.notify();
            }))
            .child(
                form::checkbox(("diff-pick", i), picked, "", p).on_click(cx.listener(
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.pick(&DiffChoice(Choice::Pick(i)), window, cx)
                    },
                )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .when_some(mark, |d, m| d.text_color(color(m)))
                            .child(c.step.title()),
                    )
                    .children(why.map(|w| {
                        div()
                            .text_color(color(p.muted))
                            .text_size(px(type_scale::META))
                            .child(w.to_string())
                    })),
            )
    }

    fn list_view(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div()
            .id("diff-list")
            .track_scroll(&self.list)
            .flex_none()
            .w(px(LIST))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(color(p.rule));
        let Some(diff) = &self.diff else {
            let text = if self.loading {
                "Reading both schemas…"
            } else if self.sides.iter().any(Option::is_none) {
                "Choose a source and a target: an open connection's schema, or a snapshot file. The script makes the target match the source."
            } else {
                "Compare to see the differences."
            };
            return list
                .child(
                    div()
                        .p(px(metrics::SPACE[5]))
                        .text_color(color(p.muted))
                        .child(text),
                )
                .into_any_element();
        };
        if diff.changes.is_empty() {
            list = list.child(
                div()
                    .p(px(metrics::SPACE[5]))
                    .text_color(color(p.muted))
                    .child("No differences: the target matches the source."),
            );
        }
        if !diff.renames.is_empty() {
            list = list.child(crate::components::group_label(
                "Renamed?",
                Some(diff.renames.len()),
                p,
            ));
            for (i, r) in diff.renames.iter().enumerate() {
                let on = self.renames.contains(r);
                list = list.child(
                    div()
                        .pl(px(metrics::SPACE[5]))
                        .py(px(metrics::SPACE[1]))
                        .child(
                            form::checkbox(
                                ("diff-rename", i),
                                on,
                                &format!("{}: {} is now {}", r.table, r.from, r.to),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.pick(&DiffChoice(Choice::Rename(i)), window, cx)
                                },
                            )),
                        ),
                );
            }
        }
        for row in model::rows(diff, &self.picks) {
            list = match row {
                Row::Heading(g, n) => {
                    list.child(crate::components::group_label(g.label(), Some(n), p))
                }
                Row::Change(i) => list.child(self.change_row(i, &diff.changes[i], p, cx)),
            };
        }
        for n in &diff.notes {
            list = list.child(
                div()
                    .px(px(metrics::SPACE[5]))
                    .py(px(metrics::SPACE[1]))
                    .text_color(color(p.muted))
                    .child(n.clone()),
            );
        }
        list.into_any_element()
    }

    fn texts(&self, p: &Palette) -> AnyElement {
        let col = div().flex_1().min_w_0().h_full().flex().flex_col();
        let (Some(diff), Some(i), Some(d)) = (&self.diff, self.selected, self.dialect()) else {
            return col.into_any_element();
        };
        let Some(c) = diff.changes.get(i) else {
            return col.into_any_element();
        };
        let (group, name) = c.step.object();
        let text = |m: &Option<Arc<SchemaModel>>| {
            m.as_ref()
                .and_then(|m| schema_diff::object_text(&d, m, group, name))
        };
        let (a, b) = model::lines(
            text(&self.models[0]).as_deref(),
            text(&self.models[1]).as_deref(),
        );
        let pane = |id: &'static str, title: String, lines: Vec<Line>, tint: u32| {
            let mut body = crate::components::code_box(type_scale::CODE_DDL, p)
                .flex_1()
                .p(px(metrics::SPACE[2]));
            if lines.is_empty() {
                body = body.child(div().text_color(color(p.muted)).child("Not on this side."));
            }
            for l in lines {
                body = body.child(div().when(l.differs, |d| d.bg(color(tint))).child(
                    if l.text.is_empty() {
                        " ".into()
                    } else {
                        l.text
                    },
                ));
            }
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .p(px(metrics::SPACE[3]))
                .flex()
                .flex_col()
                .gap(px(metrics::SPACE[1]))
                .child(
                    div()
                        .text_color(color(p.muted))
                        .font(fonts::ui(FontWeight::BOLD))
                        .child(title),
                )
                .child(body)
        };
        let label = |i: usize| {
            format!(
                "{} · {}",
                SIDE_NAMES[i],
                self.sides[i].as_ref().map(Side::label).unwrap_or_default()
            )
        };
        col.child(
            div()
                .flex_none()
                .px(px(metrics::SPACE[3]))
                .pt(px(metrics::SPACE[3]))
                .flex()
                .flex_col()
                .gap(px(metrics::SPACE[1]))
                .child(
                    div()
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_size(px(type_scale::PANEL_TITLE))
                        .child(c.step.title()),
                )
                .children(c.note.map(|n| div().text_color(color(p.muted)).child(n))),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(pane("diff-source-text", label(0), a, p.sel))
                .child(pane("diff-target-text", label(1), b, p.rev_tint)),
        )
        .into_any_element()
    }

    fn footer(&self, p: &Palette) -> Div {
        let count = self.diff.as_ref().map(|d| {
            format!(
                "{} of {} picked",
                self.picks.picked.len(),
                crate::model::text::plural(d.changes.len() as u64, "change")
            )
        });
        let have = |i: usize| self.models[i].is_some();
        let save = |id: &'static str, label: &'static str, i: usize, action: Box<dyn Action>| {
            if have(i) {
                button(id, label, None, ButtonKind::Ghost, action, p).into_any_element()
            } else {
                div().into_any_element()
            }
        };
        let any = |c: Choice| -> Segment {
            (
                match c {
                    Choice::PickAll => "All",
                    _ => "None",
                },
                false,
                Some(Box::new(DiffChoice(c))),
            )
        };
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
            .when(self.diff.is_some(), |d| {
                d.child(segmented(
                    "diff-pick-all",
                    vec![any(Choice::PickAll), any(Choice::PickNone)],
                    p,
                ))
            })
            .children(count.map(|c| div().text_color(color(p.muted)).child(c)))
            .children(self.note.clone().map(|n| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color(p.muted))
                    .child(n)
            }))
            .child(div().flex_1())
            .child(save(
                "diff-save-source",
                "Save source snapshot…",
                0,
                Box::new(SaveSourceSnapshot),
            ))
            .child(save(
                "diff-save-target",
                "Save target snapshot…",
                1,
                Box::new(SaveTargetSnapshot),
            ))
            .child(button(
                "diff-copy",
                "Copy script",
                Some(IconName::Copy),
                ButtonKind::Normal,
                Box::new(CopyDiffScript),
                p,
            ))
            .child(button(
                "diff-open",
                "Open script in SQL tab",
                Some(IconName::FileCode),
                ButtonKind::Primary,
                Box::new(OpenDiffScript),
                p,
            ))
    }
}

/// A group's name on the option bar.
fn short(g: schema_diff::Group) -> &'static str {
    match g {
        schema_diff::Group::Table => "Tables",
        schema_diff::Group::View => "Views",
        schema_diff::Group::Routine => "Routines",
        schema_diff::Group::Trigger => "Triggers",
        schema_diff::Group::Type => "Types",
    }
}

/// One side's model: an open connection's schema read whole, or a
/// snapshot file.
async fn read(side: Side, cx: &mut AsyncApp) -> Result<Arc<SchemaModel>, String> {
    let label = side.label();
    match side {
        Side::Connection {
            id,
            name,
            database,
            schema,
        } => {
            let events = cx
                .update(|cx| {
                    let handle = super::connection_handle(id, cx)?;
                    let b = cx.try_global::<Backend>()?;
                    Some(b.load(handle, CatalogRequest::Schema { database, schema }))
                })
                .ok_or_else(|| {
                    format!("{name} isn't connected: connect to it in the main window.")
                })?;
            match catalog(&events).await {
                Ok(CatalogData::Schema(m)) => {
                    let mut m = (*m).clone();
                    m.taken_ms = jiff::Timestamp::now().as_millisecond();
                    Ok(Arc::new(m))
                }
                Ok(_) => Err(format!("{label}: {}", DbError::ConnectionLost)),
                Err(e) => Err(format!("{label} couldn't be read: {e}")),
            }
        }
        Side::Snapshot(path) => {
            let text = cx
                .background_spawn(async move { std::fs::read_to_string(&path) })
                .await
                .map_err(|e| format!("{label} couldn't be read: {e}"))?;
            model::read_snapshot(&text).map(Arc::new)
        }
    }
}

impl Render for SchemaDiffWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        div()
            .key_context(SCHEMA_DIFF)
            .track_focus(&self.focus)
            .on_any_mouse_down(super::blank_click_keeps_focus(&self.focus))
            .on_action(cx.listener(Self::pick))
            .on_action(cx.listener(Self::compare_action))
            .on_action(cx.listener(Self::swap))
            .on_action(cx.listener(Self::previous))
            .on_action(cx.listener(Self::next))
            .on_action(cx.listener(Self::toggle))
            .on_action(cx.listener(Self::copy_script))
            .on_action(cx.listener(Self::open_script))
            .on_action(cx.listener(Self::save_source))
            .on_action(cx.listener(Self::save_target))
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .text_color(color(p.ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .child(window_title("Schema Diff", p))
            .children(
                self.error
                    .clone()
                    .map(|e| error_banner("The schemas couldn't be compared.", e, p)),
            )
            .child(self.sides_bar(p, cx))
            .child(self.options_bar(p, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.list_view(p, cx))
                    .child(self.texts(p)),
            )
            .child(self.footer(p))
    }
}

/// The window's size.
pub fn window_size() -> Size<Pixels> {
    size(px(WIDTH), px(HEIGHT))
}
