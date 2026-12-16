//! A table's filter bar and sort.

use super::*;

impl WorkspaceWindow {
    /// The active table tab's filter bar, made on first use.
    pub(super) fn bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FilterBar>> {
        let key = self.browsing_key()?;
        let (dialect, table) = {
            let c = self.ws.current()?;
            let (Some(t), Some(d)) = (c.browsing(), c.dialect()) else {
                return None;
            };
            (d, c.table_ref(t))
        };
        let tv = self.tables.get_mut(&key)?;
        if let Some(b) = &tv.bar {
            return Some(b.clone());
        }
        let columns = tv.columns.clone();
        let sorted = sorted_text(&tv.sort);
        let bar = cx.new(|_| {
            let mut b = FilterBar::new(columns, dialect, table);
            b.set_sorted(sorted);
            b
        });
        let events = cx.subscribe_in(
            &bar,
            window,
            move |this, _, Applied(filters), window, cx| {
                this.filters_applied(&key, filters, window, cx)
            },
        );
        tv.bar = Some(bar.clone());
        tv._bar_events = Some(events);
        Some(bar)
    }

    /// New filters: page 1, no estimate while filtered, count unknown.
    pub(super) fn filters_applied(
        &mut self,
        key: &str,
        filters: &rt_sql::filter::Filters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let back = self.tables.get(key).map(|tv| tv.filters.clone());
        let again = (key.to_string(), filters.clone());
        let undo = {
            let key = key.to_string();
            move |w: &mut WorkspaceWindow, _: &mut Window, cx: &mut Context<WorkspaceWindow>| {
                if let (Some(back), Some(bar)) =
                    (back, w.tables.get(&key).and_then(|tv| tv.bar.clone()))
                {
                    bar.update(cx, |b, cx| b.set_applied(back, cx));
                }
            }
        };
        if !self.go_on(
            Some(key.to_string()),
            move |w, window, cx| w.filters_applied(&again.0, &again.1, window, cx),
            Some(Box::new(undo)),
            window,
            cx,
        ) {
            return;
        }
        let Some(tv) = self.tables.get_mut(key) else {
            return;
        };
        tv.filters = filters.clone();
        tv.pager.count = Count::Unknown;
        tv.pager.estimate = if filters.is_active() {
            None
        } else {
            tv.estimate
        };
        self.load_page(key, 0, window, cx);
    }

