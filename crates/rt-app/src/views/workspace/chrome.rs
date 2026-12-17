//! The window's bars: title bar, toolbar, object tabs, panels.

use super::*;

impl WorkspaceWindow {
    pub(super) fn title_bar(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        // Production chrome: a 2px `env-prod` rule.
        let prod = self.production_shown();
        let edge = if prod { 2. } else { 1. };
        let mut bar = div()
            .flex_none()
            .h(px(metrics::TITLE_BAR))
            .flex()
            .items_end()
            .gap(px(metrics::SPACE[0]))
            .pl(px(metrics::TRAFFIC_LIGHTS))
            .bg(color(p.chrome))
            .border_b(px(edge))
            .border_color(color(if prod { p.env_prod } else { p.rule }));
        for (i, c) in self.ws.connections.iter().enumerate() {
            let on = self.ws.active == Some(i);
            bar = bar.child(
                div()
                    .id(("connection-tab", i))
                    .h(px(if on { 32. + edge } else { 32. }))
                    .when(on, |d| d.mb(px(-edge)))
                    .px(px(metrics::SPACE[4]))
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[2]))
                    .border_1()
                    .border_b_0()
                    .rounded_t(radius())
                    .cursor_pointer()
                    .map(|d| {
                        if on {
                            d.bg(color(p.ground))
                                .border_color(color(p.rule))
                                .text_color(color(p.ink))
                                .font(fonts::ui(FontWeight::SEMIBOLD))
                        } else {
                            d.border_color(gpui_kit::transparent_black())
                                .text_color(color(p.muted))
                        }
                    })
                    .child(env_plate(c.cfg.env, p))
                    .child(c.cfg.name.clone())
                    .child(
                        div()
                            .id(("close-connection", i))
                            .child(
                                Icon::new(IconName::Close)
                                    .size_3()
                                    .text_color(color(p.faint)),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                // The tab's own click must not follow: it would
                                // make the closed connection's index current.
                                cx.stop_propagation();
                                let Some(c) = this.ws.connections.get(i) else {
                                    return;
                                };
                                let id = c.cfg.id;
                                this.request_close(Closing::Connection(id), window, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if i < this.ws.connections.len() {
                            this.ws.active = Some(i);
                            this.switched(window, cx);
                        }
                    })),
            );
        }
        bar
    }

    /// The row detail field's editor, when one is open there: the
    /// grid draws it, as it draws its cells' editors.
    pub(super) fn detail_editor(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<(usize, AnyElement)> {
        if !self.detail {
            return None;
        }
        let grid = self.active_grid()?;
        grid.update(cx, |s, cx| {
            let col = s.delegate().detail_column()?;
            let el =
                data_grid::detail_editor(s, col, row_detail::value_width(self.panes.right), p, cx)?;
            Some((col, el))
        })
    }

    /// The row detail panel: the active cell's row.
    pub(super) fn row_detail(
        &self,
        tv: &TableView,
        editor: Option<(usize, AnyElement)>,
        p: &Palette,
        cx: &App,
    ) -> AnyElement {
        let Some(grid) = &tv.grid else {
            return row_detail::empty(p).into_any_element();
        };
        let dg = grid.read(cx).delegate();
        let data = dg.data();
        let Some(row) = dg
            .active_cell()
            .and_then(|(r, _)| Some((r, data.rows.get(r)?)))
        else {
            return row_detail::empty(p).into_any_element();
        };
        let (r, values) = row;
        let table = self
            .ws
            .current()
            .and_then(|c| c.browsing().map(|t| t.name.clone()))
            .unwrap_or_default();
        let key: Vec<String> = data
            .columns
            .iter()
            .zip(values)
            .filter(|(c, _)| c.key)
            .map(|(_, v)| v.grid_text().map_or("NULL".into(), |t| t.into_owned()))
            .collect();
        let title = if key.is_empty() {
            format!("{table}, row {}", tv.pager.offset() + r as u64 + 1)
        } else {
            format!("{table} {}", key.join(", "))
        };
        let fields = data
            .columns
            .iter()
            .zip(values)
            .enumerate()
            .map(|(i, (c, v))| row_detail::Field {
                name: &c.name,
                hint: &c.hint,
                not_null: tv.not_null.contains(&c.name),
                value: dg.value(r, i).unwrap_or(v),
                staged: dg.staged(r, i).is_some(),
                column: i,
            })
            .collect();
        let null = crate::storage::settings::current(cx)
            .null_text
            .clone()
            .into();
        let referenced = self
            .browsing_key()
            .map(|k| self.referenced_lines(&k))
            .unwrap_or_default();
        row_detail::panel(title, fields, dg.is_editable(), editor, null, referenced, p)
            .into_any_element()
    }

    /// The cell viewer: a sheet over the window.
    pub(super) fn viewer_overlay(
        &self,
        window: &Window,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let v = self.sheet.as_ref().and_then(Sheet::viewer)?;
        let max_h = window.viewport_size().height * 0.6;
        let mono = || {
            div()
                .font(fonts::mono(FontWeight::NORMAL))
                .text_size(px(type_scale::CODE))
                .line_height(px(metrics::HEX_LINE))
        };
        let body = match &v.body {
            cell_view::Body::Null => div()
                .font(fonts::ui_italic(FontWeight::NORMAL))
                .text_color(color(p.null))
                .child(crate::storage::settings::current(cx).null_text.clone()),
            cell_view::Body::Text(t) => {
                let (part, note) = cell_view::drawn(t);
                div()
                    .child(mono().whitespace_normal().child(part.to_string()))
                    .when_some(note, |d, note| {
                        d.child(
                            div()
                                .mt(px(metrics::SPACE[2]))
                                .text_color(color(p.muted))
                                .child(note),
                        )
                    })
            }
            cell_view::Body::Hex(lines) => {
                mono().children(lines.iter().take(cell_view::DRAWN_CHARS / 16).map(|l| {
                    div()
                        .flex()
                        .gap(px(metrics::SPACE[4]))
                        .child(div().text_color(color(p.faint)).child(l.offset.clone()))
                        .child(div().w(px(metrics::HEX_COLUMN)).child(l.hex.clone()))
                        .child(div().text_color(color(p.muted)).child(l.ascii.clone()))
                }))
            }
        };
        let body = div()
            .id("cell-viewer-body")
            .max_h(max_h)
            .overflow_y_scroll()
            .when_some(v.problem.clone(), |d, problem| {
                d.child(
                    div()
                        .mb(px(metrics::SPACE[2]))
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_color(color(p.err))
                        .child(problem),
                )
            })
            .child(body)
            .into_any_element();
        let dialog = ConfirmDialog {
            width: 640.,
            other: if v.load.is_some() {
                let label = if v.loading {
                    "Loading…"
                } else {
                    "Load full value"
                };
                Some((label.into(), Box::new(LoadFullValue) as Box<dyn Action>))
            } else {
                v.stored
                    .is_some()
                    .then(|| ("Copy".into(), Box::new(CopyCellValue) as Box<dyn Action>))
            },
            ..ConfirmDialog::new(
                v.column.clone().into(),
                format!("{} · {}", v.hint, v.subtitle).into(),
                body,
                "Close".into(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| this.close_viewer(window, cx),
                Some(|this, window, cx| this.close_viewer(window, cx)),
            )
            .on_action(cx.listener(Self::copy_cell_value))
            .on_action(cx.listener(Self::load_full_value))
            .child(dialog.render(&v.focus, p))
            .into_any_element(),
        )
    }

    pub(super) fn toolbar(
        &self,
        pending: Option<usize>,
        editable: bool,
        p: &Palette,
    ) -> impl IntoElement {
        let crumb = self.ws.current().map(|c| {
            let tab = c.current_tab();
            let mut parts: Vec<SharedString> = Vec::new();
            if let Some(db) = &c.cfg.database {
                parts.push(db.clone().into());
            }
            if let Some(schema) = tab.and_then(|t| t.schema.clone()) {
                parts.push(schema.into());
            }
            let last: SharedString = tab
                .map_or_else(|| c.cfg.name.clone(), |t| t.name.clone())
                .into();
            let mut d = div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .text_size(px(type_scale::BREADCRUMB))
                .child(
                    Icon::new(match tab.map(|t| t.kind) {
                        Some(k) => icon(k),
                        None => IconName::Database,
                    })
                    .size_4()
                    .text_color(color(p.muted)),
                );
            for part in parts {
                d = d
                    .child(div().text_color(color(p.muted)).child(part))
                    .child(div().text_color(color(p.faint)).child("/"));
            }
            d.child(div().font(fonts::ui(FontWeight::BOLD)).child(last))
        });
        // On a SQL tab of a connected connection: whether a run reads or
        // asks (Cancel alone), or is paused at the row cap (Cancel and Run).
        let sql_tab = self
            .ws
            .current()
            .filter(|c| c.is_connected())
            .and_then(|c| c.current_tab())
            .filter(|t| t.kind == ObjectKind::Sql)
            .map(|t| match &t.activity {
                Activity::Running {
                    phase: Phase::Paused { .. },
                    ..
                } => SqlRun::Paused,
                Activity::Running { .. } => SqlRun::Busy,
                _ => SqlRun::Idle,
            });
        div()
            .flex_none()
            .h(px(metrics::TOOLBAR))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[1]))
            .px(px(metrics::SPACE[4]))
            .bg(color(p.ground))
            .border_b_1()
            .border_color(color(p.rule))
            .children(crumb)
            // Toolbar: the ghost SQL button opens a SQL tab (⌘E); Overview, the
            // database's map and objects. A document connection's is "Query",
            // a tab of shell statements, and its map's links are inferred.
            .when(
                self.ws
                    .current()
                    .is_some_and(|c| c.is_connected() && !c.runs_sql()),
                |d| {
                    d.child(div().w(px(metrics::SPACE[2])))
                        .child(button(
                            "new-sql-tab",
                            "Query",
                            Some(icon(ObjectKind::Sql)),
                            ButtonKind::Ghost,
                            Box::new(NewSqlTab),
                            p,
                        ))
                        .child(button(
                            "open-overview",
                            "Overview",
                            Some(icon(ObjectKind::Overview)),
                            ButtonKind::Ghost,
                            Box::new(OpenOverview),
                            p,
                        ))
                },
            )
            .when(self.ws.current().is_some_and(|c| c.runs_sql()), |d| {
                d.child(div().w(px(metrics::SPACE[2])))
                    .child(button(
                        "new-sql-tab",
                        "SQL",
                        Some(icon(ObjectKind::Sql)),
                        ButtonKind::Ghost,
                        Box::new(NewSqlTab),
                        p,
                    ))
                    .child(button(
                        "open-overview",
                        "Overview",
                        Some(icon(ObjectKind::Overview)),
                        ButtonKind::Ghost,
                        Box::new(OpenOverview),
                        p,
                    ))
                    .when(
                        self.ws
                            .current()
                            .and_then(|c| c.dialect())
                            .is_some_and(|d| d.has_users()),
                        |d| {
                            d.child(button(
                                "open-users",
                                "Users",
                                Some(icon(ObjectKind::Users)),
                                ButtonKind::Ghost,
                                Box::new(OpenUsers),
                                p,
                            ))
                        },
                    )
            })
            .child(div().flex_1())
            .when_some(pending, |d, n| {
                d.child(
                    div()
                        .px(px(metrics::SPACE[2]))
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_color(color(p.rev))
                        .child(crate::model::text::plural(n as u64, "pending line")),
                )
            })
            // A SQL tab's Run buttons, or Cancel while it runs.
            .when_some(sql_tab, |d, run| {
                let d = d.when(run != SqlRun::Idle, |d| {
                    d.child(button(
                        "cancel-query",
                        "Cancel",
                        Some(IconName::CircleStop),
                        ButtonKind::Normal,
                        Box::new(CancelQuery),
                        p,
                    ))
                });
                if run == SqlRun::Busy {
                    return d;
                }
                d.child(button(
                    "run-all",
                    "Run all",
                    Some(IconName::ListVideo),
                    ButtonKind::Ghost,
                    Box::new(RunAll),
                    p,
                ))
                .child(button(
                    "run-current",
                    "Run current",
                    Some(IconName::Play),
                    // Issue revision keeps the one primary while lines wait.
                    if pending.is_some() {
                        ButtonKind::Normal
                    } else {
                        ButtonKind::Primary
                    },
                    Box::new(RunStatement),
                    p,
                ))
            })
            .when(editable && pending.is_some(), |d| {
                d.child(button(
                    "discard-revision",
                    "Discard",
                    None,
                    ButtonKind::Normal,
                    Box::new(DiscardRevision),
                    p,
                ))
            })
            .when(editable, |d| {
                d.child(match pending {
                    Some(_) => button(
                        "issue-revision",
                        "Issue revision",
                        None,
                        ButtonKind::Primary,
                        Box::new(IssueRevision),
                        p,
                    ),
                    // In a SQL tab Run current is the one primary until
                    // lines wait.
                    None => button_off(
                        "issue-revision",
                        "Issue revision",
                        None,
                        if sql_tab.is_some() {
                            ButtonKind::Normal
                        } else {
                            ButtonKind::Primary
                        },
                        p,
                    ),
                })
            })
            .when(self.browsing_key().is_some(), |d| {
                d.child(button(
                    "toggle-row-detail",
                    "Row",
                    Some(IconName::PanelRight),
                    ButtonKind::Ghost,
                    Box::new(ToggleRowDetail),
                    p,
                ))
            })
    }

    pub(super) fn object_tabs(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let c = self.ws.current()?;
        if !c.is_connected() {
            return None;
        }
        let mut strip = div()
            .flex_none()
            .h(px(metrics::OBJECT_TABS))
            .flex()
            .items_end()
            .px(px(metrics::SPACE[3]))
            .bg(color(p.ground))
            .border_b_1()
            .border_color(color(p.rule));
        for (i, t) in c.tabs.iter().enumerate() {
            let on = c.active_tab == Some(i);
            strip = strip.child(
                div()
                    .id(("object-tab", i))
                    .group("object-tab")
                    .max_w(px(metrics::OBJECT_TAB_MAX))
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
                                .text_color(color(p.ink))
                                .font(fonts::ui(FontWeight::SEMIBOLD))
                        } else {
                            d.border_r_1()
                                .border_color(color(p.hair))
                                .text_color(color(p.muted))
                        }
                    })
                    .child(Icon::new(icon(t.kind)).size_3p5().text_color(color(if on {
                        p.line
                    } else {
                        p.muted
                    })))
                    .child(
                        match self
                            .renaming
                            .as_ref()
                            .filter(|r| r.tab == i && r.connection == c.cfg.id)
                        {
                            Some(r) => div()
                                .key_context(RENAME)
                                .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                                    this.renaming = None;
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                }))
                                .w(px(metrics::TAB_FIELD_W))
                                .h(px(metrics::TAB_FIELD_H))
                                .flex()
                                .items_center()
                                .px(px(metrics::SPACE[0]))
                                .bg(color(p.panel))
                                .border_1()
                                .border_color(color(p.focus))
                                .rounded(radius())
                                .child(
                                    Input::new(&r.field)
                                        .appearance(false)
                                        .with_size(Size::Small),
                                )
                                .into_any_element(),
                            None => div()
                                .min_w_0()
                                .truncate()
                                .child(t.name.clone())
                                .into_any_element(),
                        },
                    )
                    .child(
                        div()
                            .id(("close-object", i))
                            .when(!on, |d| {
                                d.invisible().group_hover("object-tab", |s| s.visible())
                            })
                            .child(
                                Icon::new(IconName::Close)
                                    .size_3()
                                    .text_color(color(p.faint)),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                // As the connection tab's ×: the tab's click
                                // would select the closed index.
                                cx.stop_propagation();
                                match this.ws.current_mut() {
                                    Some(c) if i < c.tabs.len() => c.active_tab = Some(i),
                                    _ => return,
                                }
                                this.close_tab(&CloseTab, window, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        match this.ws.current_mut() {
                            Some(c) if i < c.tabs.len() => c.active_tab = Some(i),
                            _ => return,
                        }
                        this.focus_shown_tab(window, cx);
                        if ev.click_count() == 2 {
                            this.start_rename(window, cx);
                        }
                        cx.notify();
                    }))
                    .map(|d| {
                        // A table tab's menu: Export…
                        if matches!(t.kind, ObjectKind::Table | ObjectKind::View) {
                            let focus = self.focus.clone();
                            return d
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(c) = this.ws.current_mut() {
                                            c.active_tab = Some(i);
                                        }
                                        cx.notify();
                                    }),
                                )
                                .context_menu(move |menu, _, _| {
                                    menu.action_context(focus.clone())
                                        .menu(label::EXPORT, Box::new(Export))
                                })
                                .into_any_element();
                        }
                        if t.kind != ObjectKind::Sql {
                            return d.into_any_element();
                        }
                        let focus = self.focus.clone();
                        let (id, name) = (c.cfg.id, t.name.clone());
                        d.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(c) = this.ws.current_mut() {
                                    c.active_tab = Some(i);
                                }
                                cx.notify();
                            }),
                        )
                        .context_menu(move |menu, _, cx| {
                            let saved = cx
                                .try_global::<History>()
                                .is_some_and(|h| h.is_saved(id, &name).unwrap_or(false));
                            menu.action_context(focus.clone())
                                .menu("Save Query", Box::new(SaveQuery))
                                .menu("Rename", Box::new(RenameSqlTab))
                                .separator()
                                .menu_with_disabled(
                                    "Delete Saved Query",
                                    Box::new(DeleteSavedQuery),
                                    !saved,
                                )
                        })
                        .into_any_element()
                    }),
            );
        }
        Some(strip)
    }
}

/// A SQL tab's run, as its toolbar buttons show it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqlRun {
    Idle,
    /// Reading, or waiting at its confirmation sheet.
    Busy,
    /// Paused at the row cap.
    Paused,
}

fn icon(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Table => IconName::Table2,
        ObjectKind::View => IconName::Eye,
        ObjectKind::Function => IconName::SquareFunction,
        ObjectKind::Sql => IconName::FileCode,
        ObjectKind::Overview => IconName::Network,
        ObjectKind::Users => IconName::User,
    }
}
