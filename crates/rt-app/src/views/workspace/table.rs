//! Browsing a table: loading its rows, and drawing them.

use super::*;

impl WorkspaceWindow {
    /// The active table tab's first page, the first time it is shown.
    pub(super) fn ensure_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let size = crate::storage::settings::current(cx).page_size;
        if let Some(tv) = self.tables.get_mut(&key) {
            // Rows per page changed (Settings): the first page again, once
            // nothing is loading and no line is pending.
            let pending = tv
                .grid
                .as_ref()
                .and_then(|g| g.read(cx).delegate().changes().map(|c| !c.is_empty()))
                .unwrap_or(false);
            if tv.pager.size != size && !tv.loading && !pending {
                tv.pager.size = size;
                tv.pager.page = 0;
                self.load_page(&key, 0, window, cx);
            } else if let Some(page) = tv.stale.filter(|_| !tv.loading) {
                self.load_page(&key, page, window, cx);
            }
            return;
        }
        let estimate = self
            .ws
            .current()
            .and_then(|c| Some(c.estimate(c.browsing()?)))
            .flatten();
        let tv = self.table_view(&key, Pager::new(estimate, size), window, cx);
        self.tables.insert(key.clone(), tv);
        self.load_page(&key, 0, window, cx);
    }

    /// The active table tab showing `data` without asking the server
    /// (snapshots).
    pub fn show_rows(
        &mut self,
        data: GridData,
        pager: Pager,
        sort: Vec<SortKey>,
        columns: Vec<(String, ColumnType)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let mut tv = self.table_view(&key, pager, window, cx);
        tv.order = Some(
            data.columns
                .iter()
                .filter(|c| c.key)
                .map(|c| c.name.clone())
                .collect(),
        );
        tv.columns = columns;
        // A bar already made (and what it applied) stays.
        if let Some(old) = self.tables.remove(&key) {
            tv.bar = old.bar;
            tv._bar_events = old._bar_events;
        }
        let page = (tv.pager.page + 1).to_string();
        tv.page_field
            .update(cx, |s, cx| s.set_value(page, window, cx));
        let grid = DataGrid::state(data, Default::default(), None, window, cx);
        data_grid::set_sort(&grid, sort.clone(), cx);
        tv._grid_events = Some(watch(&grid, cx));
        tv.grid = Some(grid);
        tv.sort = sort;
        self.tables.insert(key, tv);
        cx.notify();
    }

    pub(super) fn table_view(
        &mut self,
        key: &str,
        pager: Pager,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TableView {
        let page_field = cx.new(|cx| InputState::new(window, cx));
        let _page_events = cx.subscribe_in(&page_field, window, {
            let key = key.to_string();
            move |this, input, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let typed = input.read(cx).value().to_string();
                    this.jump_to_page(&key, &typed, window, cx);
                }
            }
        });
        TableView {
            grid: None,
            estimate: pager.estimate,
            pager,
            order: None,
            sort: Vec::new(),
            columns: Vec::new(),
            bar: None,
            _bar_events: None,
            filters: Default::default(),
            not_null: Vec::new(),
            schema: None,
            access: None,
            _grid_events: None,
            loading: false,
            stale: None,
            failed: None,
            page_field,
            _page_events,
        }
    }

    /// Loads page `page` of the active tab's table: its row key first (from
    /// the structure, cached), then the page in key order.
    pub(super) fn load_page(
        &mut self,
        key: &str,
        page: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing to load from (snapshots): the page shown stays as it is.
        if cx.try_global::<Backend>().is_none() {
            return;
        }
        let shown = self
            .ws
            .current()
            .and_then(|c| match (c.browsing(), &c.state) {
                (Some(t), State::Connected { handle, server }) if c.table_key(t) == key => {
                    Some((*handle, rt_sql::Dialect::for_server(server), c.table_ref(t)))
                }
                _ => None,
            });
        let Some(tv) = self.tables.get_mut(key) else {
            return;
        };
        let Some((handle, dialect, table)) = shown else {
            // Not in front now: loaded when it is (`ensure_rows`), never
            // left "Loading" or showing rows from before a write.
            tv.stale = Some(page);
            tv.loading = false;
            return;
        };
        tv.stale = None;
        tv.loading = true;
        tv.failed = None;
        let key = key.to_string();
        let Some(order) = tv.order.clone() else {
            let Some(b) = cx.try_global::<Backend>() else {
                return;
            };
            // Engines with users say what this one may do (SQLite: none).
            let access = dialect
                .is_some_and(|d| d.has_users())
                .then(|| b.load(handle, CatalogRequest::Access(table.clone())));
            let events = b.load(handle, CatalogRequest::Table(table));
            cx.spawn_in(window, async move |this, cx| {
                // A structure that can't be read still pages, unordered.
                let (order, columns, not_null, schema) = match table_schema(&events).await {
                    Ok(s) => (
                        crate::model::grid::pager::page_order(&s),
                        s.columns
                            .iter()
                            .map(|c| (c.name.clone(), c.ty.clone()))
                            .collect(),
                        s.columns
                            .iter()
                            .filter(|c| !c.nullable)
                            .map(|c| c.name.clone())
                            .collect(),
                        Some(s),
                    ),
                    _ => (Vec::new(), Vec::new(), Vec::new(), None),
                };
                // Not readable: editing goes on, and the server refuses.
                let access = match &access {
                    Some(events) => match catalog(events).await {
                        Ok(CatalogData::Access(a)) => Some(a),
                        _ => None,
                    },
                    None => None,
                };
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(tv) = this.tables.get_mut(&key) {
                        tv.access = access;
                        tv.order = Some(order);
                        tv.columns = columns;
                        tv.not_null = not_null;
                        tv.schema = schema;
                        // A followed key: its filter loads the first page.
                        let followed = this
                            .follows
                            .remove(&key)
                            .is_some_and(|v| this.apply_follow(&key, &v, window, cx));
                        if !followed {
                            this.load_page(&key, page, window, cx);
                        }
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        };
        let sort = tv.sort.clone();
        let filters = applied(tv, cx);
        let read = rt_service::Read::Page {
            rows: rt_service::Rows {
                table,
                filters,
                sort: sort.clone(),
                key: order,
            },
            limit: tv.pager.size,
            offset: crate::model::grid::pager::offset(page, tv.pager.size),
        };
        self.read(read, window, cx, move |this, result, _, window, cx| {
            this.page_loaded(&key, page, sort, result, window, cx);
        });
    }

    pub(super) fn page_loaded(
        &mut self,
        key: &str,
        page: u64,
        sort: Vec<SortKey>,
        result: Result<Fetched, DbError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The page's own connection, not the one in front now.
        let owner = self.tab_of(key).map(|(c, _)| c);
        let server = match owner.map(|c| &c.state) {
            Some(State::Connected { server, .. }) => Some(*server),
            _ => None,
        };
        // Safe mode Read only: the page isn't editable.
        let refused = owner.is_some_and(|c| crate::model::grid::read_only::refused(&c.cfg));
        let Some(tv) = self.tables.get_mut(key) else {
            return;
        };
        tv.loading = false;
        let fetched = match result {
            Ok(f) => f.into_first(),
            Err(e) => {
                tv.failed = Some(e);
                return;
            }
        };
        // Another page or another order: start at its first row. The same
        // page read again (Refresh, after a revision) stays where it was.
        let moved = tv.pager.page != page
            || tv
                .grid
                .as_ref()
                .is_some_and(|g| g.read(cx).delegate().sort() != sort.as_slice());
        tv.pager.page = page;
        tv.pager.rows = Some(fetched.rows.len());
        if tv.columns.is_empty() {
            tv.columns = fetched
                .columns
                .iter()
                .map(|m| (m.name.clone(), m.ty.clone()))
                .collect();
            tv.not_null = fetched
                .columns
                .iter()
                .filter(|m| m.nullable == Some(false))
                .map(|m| m.name.clone())
                .collect();
        }
        if let Some(bar) = &tv.bar {
            let sorted = sorted_text(&sort);
            bar.update(cx, |b, _| b.set_sorted(sorted));
        }
        let order = tv.order.clone().unwrap_or_default();
        tv.page_field
            .update(cx, |s, cx| s.set_value((page + 1).to_string(), window, cx));
        let data = GridData {
            columns: fetched
                .columns
                .iter()
                .map(|m| GridColumn {
                    link: tv.schema.as_ref().is_some_and(|s| {
                        s.foreign_keys.iter().any(|f| f.columns.contains(&m.name))
                    }),
                    ..GridColumn::from_meta(m, order.contains(&m.name))
                })
                .collect(),
            rows: fetched.rows,
        };
        match &tv.grid {
            Some(grid) => data_grid::set_data(grid, data, window, cx),
            None => {
                let store = cx.try_global::<crate::storage::store::Store>().cloned();
                let layout = store
                    .as_ref()
                    .and_then(|s| s.load_state().ok())
                    .map(|l| l.value.layout(key))
                    .unwrap_or_default();
                let save: OnLayout = Rc::new({
                    let key = key.to_string();
                    move |layout, _| {
                        let Some(store) = &store else { return };
                        let saved = store.load_state().and_then(|l| {
                            let mut state = l.value;
                            state.set_layout(&key, layout.clone());
                            store.save_state(&state)
                        });
                        if let Err(e) = saved {
                            tracing::warn!("column layout not saved: {e:#}");
                        }
                    }
                });
                let grid = DataGrid::state(data, layout, Some(save), window, cx);
                tv._grid_events = Some(watch(&grid, cx));
                tv.grid = Some(grid);
            }
        }
        if let Some(grid) = &tv.grid {
            data_grid::set_sort(grid, sort, cx);
            if moved {
                data_grid::scroll_to_top(grid, cx);
            }
            match (&tv.schema, server) {
                _ if refused => data_grid::set_read_only(grid, cx),
                _ if tv.access.as_ref().is_some_and(|a| !a.may_change()) => {
                    data_grid::set_read_only(grid, cx)
                }
                (Some(schema), Some(server)) => {
                    editable(grid, schema, server, cx);
                    if let Some(a) = &tv.access {
                        let locked = grid
                            .read(cx)
                            .delegate()
                            .data()
                            .columns
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| !a.may_update(&c.name))
                            .map(|(i, _)| i)
                            .collect();
                        data_grid::set_locked(grid, locked, cx);
                    }
                }
                _ => {}
            }
        }
    }

    /// A table tab's body: error banner, grid (or loading), pager.
    pub(super) fn table_body(&self, tv: &TableView, p: &Palette, cx: &App) -> AnyElement {
        let bar = tv.bar.as_ref().filter(|b| b.read(cx).is_shown());
        let filters = applied(tv, cx);
        let over = over_grid(tv, &filters);
        let name = self
            .ws
            .current()
            .and_then(|c| c.browsing())
            .map_or_else(String::new, |t| t.name.clone());
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .children(bar.cloned())
            .children(
                self.page_read_only(tv, cx)
                    .map(|why| crate::components::read_only_banner(why, p)),
            )
            .children(tv.failed.as_ref().map(|e| {
                let (title, hint) = match connect_result::failed(e) {
                    connect_result::Note::Failed { title, hint, .. } => (title, hint),
                    connect_result::Note::Ok(t) => (t, String::new()),
                };
                error_banner(title, hint, p).child(button(
                    "reload-page",
                    "Retry",
                    None,
                    ButtonKind::Normal,
                    Box::new(ReloadPage),
                    p,
                ))
            }))
            .child(match &tv.grid {
                // The empty state lies over the grid's body, so the header
                // stays and the grid keeps the focus the actions start from.
                Some(g) => div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(data_grid::grid(g))
                    .when(over == Some(Over::NoMatch), |d| {
                        d.child(no_rows_match(&filters, p))
                    })
                    .when(over == Some(Over::Empty), |d| {
                        d.child(empty_table(&name, p))
                    })
                    .into_any_element(),
                None if tv.loading => div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(metrics::SPACE[4]))
                    .pt(px(metrics::SPACE[5]))
                    .child(
                        div()
                            .px(px(metrics::SPACE[5]))
                            .text_color(color(p.muted))
                            .child("Loading table…"),
                    )
                    .child(skeleton_bars(p))
                    .into_any_element(),
                None => div().flex_1().into_any_element(),
            })
            .child(self.pager_bar(tv, p))
            .into_any_element()
    }
}