    pub(super) fn show_filters(
        &mut self,
        _: &ShowFilters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| b.open_editor(window, cx));
            cx.notify();
        }
    }

    pub(super) fn close_filters(
        &mut self,
        _: &CloseFilters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bar) = self.bar(window, cx) else {
            return;
        };
        bar.update(cx, |b, cx| b.close_editor(cx));
        let grid = self
            .browsing_key()
            .and_then(|k| self.tables.get(&k)?.grid.clone());
        if let Some(g) = grid {
            data_grid::focus(&g, window, cx);
        }
        cx.notify();
    }

    pub(super) fn add_filter(
        &mut self,
        _: &AddFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| {
                b.add_line(window, cx);
                b.open_editor(window, cx);
            });
            cx.notify();
        }
    }

    pub(super) fn apply_filters(
        &mut self,
        _: &ApplyFilters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| b.apply(cx));
        }
    }

    pub(super) fn clear_filters(
        &mut self,
        _: &ClearFilters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| b.clear(cx));
            cx.notify();
        }
    }

    pub(super) fn toggle_raw_filter(
        &mut self,
        _: &ToggleRawFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| b.toggle_raw(window, cx));
            cx.notify();
        }
    }

    pub(super) fn remove_filter(
        &mut self,
        a: &RemoveFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bar) = self.bar(window, cx) else {
            return;
        };
        // The last line gone: the bar closes, as Esc does, rather than stay
        // empty with no controls and its focused field gone.
        if bar.update(cx, |b, cx| b.remove_line(a.line, cx)) {
            self.close_filters(&CloseFilters, window, cx);
        }
    }

    /// A cell's quick filter: its column = its value (or is NULL), applied.
    pub(super) fn filter_by_cell(
        &mut self,
        a: &FilterByCell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let picked = self.tables.get(&key).and_then(|tv| {
            let data = tv.grid.as_ref()?.read(cx).delegate().data();
            let name = data.columns.get(a.column)?.name.clone();
            match data.rows.get(a.row)?.get(a.column)? {
                Value::Null => Some((name, None)),
                Value::Text(t) => Some((name, Some(t.to_string()))),
                _ => None,
            }
        });
        let Some((name, value)) = picked else {
            return;
        };
        if let Some(bar) = self.bar(window, cx) {
            bar.update(cx, |b, cx| b.quick(&name, value.as_deref(), window, cx));
            cx.notify();
        }
    }

    /// A foreign-key cell's link: the referenced table's tab, filtered to
    /// the row the cell's key points at. Nothing when a part of the key is
    /// NULL or the table is in another database.
    pub(super) fn follow_key(
        &mut self,
        a: &FollowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let Some(c) = self.ws.current() else { return };
        let Some(here) = c.browsing().map(|t| c.table_ref(t)) else {
            return;
        };
        let picked = self.tables.get(&key).and_then(|tv| {
            let schema = tv.schema.as_ref()?;
            let data = tv.grid.as_ref()?.read(cx).delegate().data();
            let name = &data.columns.get(a.column)?.name;
            let row = data.rows.get(a.row)?;
            let fk = schema
                .foreign_keys
                .iter()
                .find(|f| f.columns.contains(name))?;
            let values = fk
                .columns
                .iter()
                .zip(&fk.referenced_columns)
                .map(|(column, referenced)| {
                    let i = data.columns.iter().position(|c| c.name == *column)?;
                    match row.get(i)? {
                        Value::Text(t) => Some((referenced.clone(), t.to_string())),
                        _ => None,
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            Some((fk.references.clone(), values))
        });
        let Some((target, values)) = picked else {
            return;
        };
        if target.database.is_some() && target.database != here.database {
            return;
        }
        self.open_followed(&target, values, window, cx);
    }

    /// `target`'s tab, opened (or brought forward) and filtered to the rows
    /// whose columns hold `values`.
    pub(super) fn open_followed(
        &mut self,
        target: &rt_core::TableRef,
        values: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ws.open_tab(crate::model::workspace::ObjectTab::new(
            ObjectKind::Table,
            target.schema.clone(),
            target.name.as_str(),
        ));
        let Some(key) = self.browsing_key() else {
            return;
        };
        // Open already, with its columns: filtered now. Else when its
        // structure is read (`load_page`).
        let ready = self
            .tables
            .get(&key)
            .is_some_and(|tv| !tv.columns.is_empty());
        if ready {
            let _ = self.apply_follow(&key, &values, window, cx);
        } else {
            self.follows.insert(key, values);
        }
        cx.notify();
    }

    /// The tab `key`'s bar set to a followed key's row and applied (which
    /// loads its first page); false when it couldn't be.
    pub(super) fn apply_follow(
        &mut self,
        key: &str,
        values: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.browsing_key().as_deref() != Some(key) {
            return false;
        }
        let Some(bar) = self.bar(window, cx) else {
            return false;
        };
        let pairs: Vec<(&str, &str)> = values
            .iter()
            .map(|(c, v)| (c.as_str(), v.as_str()))
            .collect();
        bar.update(cx, |b, cx| b.follow(&pairs, window, cx))
    }

    /// The active table tab's filters as its rows were read with them: each
    /// line's column and first value (tests).
    pub fn browsing_filters(&self) -> Vec<(String, String)> {
        self.browsing_key()
            .and_then(|k| self.tables.get(&k))
            .map(|tv| {
                tv.filters
                    .items
                    .iter()
                    .map(|f| {
                        (
                            f.column.clone(),
                            f.values.first().cloned().unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The active table tab's filter bar (tests).
    pub fn filter_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FilterBar>> {
        self.bar(window, cx)
    }

    /// A header click: the new sort, from page 1.
    pub(super) fn sort_column(
        &mut self,
        a: &SortColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let Some(tv) = self.tables.get_mut(&key) else {
            return;
        };
        let name = tv.grid.as_ref().and_then(|g| {
            let columns = &g.read(cx).delegate().data().columns;
            columns.get(a.column).map(|c| c.name.clone())
        });
        let Some(name) = name else { return };
        let again = a.clone();
        if !self.go_on(
            Some(key.clone()),
            move |w, window, cx| w.sort_column(&again, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        let Some(tv) = self.tables.get_mut(&key) else {
            return;
        };
        crate::model::grid::click_sort(&mut tv.sort, &name, a.add);
        self.load_page(&key, 0, window, cx);
    }
}
