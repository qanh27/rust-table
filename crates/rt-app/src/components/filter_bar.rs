//! The filter bar: the editor's lines
//! (column · operator · value) and, when it is closed, the applied filters
//! as chips. The workspace keeps one per table tab, applies what it emits,
//! and forwards the bar's actions to it. In Raw SQL mode the editor
//! is one WHERE condition, taken only as a checked `RawWhere`.

use gpui_kit::assets::IconName;
use gpui_kit::base::input::InputEvent;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{ColumnType, TableRef};
use rt_sql::Dialect;
use rt_sql::filter::{Arity, Filter, Filters, Op, RawRefused, RawWhere};

use crate::components::popup::{self, Choice};
use crate::components::{ButtonKind, button};
use crate::shell::actions::{
    AddFilter, ApplyFilters, ClearFilters, FILTER_BAR, RemoveFilter, ShowFilters, ToggleRawFilter,
};
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, metrics, radius, type_scale};

/// The filters to apply (Apply, ↵, Clear, a quick filter).
pub struct Applied(pub Filters);

use crate::model::text::short;
/// The raw condition's chip is cut to this many.
const SHOWN_RAW: usize = 60;

struct Line {
    /// Index into the bar's columns.
    column: usize,
    op: Op,
    /// The value, and the second value of `between`.
    fields: [Entity<InputState>; 2],
    _enter: [Subscription; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Join,
    Column(usize),
    Op(usize),
}

pub struct FilterBar {
    /// The table's columns and their types as the catalog spells them.
    columns: Vec<(String, ColumnType)>,
    lines: Vec<Line>,
    any: bool,
    applied: Filters,
    editing: bool,
    open: Option<Open>,
    /// The sort, described for the chips line ("Sorted by total ↓").
    sorted: Option<String>,
    /// Where a raw condition goes: it is checked inside this table's
    /// SELECT. `None` (a MongoDB collection): no raw condition.
    dialect: Option<Dialect>,
    table: TableRef,
    /// The editor shows the raw condition, not the lines.
    raw: bool,
    /// The raw condition's field, made the first time it is shown.
    raw_field: Option<(Entity<InputState>, Subscription)>,
    /// Why the condition last applied was refused (cleared as it is edited).
    refused: Option<RawRefused>,
}

impl EventEmitter<Applied> for FilterBar {}

impl FilterBar {
    pub fn new(
        columns: Vec<(String, ColumnType)>,
        dialect: Option<Dialect>,
        table: TableRef,
    ) -> Self {
        FilterBar {
            columns,
            lines: Vec::new(),
            any: false,
            applied: Filters::default(),
            editing: false,
            open: None,
            sorted: None,
            dialect,
            table,
            raw: false,
            raw_field: None,
            refused: None,
        }
    }

    pub fn is_raw(&self) -> bool {
        self.raw
    }

    pub fn refused(&self) -> Option<RawRefused> {
        self.refused
    }