/// Tells the workspace of the grid's changes while the row detail panel
/// is open, so it follows the selection.
/// A table's page is editable when the table is a table (not a view) with
/// a row key whose columns are all on the page.
fn editable(
    grid: &Entity<TableState<DataGrid>>,
    schema: &rt_core::TableSchema,
    server: rt_core::ServerInfo,
    cx: &mut App,
) {
    // A collection's documents have no dialect: their fields are typed
    // as BSON, and their key is `_id`.
    let dialect = rt_sql::Dialect::for_server(&server);
    if schema.kind != rt_core::TableKind::Table {
        return;
    }
    // Copy As SQL INSERT: a table's rows, with or without a key.
    if let Some(dialect) = dialect {
        data_grid::set_insert_into(
            grid,
            Some(data_grid::InsertInto {
                dialect,
                table: schema.table.clone(),
                columns: schema.columns.clone(),
            }),
            cx,
        );
    }
    let Some(key) = RowKey::for_table(schema).columns().map(<[String]>::to_vec) else {
        return;
    };
    let shown: Vec<String> = grid
        .read(cx)
        .delegate()
        .data()
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect();
    let Some(positions) = key
        .iter()
        .map(|k| shown.iter().position(|n| n == k))
        .collect::<Option<Vec<usize>>>()
    else {
        return;
    };
    let columns = shown.iter().map(|n| schema.column(n).cloned()).collect();
    data_grid::set_editable(grid, dialect, columns, positions, cx);
}

