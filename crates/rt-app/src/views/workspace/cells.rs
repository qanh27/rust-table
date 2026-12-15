//! Single values: the cell viewer, full values, copying.

use super::*;

impl WorkspaceWindow {
    /// The active table tab's grid.
    /// The grid of the table tab shown.
    pub fn active_grid(&self) -> Option<Entity<TableState<DataGrid>>> {
        let key = self.browsing_key()?;
        self.tables.get(&key)?.grid.clone()
    }

    pub(super) fn view_cell(&mut self, _: &ViewCell, window: &mut Window, cx: &mut Context<Self>) {
        if self.browsing_key().is_none() {
            // A SQL tab: its shown result (2026-12-08; Space did nothing).
            return self.view_result_cell(window, cx);
        }
        let at = self
            .active_grid()
            .and_then(|g| g.read(cx).delegate().active_cell());
        if let Some((row, column)) = at {
            self.open_viewer(row, column, window, cx);
        }
    }

    /// The cell viewer on the active cell of the SQL tab's shown result:
    /// "Result 1, row 12"; a cut value loads whole by the row's key once
    /// the result has passed the row-key check (M3-12).
    fn view_result_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(out) = self.current_sql().and_then(|t| t.output.as_ref()) else {
            return;
        };
        let Some((shown, g)) = out.shown_grid() else {
            return;
        };
        let grid = g.grid.read(cx).delegate();
        let Some((row, column)) = grid.active_cell() else {
            return;
        };
        let data = grid.data();
        let (Some(col), Some(value)) = (
            data.columns.get(column),
            data.rows.get(row).and_then(|r| r.get(column)),
        ) else {
            return;
        };
        let load = matches!(value, Value::Truncated { .. })
            .then(|| result_value_query(g.table.as_ref()?, grid, row, column))
            .flatten();
        let place = format!("Result {}, row {}", shown + 1, row + 1);
        let viewer = CellViewer::new(col, value, place, load, cx.focus_handle());
        self.open_sheet(Sheet::Viewer(viewer), window, cx);
        cx.notify();
    }

    pub(super) fn edit_row_value(
        &mut self,
        a: &EditRowValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(grid) = self.active_grid() else {
            return;
        };
        if !data_grid::edit_in_detail(&grid, a.column, window, cx) {
            self.view_row_value(&ViewRowValue { column: a.column }, window, cx);
        }
        cx.notify();
    }

    pub(super) fn view_row_value(
        &mut self,
        a: &ViewRowValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = self
            .active_grid()
            .and_then(|g| g.read(cx).delegate().active_cell());
        if let Some((row, _)) = row {
            self.open_viewer(row, a.column, window, cx);
        }
    }

    /// The cell viewer on `row`'s value in data column `column`.
    pub fn open_viewer(
        &mut self,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let Some(tv) = self.tables.get(&key) else {
            return;
        };
        let Some(grid) = &tv.grid else { return };
        let data = grid.read(cx).delegate().data();
        let (Some(col), Some(value)) = (
            data.columns.get(column),
            data.rows.get(row).and_then(|r| r.get(column)),
        ) else {
            return;
        };
        let category = tv
            .columns
            .iter()
            .find(|(n, _)| *n == col.name)
            .map_or(rt_core::TypeCategory::Other, |(_, t)| t.category);
        let table = self
            .ws
            .current()
            .and_then(|c| c.browsing().map(|t| t.name.clone()))
            .unwrap_or_default();
        let place = format!("{table}, row {}", tv.pager.offset() + row as u64 + 1);
        let load = matches!(value, Value::Truncated { .. })
            .then(|| self.value_query(tv, data, row, &col.name))
            .flatten();
        let col = GridColumn {
            category,
            ..col.clone()
        };
        let viewer = CellViewer::new(&col, value, place, load, cx.focus_handle());
        self.open_sheet(Sheet::Viewer(viewer), window, cx);
        cx.notify();
    }

    /// The active tab's columns that can't be NULL (snapshots).
    pub fn set_not_null(&mut self, columns: &[&str]) {
        if let Some(tv) = self.browsing_key().and_then(|k| self.tables.get_mut(&k)) {
            tv.not_null = columns.iter().map(|c| c.to_string()).collect();
        }
    }

    /// The row detail panel on or off, and the active tab's active cell
    /// (snapshots and tests).
    pub fn set_row_detail(
        &mut self,
        on: bool,
        cell: Option<(usize, usize)>,
        cx: &mut Context<Self>,
    ) {
        self.detail = on;
        if let (Some(g), Some((row, col))) = (self.active_grid(), cell) {
            data_grid::select(&g, cx, |s| {
                s.click_cell(crate::grid::Pos { row, col }, false)
            });
        }
        cx.notify();
    }

    /// What ⌘C in the active grid copies (tests: the headless app's
    /// clipboard is the system's).
    pub fn selection_tsv(&self, cx: &App) -> Option<String> {
        self.active_grid()?.read(cx).delegate().selection_tsv()
    }

    /// The query that reads `column` of data row `row` whole, by the row
    /// key; `None` without a key.
    pub(super) fn value_query(
        &self,
        tv: &TableView,
        data: &GridData,
        row: usize,
        column: &str,
    ) -> Option<rt_sql::Sql> {
        let c = self.ws.current()?;
        let (Some(t), State::Connected { server, .. }) = (c.browsing(), &c.state) else {
            return None;
        };
        let key = tv.order.as_deref().filter(|k| !k.is_empty())?;
        let values = data.rows.get(row)?;
        let parts = key
            .iter()
            .map(|k| {
                let i = data.columns.iter().position(|c| c.name == *k)?;
                let (_, ty) = tv.columns.iter().find(|(n, _)| n == k)?;
                Some(rt_sql::write::KeyPart {
                    column: k,
                    ty,
                    value: values.get(i)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let d = rt_sql::Dialect::for_server(server);
        Some(rt_sql::write::value_query(
            &d,
            &c.table_ref(t),
            column,
            &parts,
        ))
    }

    /// "Load full value": the whole value, by the row's key, on the
    /// connection's metadata session.
    pub(super) fn load_full_value(
        &mut self,
        _: &LoadFullValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = match self.ws.current().map(|c| &c.state) {
            Some(State::Connected { handle, .. }) => *handle,
            _ => return,
        };
        let Some(v) = self
            .sheet
            .as_mut()
            .and_then(Sheet::viewer_mut)
            .filter(|v| !v.loading)
        else {
            return;
        };
        let (Some(sql), Some(b)) = (v.load.clone(), cx.try_global::<Backend>()) else {
            return;
        };
        let events = b.fetch_value(handle, sql.clone());
        v.loading = true;
        v.problem = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = fetch(&events).await;
            let _ = this.update(cx, |this, cx| {
                // Only the viewer it was asked for: closed since and another
                // cell's opened, that one keeps its own value.
                let Some(v) = this
                    .sheet
                    .as_mut()
                    .and_then(Sheet::viewer_mut)
                    .filter(|v| v.load.as_ref() == Some(&sql))
                else {
                    return;
                };
                v.loading = false;
                match result {
                    Ok(f) if f.rows().len() == 1 => {
                        let Some(value) = f.rows()[0].first() else {
                            return;
                        };
                        v.body = cell_view::body(value, v.category);
                        v.stored = cell_view::stored(value);
                        if let (Some(size), Some(at)) =
                            (cell_view::size(value, v.category), v.subtitle.rfind(" · "))
                        {
                            v.subtitle = format!("{} · {size}", &v.subtitle[..at]);
                        }
                        v.load = None;
                    }
                    Ok(f) if f.rows().is_empty() => {
                        v.problem = Some("No row has this key any more.".into());
                    }
                    Ok(f) => {
                        v.problem = Some(format!(
                            "{} rows have this key, so none is shown.",
                            f.rows().len()
                        ));
                    }
                    Err(e) => {
                        v.problem = Some(match connect_result::failed(&e) {
                            connect_result::Note::Failed { title, hint, .. } => {
                                format!("{title} {hint}")
                            }
                            connect_result::Note::Ok(t) => t,
                        })
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The open viewer's column and body (tests).
    pub fn viewer(&self) -> Option<(&str, &cell_view::Body)> {
        self.sheet
            .as_ref()
            .and_then(Sheet::viewer)
            .map(|v| (v.column.as_str(), &v.body))
    }

    pub(super) fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if take_sheet(&mut self.sheet, Sheet::into_viewer).is_some() {
            let shown = || {
                let out = self.current_sql()?.output.as_ref()?;
                Some(out.shown_grid()?.1.grid.clone())
            };
            if let Some(g) = self.active_grid().or_else(shown) {
                data_grid::focus(&g, window, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn copy_cell_value(
        &mut self,
        _: &CopyCellValue,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = self
            .sheet
            .as_ref()
            .and_then(Sheet::viewer)
            .and_then(|v| v.stored.clone())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
}

/// The query that reads data column `column` of a result's row `row` whole,
/// by the row key its check found (M3-12); `None` before or without one.
fn result_value_query(
    table: &rt_core::TableRef,
    grid: &DataGrid,
    row: usize,
    column: usize,
) -> Option<rt_sql::Sql> {
    let e = grid.editable()?;
    let values = grid.data().rows.get(row)?;
    let parts = e
        .changes
        .key()
        .iter()
        .map(|&i| {
            let c = e.columns.get(i)?.as_ref()?;
            Some(rt_sql::write::KeyPart {
                column: &c.name,
                ty: &c.ty,
                value: values.get(i)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    // The table's name for it: the result may call it something else.
    let name = &e.columns.get(column)?.as_ref()?.name;
    Some(rt_sql::write::value_query(&e.dialect, table, name, &parts))
}

impl CellViewer {
    /// The viewer on `value` of `col`, found at `place` ("orders, row 12");
    /// `load` reads a cut value whole.
    fn new(
        col: &GridColumn,
        value: &Value,
        place: String,
        load: Option<rt_sql::Sql>,
        focus: FocusHandle,
    ) -> Self {
        let category = col.category;
        let subtitle = match cell_view::size(value, category) {
            Some(size) => format!("{place} · {size}"),
            None => place,
        };
        let cut = matches!(value, Value::Truncated { .. });
        let subtitle = if cut && load.is_none() {
            format!("{subtitle} · no row key to load the rest")
        } else {
            subtitle
        };
        CellViewer {
            column: col.name.clone(),
            hint: col.hint.clone(),
            subtitle,
            body: cell_view::body(value, category),
            stored: (!cut).then(|| cell_view::stored(value)).flatten(),
            focus,
            load,
            loading: false,
            problem: None,
            category,
        }
    }
}