    /// The raw condition's field (made on first use).
    pub fn raw_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((f, _)) = &self.raw_field {
            return f.clone();
        }
        let field =
            cx.new(|cx| InputState::new(window, cx).placeholder("id > 10 AND status = 'open'"));
        let sub = cx.subscribe_in(&field, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.apply(cx),
            InputEvent::Change if this.refused.take().is_some() => cx.notify(),
            _ => {}
        });
        self.raw_field = Some((field.clone(), sub));
        field
    }

    /// "Raw SQL" / "Filter rows": the other editor; the lines and the
    /// condition are both kept.
    pub fn toggle_raw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialect.is_none() {
            return;
        }
        self.raw = !self.raw;
        self.refused = None;
        self.open = None;
        self.editing = true;
        self.focus_shown(window, cx);
    }

    /// Focuses the editor shown (the one hidden can't take keys): the raw
    /// condition, or the last line's value, a line added if there is none.
    fn focus_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = if self.raw {
            Some(self.raw_field(window, cx))
        } else {
            if self.lines.is_empty() {
                self.add_line(window, cx);
            }
            self.lines.last().map(|l| l.fields[0].clone())
        };
        if let Some(f) = field {
            f.update(cx, |f, cx| f.focus(window, cx));
        }
        cx.notify();
    }

    /// Whether the bar takes room: editing, or something applied.
    pub fn is_shown(&self) -> bool {
        self.editing || self.applied.is_active()
    }

    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn applied(&self) -> &Filters {
        &self.applied
    }

    pub fn set_sorted(&mut self, sorted: Option<String>) {
        self.sorted = sorted;
    }

    /// ⌘F: the editor, with a line to type in, its value field focused.
    pub fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = true;
        // An applied condition opens in Raw SQL.
        if self.applied.raw.is_some() {
            self.raw = true;
        }
        self.focus_shown(window, cx);
    }

    pub fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        self.open = None;
        self.refused = None;
        cx.notify();
    }

    /// "+ Filter": the first column with its first operator.
    pub fn add_line(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let op = self.ops(0).first().copied().unwrap_or(Op::IsNull);
        let mut field =
            |cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        let fields = [field(cx), field(cx)];
        let enter = |f: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>| {
            cx.subscribe_in(f, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.apply(cx);
                }
            })
        };
        let _enter = [enter(&fields[0], window, cx), enter(&fields[1], window, cx)];
        self.lines.push(Line {
            column: 0,
            op,
            fields,
            _enter,
        });
        self.editing = true;
        cx.notify();
        self.lines.len() - 1
    }

    /// Removes a line; true when none is left (the editor then has nothing
    /// to show, not even its buttons, so the caller closes it).
    pub fn remove_line(&mut self, line: usize, cx: &mut Context<Self>) -> bool {
        if line < self.lines.len() {
            self.lines.remove(line);
            self.open = None;
            cx.notify();
        }
        self.lines.is_empty()
    }

    /// A line's column; its operator stays if the new type offers it.
    pub fn set_column(&mut self, line: usize, column: usize, cx: &mut Context<Self>) {
        let ops = self.ops(column);
        let Some(l) = self.lines.get_mut(line) else {
            return;
        };
        l.column = column;
        if !ops.contains(&l.op) {
            l.op = ops.first().copied().unwrap_or(Op::IsNull);
        }
        cx.notify();
    }

    pub fn set_op(&mut self, line: usize, op: Op, cx: &mut Context<Self>) {
        if let Some(l) = self.lines.get_mut(line) {
            l.op = op;
            cx.notify();
        }
    }

    /// Types `values` into a line's fields (tests).
    pub fn set_values(
        &mut self,
        line: usize,
        values: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(l) = self.lines.get(line) else {
            return;
        };
        for (f, v) in l.fields.iter().zip(values) {
            let v = v.to_string();
            f.update(cx, |f, cx| f.set_value(v, window, cx));
        }
    }

    pub fn set_any(&mut self, any: bool, cx: &mut Context<Self>) {
        self.any = any;
        cx.notify();
    }

    /// The column called `name`, as the bar lists it.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|(n, _)| n == name)
    }

    /// The editor's lines as filters (incomplete ones included; they are
    /// left out when the SQL is built).
    pub fn edited(&self, cx: &App) -> Filters {
        let items = self
            .lines
            .iter()
            .filter_map(|l| {
                let (name, ty) = self.columns.get(l.column)?;
                let text = |i: usize| l.fields[i].read(cx).value().to_string();
                let given = |v: String| (!v.is_empty()).then_some(v);
                let values = match l.op.arity() {
                    Arity::None => Vec::new(),
                    Arity::One => given(text(0)).into_iter().collect(),
                    Arity::Two => match (given(text(0)), given(text(1))) {
                        (Some(a), Some(b)) => vec![a, b],
                        _ => Vec::new(),
                    },
                    Arity::List => text(0)
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect(),
                };
                Some(Filter {
                    column: name.clone(),
                    ty: ty.clone(),
                    op: l.op,
                    values,
                })
            })
            .collect();
        Filters {
            any: self.any,
            items,
            raw: None,
        }
    }

    /// Apply (or ↵): what the editor says becomes the tab's filters. In Raw
    /// SQL a condition that doesn't pass applies nothing and says why.
    pub fn apply(&mut self, cx: &mut Context<Self>) {
        let mut filters = self.edited(cx);
        if let (true, Some(dialect)) = (self.raw, &self.dialect) {
            let text = self
                .raw_field
                .as_ref()
                .map(|(f, _)| f.read(cx).value().to_string())
                .unwrap_or_default();
            match RawWhere::new(dialect, &self.table, &text) {
                Ok(Some(raw)) => filters.raw = Some(raw),
                // A blank condition: no filter.
                Ok(None) => filters = Filters::default(),
                Err(why) => {
                    self.refused = Some(why);
                    cx.notify();
                    return;
                }
            }
        }
        self.refused = None;
        self.applied = filters;
        cx.emit(Applied(self.applied.clone()));
        cx.notify();
    }

    /// Puts back the filters the rows were read with, sending nothing
    /// (the pending lines guard's Cancel).
    pub fn set_applied(&mut self, filters: Filters, cx: &mut Context<Self>) {
        self.applied = filters;
        cx.notify();
    }

    /// Clear: no filters, editor closed.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.lines.clear();
        self.any = false;
        self.editing = false;
        self.open = None;
        self.raw = false;
        self.raw_field = None;
        self.refused = None;
        self.applied = Filters::default();
        cx.emit(Applied(Filters::default()));
        cx.notify();
    }

    /// A cell's quick filter: `column` = `value`, or is NULL; applied at
    /// once. The editor stays as it was (open or closed).
    pub fn quick(
        &mut self,
        column: &str,
        value: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quick_lines(&[(column, value)], false, window, cx);
    }

    /// A followed foreign key: the bar becomes one line per key column
    /// (`column` = `value`), joined by AND, applied at once. False (and
    /// nothing applied) when a column isn't the table's.
    pub fn follow(
        &mut self,
        key: &[(&str, &str)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key: Vec<(&str, Option<&str>)> = key.iter().map(|&(c, v)| (c, Some(v))).collect();
        self.quick_lines(&key, true, window, cx)
    }

    /// Lines of `column` = `value` (or is NULL) added, in place of the
    /// others when `replace`, then applied. Nothing changes when a column
    /// isn't the table's; whether they were applied.
    fn quick_lines(
        &mut self,
        lines: &[(&str, Option<&str>)],
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(columns) = lines
            .iter()
            .map(|(c, _)| self.column_index(c))
            .collect::<Option<Vec<usize>>>()
        else {
            return false;
        };
        let editing = self.editing;
        // A quick filter is a line: it takes the place of a raw condition.
        self.raw = false;
        self.refused = None;
        if replace {
            self.lines.clear();
            self.any = false;
        }
        for (c, (_, value)) in columns.into_iter().zip(lines) {
            let line = self.add_line(window, cx);
            self.set_column(line, c, cx);
            match value {
                Some(v) => {
                    self.set_op(line, Op::Eq, cx);
                    self.set_values(line, &[v], window, cx);
                }
                None => self.set_op(line, Op::IsNull, cx),
            }
        }
        self.editing = editing;
        self.apply(cx);
        true
    }

    fn ops(&self, column: usize) -> &'static [Op] {
        self.columns
            .get(column)
            .map_or(&[], |(_, ty)| Op::for_category(ty.category))
    }

    fn toggle(&mut self, which: Open, cx: &mut Context<Self>) {
        self.open = if self.open == Some(which) {
            None
        } else {
            Some(which)
        };
        cx.notify();
    }

    fn popup(
        &self,
        which: Open,
        width: f32,
        current: String,
        choices: Vec<Choice<Self>>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id: ElementId = match which {
            Open::Join => "filter-join".into(),
            Open::Column(i) => ("filter-column", i).into(),
            Open::Op(i) => ("filter-op", i).into(),
        };
        let steps = popup::steps(&choices, cx);
        let menu = (self.open == Some(which))
            .then(|| popup::menu(choices, |this: &mut Self| this.open = None, p, cx));
        div().flex_none().w(px(width)).child(
            popup::trigger(id, div().truncate().child(current).into_any_element(), p)
                .on_key_down(steps)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(which, cx)))
                .when_some(menu, |d, m| d.child(m)),
        )
    }

    fn line(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let l = &self.lines[i];
        let several = self.lines.len() > 1;
        let last = i + 1 == self.lines.len();
        let join = if i == 0 && several {
            let choices = [false, true]
                .into_iter()
                .map(|any| {
                    Choice::new(
                        join_label(any).into_any_element(),
                        any == self.any,
                        std::rc::Rc::new(
                            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                                this.set_any(any, cx)
                            },
                        ),
                    )
                })
                .collect();
            self.popup(
                Open::Join,
                metrics::FILTER_JOIN,
                join_label(self.any).into(),
                choices,
                p,
                cx,
            )
            .into_any_element()
        } else if several {
            div()
                .flex_none()
                .w(px(metrics::FILTER_JOIN))
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let column_choices = self
            .columns
            .iter()
            .enumerate()
            .map(|(c, (name, ty))| {
                Choice::new(
                    div()
                        .flex()
                        .gap(px(metrics::SPACE[1]))
                        .child(div().font(fonts::ui(FontWeight::BOLD)).child(name.clone()))
                        .child(
                            div()
                                .text_color(color(p.faint))
                                .child(ty.engine_name.clone()),
                        )
                        .into_any_element(),
                    c == l.column,
                    std::rc::Rc::new(
                        move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                            this.set_column(i, c, cx)
                        },
                    ),
                )
            })
            .collect();
        let name = self
            .columns
            .get(l.column)
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        let op_choices = self
            .ops(l.column)
            .iter()
            .map(|&op| {
                Choice::new(
                    op.label().into_any_element(),
                    op == l.op,
                    std::rc::Rc::new(
                        move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                            this.set_op(i, op, cx)
                        },
                    ),
                )
            })
            .collect();
        let field = |f: &Entity<InputState>| {
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(f).with_size(Size::Small))
        };
        let values = match l.op.arity() {
            Arity::None => div().flex_1(),
            Arity::One | Arity::List => div().flex_1().flex().child(field(&l.fields[0])),
            Arity::Two => div()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .child(field(&l.fields[0]))
                .child(div().text_color(color(p.muted)).child("and"))
                .child(field(&l.fields[1])),
        };
        bar_line()
            .child(join)
            .child(self.popup(
                Open::Column(i),
                metrics::FILTER_COLUMN,
                name,
                column_choices,
                p,
                cx,
            ))
            .child(self.popup(
                Open::Op(i),
                metrics::FILTER_OP,
                l.op.label().to_string(),
                op_choices,
                p,
                cx,
            ))
            .child(values)
            .child(button(
                ("remove-filter", i),
                "",
                Some(IconName::Close),
                ButtonKind::Ghost,
                Box::new(RemoveFilter { line: i }),
                p,
            ))
            .when(last, |d| {
                d.when(self.dialect.is_some(), |d| {
                    d.child(button(
                        "raw-filter",
                        "Raw SQL",
                        None,
                        ButtonKind::Ghost,
                        Box::new(ToggleRawFilter),
                        p,
                    ))
                })
                .child(add_filter(p))
                .map(|d| clear_apply(d, p))
            })
    }

    /// Raw SQL: "WHERE", the condition's field, Filter rows, Clear, Apply;
    /// under it the reason, if the last Apply was refused.
    fn raw_editor(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let field = self.raw_field(window, cx);
        let line = bar_line()
            .child(
                div()
                    .font(fonts::mono(FontWeight::NORMAL))
                    .text_color(color(p.muted))
                    .child("WHERE"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font(fonts::mono(FontWeight::NORMAL))
                    .child(Input::new(&field).with_size(Size::Small)),
            )
            .child(button(
                "raw-filter",
                "Filter rows",
                None,
                ButtonKind::Ghost,
                Box::new(ToggleRawFilter),
                p,
            ))
            .map(|d| clear_apply(d, p));
        div()
            .flex()
            .flex_col()
            .child(line)
            .when_some(self.refused, |d, why| {
                d.child(
                    div()
                        .h(px(metrics::ROW))
                        .flex()
                        .items_center()
                        .gap(px(metrics::SPACE[0]))
                        .text_color(color(p.err))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size_3p5()
                                .text_color(color(p.err)),
                        )
                        .child(refused_text(why)),
                )
            })
    }

    /// The applied filters as chips, with the editor closed.
    fn chips(&self, p: &Palette) -> Div {
        if let Some(raw) = &self.applied.raw {
            return bar_line()
                .child(raw_chip(raw.text(), p))
                .child(div().flex_1())
                .children(self.sorted_label(p));
        }
        let active: Vec<&Filter> = self.applied.active().collect();
        bar_line()
            .when(active.len() > 1, |d| {
                d.child(
                    div()
                        .text_color(color(p.muted))
                        .child(join_label(self.applied.any)),
                )
            })
            .children(active.into_iter().enumerate().map(|(i, f)| chip(i, f, p)))
            .child(add_filter(p))
            .child(div().flex_1())
            .children(self.sorted_label(p))
    }

    /// "Sorted by …", `muted`, at the bar's right end.
    fn sorted_label(&self, p: &Palette) -> Option<Div> {
        self.sorted
            .clone()
            .map(|s| div().text_color(color(p.muted)).child(s))
    }
}