pub(super) fn watch(
    grid: &Entity<TableState<DataGrid>>,
    cx: &mut Context<WorkspaceWindow>,
) -> Subscription {
    // The row detail follows the selection; the revision table, the
    // toolbar and the title block follow the pending lines.
    cx.observe(grid, |this, grid, cx| {
        if this.detail {
            this.refresh_referenced(cx);
        }
        if this.detail || grid.read(cx).delegate().is_editable() {
            cx.notify();
        }
    })
}

/// The filters applied in a table tab (none before its bar is made).
pub(super) fn applied(tv: &TableView, cx: &App) -> rt_sql::filter::Filters {
    tv.bar
        .as_ref()
        .map(|b| b.read(cx).applied().clone())
        .unwrap_or_default()
}

/// "Sorted by total ↓, id ↑" for the filter bar's chips line.
pub(super) fn sorted_text(sort: &[SortKey]) -> Option<String> {
    (!sort.is_empty()).then(|| {
        let keys: Vec<String> = sort
            .iter()
            .map(|k| format!("{} {}", k.column, if k.descending { "↓" } else { "↑" }))
            .collect();
        format!("Sorted by {}", keys.join(", "))
    })
}

pub(super) fn over_grid(tv: &TableView, filters: &rt_sql::filter::Filters) -> Option<Over> {
    let none = tv.pager.rows == Some(0) && tv.pager.page == 0 && !tv.loading && tv.failed.is_none();
    match (none, filters.is_active()) {
        (false, _) => None,
        (true, true) => Some(Over::NoMatch),
        (true, false) => Some(Over::Empty),
    }
}

