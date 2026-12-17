//! The structure view of a table.

use super::*;

impl WorkspaceWindow {
    /// The active tab's key when it shows a table's rows.
    pub(super) fn browsing_key(&self) -> Option<String> {
        let c = self.ws.current()?;
        c.is_connected()
            .then(|| c.browsing().map(|t| c.table_key(t)))
            .flatten()
    }

    /// The active tab's key when it shows a table's or view's structure.
    pub(super) fn structure_key(&self) -> Option<String> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        (c.is_connected() && t.structure && matches!(t.kind, ObjectKind::Table | ObjectKind::View))
            .then(|| c.table_key(t))
    }

    /// The active tab's structure and DDL, the first time it is shown: both
    /// on the metadata session, the DDL second.
    pub(super) fn ensure_structure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.structure_key() else {
            return;
        };
        if self.structures.contains_key(&key) {
            return;
        }
        let Some(c) = self.ws.current() else { return };
        let Some(t) = c.current_tab() else {
            return;
        };
        // No dialect: a collection, its "DDL" the shell's calls, as read.
        let d = c.dialect();
        let (Some(handle), Some(b)) = (c.handle(), cx.try_global::<Backend>()) else {
            return;
        };
        let table = c.table_ref(t);
        // A table tab (or anything else) that read it since the schema last
        // changed: the service has it, and no statement is sent
        // (it was always read again).
        let request = CatalogRequest::Table(table.clone());
        let cached = match b.service.cached(handle, &request) {
            Some(CatalogData::Table(s)) => Some(s),
            _ => None,
        };
        let structure = cached.is_none().then(|| b.load(handle, request));
        let access = d
            .as_ref()
            .is_some_and(|d| d.has_users())
            .then(|| b.load(handle, CatalogRequest::Access(table.clone())));
        let file = match &c.cfg.endpoint {
            rt_core::Endpoint::File(path)
                if table.database.as_deref().is_none_or(|d| d == "main") =>
            {
                Some(path.clone())
            }
            _ => None,
        };
        let ddl = b.load(handle, CatalogRequest::Ddl(table));
        self.structures.insert(
            key.clone(),
            StructureView {
                loading: true,
                ..Default::default()
            },
        );
        cx.spawn_in(window, async move |this, cx| {
            let schema = match (cached, &structure) {
                (Some(s), _) => Ok(s),
                (None, Some(events)) => table_schema(events).await,
                (None, None) => Err(DbError::ConnectionLost),
            };
            let shown = schema.clone();
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(sv) = this.structures.get_mut(&key) {
                    sv.loading = false;
                    match shown {
                        Ok(s) => set_sections(sv, &s, window, cx),
                        Err(e) => sv.failed = Some(e),
                    }
                    cx.notify();
                }
            });
            let Ok(schema) = schema else { return };
            let access = match &access {
                Some(events) => Some(catalog(events).await),
                None => None,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(sv) = this.structures.get_mut(&key) else {
                    return;
                };
                use crate::model::workspace::structure::{access_sections, file_section};
                match (access, &file) {
                    (Some(Ok(CatalogData::Access(a))), _) => {
                        sv.note = a.unknown.clone();
                        push_sections(sv, access_sections(&a), window, cx);
                    }
                    (Some(Ok(_)), _) => {}
                    (Some(Err(e)), _) => {
                        sv.note = Some(format!("Your access couldn't be read: {e}."));
                    }
                    (None, Some(path)) => {
                        let readable = std::fs::File::open(path).is_ok();
                        // Opened for writing, nothing written.
                        let writable = std::fs::OpenOptions::new().write(true).open(path).is_ok();
                        push_sections(sv, vec![file_section(readable, writable)], window, cx);
                    }
                    (None, None) => {}
                }
                cx.notify();
            });
            let text = match catalog(&ddl).await {
                Ok(CatalogData::Ddl(server)) => match &d {
                    Some(d) => rt_sql::ddl::text(d, &schema, server),
                    None => server.ok_or(DbError::ConnectionLost),
                },
                Ok(_) => Err(DbError::ConnectionLost),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(sv) = this.structures.get_mut(&key) {
                    sv.ddl = Some(text);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// The active tab's structure from `schema` and `ddl`, without asking
    /// the server (snapshots).
    pub fn show_structure(
        &mut self,
        schema: &rt_core::TableSchema,
        ddl: Option<Result<String, DbError>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.structure_key() else {
            return;
        };
        let mut sv = StructureView {
            ddl,
            ..Default::default()
        };
        set_sections(&mut sv, schema, window, cx);
        self.structures.insert(key, sv);
        cx.notify();
    }

    /// The shown structure's sections as text (tests): label, then each
    /// row's cells (`None` for NULL).
    pub fn structure_sections(&self, cx: &App) -> Vec<(&'static str, Vec<Vec<Option<String>>>)> {
        let Some(sv) = self.structure_key().and_then(|k| self.structures.get(&k)) else {
            return Vec::new();
        };
        sv.sections
            .iter()
            .map(|(title, _, grid)| {
                let rows = grid.as_ref().map_or_else(Vec::new, |g| {
                    g.read(cx)
                        .delegate()
                        .data()
                        .rows
                        .iter()
                        .map(|r| r.iter().map(|v| v.as_text().map(str::to_string)).collect())
                        .collect()
                });
                (*title, rows)
            })
            .collect()
    }

    /// The shown structure's DDL (tests); `None` while it loads.
    pub fn structure_ddl(&self) -> Option<Result<&str, &DbError>> {
        let sv = self.structure_key().and_then(|k| self.structures.get(&k))?;
        sv.ddl.as_ref().map(|r| r.as_deref())
    }

    /// The active table tab shows its structure (`on`) or its rows.
    pub fn set_structure(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.ws.set_structure(on) {
            cx.notify();
        }
    }

    pub(super) fn show_data(&mut self, _: &ShowData, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_view(false, window, cx);
    }

    pub(super) fn show_structure_action(
        &mut self,
        _: &ShowStructure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view(true, window, cx);
    }

    /// Data | Structure from the toggle or ⌘[ ⌘]: the view that held the
    /// focus (its grid) goes, so the workspace takes it; otherwise its keys
    /// (⌘E, ⌘F…) would reach nothing.
    pub(super) fn switch_view(
        &mut self,
        structure: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_structure(structure, cx);
        self.focus.focus(window, cx);
    }

    pub(super) fn copy_ddl(&mut self, _: &CopyDdl, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(Ok(text)) = self.structure_ddl() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        }
    }

    /// A table tab's Structure: sections, DDL, and the bar with the toggle.
    pub(super) fn structure_body(&self, sv: &StructureView, p: &Palette) -> AnyElement {
        let content = if sv.loading {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(metrics::SPACE[4]))
                .pt(px(metrics::SPACE[5]))
                .child(
                    div()
                        .px(px(metrics::SPACE[5]))
                        .text_color(color(p.muted))
                        .child("Loading structure…"),
                )
                .child(skeleton_bars(p))
                .into_any_element()
        } else if sv.failed.is_some() {
            div().flex_1().into_any_element()
        } else {
            let label = |title: &str, n: Option<usize>| {
                group_label(title, n, p)
                    .px(px(0.))
                    .pt(px(0.))
                    .mb(px(metrics::SPACE[2]))
            };
            let mut col = div()
                .id("structure")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(metrics::SPACE[6]))
                .flex()
                .flex_col()
                .gap(px(metrics::SPACE[6]));
            for (title, n, grid) in &sv.sections {
                col = col.child(
                    div().child(label(title, Some(*n))).child(match grid {
                        // The grid at full height: header, rows, and room for
                        // its horizontal scrollbar.
                        Some(g) => div()
                            .h(px(metrics::GRID_HEADER
                                + metrics::ROW * *n as f32
                                + metrics::SPACE[3]))
                            .child(data_grid::grid(g))
                            .into_any_element(),
                        None => div()
                            .text_color(color(p.muted))
                            .child("None")
                            .into_any_element(),
                    }),
                );
            }
            if let Some(note) = &sv.note {
                col = col.child(div().text_color(color(p.muted)).child(note.clone()));
            }
            let ddl = match &sv.ddl {
                None => div()
                    .text_color(color(p.muted))
                    .child("Loading DDL…")
                    .into_any_element(),
                Some(Err(e)) => {
                    let (title, hint) = match connect_result::failed(e) {
                        connect_result::Note::Failed { title, hint, .. } => (title, hint),
                        connect_result::Note::Ok(t) => (t, String::new()),
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(metrics::NUDGE))
                        .child(
                            div()
                                .font(fonts::ui(FontWeight::BOLD))
                                .text_color(color(p.err))
                                .child(title),
                        )
                        .child(div().text_color(color(p.muted)).child(hint))
                        .into_any_element()
                }
                Some(Ok(text)) => crate::components::code_box(type_scale::CODE_DDL, p)
                    .id("structure-ddl")
                    .overflow_x_scroll()
                    .p(px(metrics::SPACE[3]))
                    .whitespace_nowrap()
                    .child(text.clone())
                    .into_any_element(),
            };
            col = col.child(
                div()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .mb(px(metrics::SPACE[2]))
                            .child(label("DDL", None).flex_1().mb(px(0.)))
                            .when(matches!(sv.ddl, Some(Ok(_))), |d| {
                                d.child(button(
                                    "copy-ddl",
                                    "Copy DDL",
                                    Some(IconName::Copy),
                                    ButtonKind::Ghost,
                                    Box::new(CopyDdl),
                                    p,
                                ))
                            }),
                    )
                    .child(ddl),
            );
            col.into_any_element()
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .children(sv.failed.as_ref().map(|e| {
                let (title, hint) = match connect_result::failed(e) {
                    connect_result::Note::Failed { title, hint, .. } => (title, hint),
                    connect_result::Note::Ok(t) => (t, String::new()),
                };
                error_banner(title, hint, p).child(button(
                    "reload-structure",
                    "Retry",
                    None,
                    ButtonKind::Normal,
                    Box::new(ReloadPage),
                    p,
                ))
            }))
            .child(content)
            .child(
                bottom_bar(p)
                    .child(view_toggle(true, p))
                    .when(!sv.loading && sv.failed.is_none(), |d| {
                        d.child(crate::model::text::plural(sv.columns as u64, "column"))
                    }),
            )
            .into_any_element()
    }
}

/// A Structure view's grids, from `schema`.
fn set_sections(
    sv: &mut StructureView,
    schema: &rt_core::TableSchema,
    window: &mut Window,
    cx: &mut App,
) {
    sv.columns = schema.columns.len();
    sv.sections.clear();
    push_sections(
        sv,
        crate::model::workspace::structure::sections(schema),
        window,
        cx,
    );
}

/// Adds `sections` after those shown, each as a read-only grid.
fn push_sections(
    sv: &mut StructureView,
    sections: Vec<crate::model::workspace::structure::Section>,
    window: &mut Window,
    cx: &mut App,
) {
    sv.sections.extend(sections.into_iter().map(|s| {
        let n = s.data.rows.len();
        let grid = (n > 0).then(|| {
            DataGrid::state(
                s.data,
                crate::model::grid::Layout::default(),
                None,
                window,
                cx,
            )
        });
        (s.title, n, grid)
    }));
}