/// One row of the bar: an editor line or the chips.
fn bar_line() -> Div {
    div()
        .h(px(metrics::FILTER_BAR))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[1]))
}

fn add_filter(p: &Palette) -> impl IntoElement {
    button(
        "add-filter",
        "+ Filter",
        None,
        ButtonKind::Ghost,
        Box::new(AddFilter),
        p,
    )
}

/// The editor's Clear and Apply, at the end of its line.
fn clear_apply(d: Div, p: &Palette) -> Div {
    d.child(button(
        "clear-filters",
        "Clear",
        None,
        ButtonKind::Ghost,
        Box::new(ClearFilters),
        p,
    ))
    .child(button(
        "apply-filters",
        "Apply",
        None,
        ButtonKind::Primary,
        Box::new(ApplyFilters),
        p,
    ))
}

fn join_label(any: bool) -> &'static str {
    if any { "Any of" } else { "All of" }
}

/// The cell menu's quick filter: "Filter Rows
/// Where name = value" (its start, one line) or "… Is NULL".
pub fn quick_label(name: &str, v: &rt_core::Value) -> String {
    match v {
        rt_core::Value::Text(_) => {
            let start = v.grid_prefix(crate::model::text::SHOWN).unwrap_or_default();
            format!(
                "Filter Rows Where {name} = {}",
                short(&start.replace('\n', "↵"))
            )
        }
        _ => format!("Filter Rows Where {name} Is NULL"),
    }
}