/// The empty state of an empty table.
fn empty_table(name: &str, p: &Palette) -> AnyElement {
    div()
        .absolute()
        .top(px(metrics::GRID_HEADER))
        .bottom_0()
        .left_0()
        .right_0()
        .bg(color(p.panel))
        .flex()
        .flex_col()
        .justify_center()
        .child(
            empty_state("No rows", format!("{name} is empty."), p).max_w(px(metrics::EMPTY_WIDE)),
        )
        .into_any_element()
}

/// The empty state when no rows match: the count, the filters
/// restated, Edit filters and Clear filters.
fn no_rows_match(filters: &rt_sql::filter::Filters, p: &Palette) -> AnyElement {
    let active: Vec<String> = filters
        .active()
        .map(|f| {
            let v = match f.op.arity() {
                rt_sql::filter::Arity::None => String::new(),
                rt_sql::filter::Arity::Two => format!(" {}", f.values.join(" and ")),
                _ => format!(" {}", crate::model::text::short(&f.values.join(", "))),
            };
            format!("{} {}{v}", f.column, f.op.label())
        })
        .collect();
    let n = active.len();
    let (title, detail) = match &filters.raw {
        Some(raw) => (
            "No rows match the condition".to_string(),
            format!("WHERE {}", filter_bar::short_raw(raw.text())),
        ),
        None => (
            format!(
                "No rows match {}",
                crate::model::text::plural(n as u64, "filter")
            ),
            active.join(if filters.any { " or " } else { " and " }),
        ),
    };
    div()
        .absolute()
        .top(px(metrics::GRID_HEADER))
        .bottom_0()
        .left_0()
        .right_0()
        .bg(color(p.panel))
        .flex()
        .flex_col()
        .justify_center()
        .child(
            empty_state(title, detail, p)
                .max_w(px(metrics::EMPTY_WIDE))
                .child(
                    div()
                        .mt(px(metrics::SPACE[4]))
                        .flex()
                        .gap(px(metrics::SPACE[1]))
                        .child(button(
                            "edit-filters",
                            "Edit filters",
                            None,
                            ButtonKind::Normal,
                            Box::new(ShowFilters),
                            p,
                        ))
                        .child(button(
                            "clear-filters-empty",
                            "Clear filters",
                            None,
                            ButtonKind::Normal,
                            Box::new(ClearFilters),
                            p,
                        )),
                ),
        )
        .into_any_element()
}

/// The bar under a table tab: 34px of
/// `ground` with a `rule` top edge.
pub(super) fn bottom_bar(p: &Palette) -> Div {
    div()
        .flex_none()
        .h(px(metrics::PAGER))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[1]))
        .px(px(metrics::SPACE[3]))
        .bg(color(p.ground))
        .border_t_1()
        .border_color(color(p.rule))
        .text_color(color(p.muted))
}

/// Data | Structure.
pub(super) fn view_toggle(structure: bool, p: &Palette) -> Div {
    crate::components::segmented(
        "view-toggle",
        vec![
            (
                "Data",
                !structure,
                Some(Box::new(ShowData) as Box<dyn Action>),
            ),
            ("Structure", structure, Some(Box::new(ShowStructure))),
        ],
        p,
    )
}
