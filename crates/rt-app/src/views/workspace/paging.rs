//! A table's pages: moving between them, reloading, counting rows, the pager bar.

use super::*;

impl WorkspaceWindow {
    /// The page field's ↵: the page typed, within the known pages.
    pub fn jump_to_page(
        &mut self,
        key: &str,
        typed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self.tables.get(key).and_then(|tv| tv.pager.jump(typed)) {
            let again = (key.to_string(), typed.to_string());
            if !self.go_on(
                Some(key.to_string()),
                move |w, window, cx| w.jump_to_page(&again.0, &again.1, window, cx),
                None,
                window,
                cx,
            ) {
                return;
            }
            self.load_page(key, page, window, cx);
        }
    }

    /// The active table tab: its key, pager and the rows shown (tests).
    /// The active table tab's first page being read, without asking the
    /// server (snapshots).
    pub fn page_loading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let mut tv = self.table_view(
            &key,
            Pager::new(None, crate::storage::settings::current(cx).page_size),
            window,
            cx,
        );
        tv.loading = true;
        self.tables.insert(key, tv);
        cx.notify();
    }

    /// The active table tab's first page failed with `e`, without asking
    /// the server (snapshots).
    pub fn fail_page(&mut self, e: DbError, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let mut tv = self.table_view(
            &key,
            Pager::new(None, crate::storage::settings::current(cx).page_size),
            window,
            cx,
        );
        tv.failed = Some(e);
        self.tables.insert(key, tv);
        cx.notify();
    }

    /// What the active table tab shows instead of rows (tests): the failed
    /// load's class, "No rows", or "No rows match …".
    pub fn table_note(&self, cx: &App) -> Option<String> {
        let tv = self.tables.get(&self.browsing_key()?)?;
        if let Some(e) = &tv.failed {
            return Some(match connect_result::failed(e) {
                connect_result::Note::Failed { title, .. } => title,
                connect_result::Note::Ok(t) => t,
            });
        }
        match over_grid(tv, &applied(tv, cx))? {
            Over::Empty => Some("No rows".into()),
            Over::NoMatch => Some("No rows match".into()),
        }
    }

    pub fn table_page(&self, cx: &App) -> Option<(String, Pager, Option<GridData>)> {
        let key = self.browsing_key()?;
        let tv = self.tables.get(&key)?;
        let data = tv
            .grid
            .as_ref()
            .map(|g| g.read(cx).delegate().data().clone());
        Some((key, tv.pager.clone(), data))
    }

    pub(super) fn next_page(&mut self, _: &NextPage, window: &mut Window, cx: &mut Context<Self>) {
        self.step_page(true, window, cx);
    }

    pub(super) fn previous_page(
        &mut self,
        _: &PreviousPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_page(false, window, cx);
    }

    pub(super) fn step_page(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let Some(p) = self.tables.get(&key).map(|tv| &tv.pager) else {
            return;
        };
        let page = match next {
            true if p.can_next() => p.page + 1,
            false if p.can_previous() => p.page - 1,
            _ => return,
        };
        if !self.go_on(
            Some(key.clone()),
            move |w, window, cx| w.step_page(next, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        self.load_page(&key, page, window, cx);
    }

    pub(super) fn reload_page(
        &mut self,
        _: &ReloadPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.structure_key() {
            self.structures.remove(&key);
            cx.notify();
            return;
        }
        let Some(key) = self.browsing_key() else {
            return;
        };
        let page = self.tables.get(&key).map_or(0, |tv| tv.pager.page);
        if !self.go_on(
            Some(key.clone()),
            |w, window, cx| w.reload_page(&ReloadPage, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        self.load_page(&key, page, window, cx);
    }

    pub(super) fn count_rows(
        &mut self,
        _: &CountRows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.browsing_key() else {
            return;
        };
        let Some(c) = self.ws.current() else { return };
        let Some(t) = c.browsing() else {
            return;
        };
        let table = c.table_ref(t);
        let Some(tv) = self.tables.get_mut(&key) else {
            return;
        };
        let read = rt_service::Read::Count {
            table,
            filters: applied(tv, cx),
        };
        if tv.pager.count == Count::Counting {
            return;
        }
        tv.pager.count = Count::Counting;
        self.read(read, window, cx, move |this, result, _, _, _| {
            // Text from SQL, a number from MongoDB's `count`.
            let n = result
                .ok()
                .and_then(|f| f.rows().first()?.first()?.grid_text()?.parse().ok());
            if let Some(tv) = this.tables.get_mut(&key) {
                // A failed count shows in the title block; the button stays.
                tv.pager.count = n.map_or(Count::Unknown, Count::Known);
            }
        });
    }

    /// The pager row under the grid.
    pub(super) fn pager_bar(&self, tv: &TableView, p: &Palette) -> impl IntoElement {
        let pager = &tv.pager;
        let nav = |id: &'static str, icon: IconName, on: bool, action: Box<dyn Action>| {
            if on {
                button(id, "", Some(icon), ButtonKind::Ghost, action, p)
            } else {
                button_off(id, "", Some(icon), ButtonKind::Ghost, p)
            }
        };
        bottom_bar(p)
            .child(view_toggle(false, p))
            .child(div().w(px(metrics::SPACE[2])))
            .child(pager.text())
            .child(match pager.count {
                Count::Counting => div()
                    .px(px(metrics::SPACE[3]))
                    .text_color(color(p.faint))
                    .child("Counting…")
                    .into_any_element(),
                Count::Unknown if pager.rows.is_some_and(|n| n > 0 || pager.page > 0) => button(
                    "count-rows",
                    "Count",
                    None,
                    ButtonKind::Ghost,
                    Box::new(CountRows),
                    p,
                )
                .into_any_element(),
                _ => div().into_any_element(),
            })
            .child(div().flex_1())
            .child(nav(
                "previous-page",
                IconName::ChevronLeft,
                pager.can_previous(),
                Box::new(PreviousPage),
            ))
            .child("Page")
            .child(
                div()
                    .w(px(metrics::PAGE_FIELD))
                    .child(Input::new(&tv.page_field).with_size(Size::Small)),
            )
            .children(
                pager
                    .pages()
                    .map(|n| format!("of {}", crate::model::text::thousands(n))),
            )
            .child(nav(
                "next-page",
                IconName::ChevronRight,
                pager.can_next(),
                Box::new(NextPage),
            ))
    }
}