/// A filter's values as a chip shows them.
fn shown(f: &Filter) -> String {
    let v = match f.op.arity() {
        Arity::None => String::new(),
        Arity::Two => f.values.join(" and "),
        Arity::List => f.values.join(", "),
        Arity::One => f.values.first().cloned().unwrap_or_default(),
    };
    short(&v)
}

/// The reason a raw condition wasn't applied.
pub fn refused_text(why: RawRefused) -> &'static str {
    match why {
        RawRefused::Statements => "Not applied: it holds more than one statement.",
        RawRefused::NotRead => {
            "Not applied: it would do more than read rows (FOR UPDATE, INTO, or a function that may write)."
        }
        RawRefused::Unbalanced => "Not applied: its parentheses don't match.",
        RawRefused::Unclosed => "Not applied: a quote or comment isn't closed.",
        RawRefused::Parameter => "Not applied: parameters can't be bound here; write the value in.",
        RawRefused::Executable => "Not applied: MySQL would run its /*! */ comment.",
    }
}

/// A raw condition cut to 60 characters with an ellipsis.
pub fn short_raw(text: &str) -> String {
    crate::model::text::cut(text, SHOWN_RAW)
}

/// The applied raw condition.
fn raw_chip(text: &str, p: &Palette) -> impl IntoElement {
    let shown = short_raw(text);
    chip_shell("filter-chip-raw", p)
        .child(div().text_color(color(p.muted)).child("WHERE"))
        .child(div().font(fonts::mono(FontWeight::NORMAL)).child(shown))
}

/// A chip's box; a click opens the editor.
fn chip_shell(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(metrics::ROW))
        .px(px(metrics::SPACE[2]))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[0]))
        .bg(color(p.panel))
        .border_1()
        .border_color(color(p.rule))
        .rounded(radius())
        .cursor_pointer()
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowFilters), cx))
}

/// One applied filter; a click opens the editor.
fn chip(i: usize, f: &Filter, p: &Palette) -> impl IntoElement {
    chip_shell(("filter-chip", i), p)
        .child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .child(f.column.clone()),
        )
        .child(div().text_color(color(p.muted)).child(f.op.label()))
        .child(shown(f))
}

impl Render for FilterBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *Theme::get(cx).palette();
        let bar = div()
            .key_context(FILTER_BAR)
            .flex_none()
            .flex()
            .flex_col()
            .px(px(metrics::SPACE[5]))
            .bg(color(p.ground))
            .border_b_1()
            .border_color(color(p.rule))
            .text_size(px(type_scale::BODY))
            .text_color(color(p.ink));
        if self.editing && self.raw {
            let raw = self.raw_editor(&p, window, cx);
            bar.child(raw)
        } else if self.editing {
            let lines: Vec<AnyElement> = (0..self.lines.len())
                .map(|i| self.line(i, &p, cx).into_any_element())
                .collect();
            bar.children(lines)
        } else {
            bar.child(self.chips(&p))
        }
    }
}
