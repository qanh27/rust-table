//! Saving and restoring the window's session and SQL text.

use super::*;

impl WorkspaceWindow {
    /// Reopens the connection's saved SQL tabs, after its other tabs.
    pub(super) fn restore_sql(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        if !self.sql_restored.insert(id) {
            return;
        }
        let Some(i) = self.ws.find(id) else { return };
        let saved = cx
            .try_global::<crate::storage::store::Store>()
            .and_then(|s| s.load_state().ok())
            .map(|l| l.value.sql_tabs(id).to_vec())
            .unwrap_or_default();
        let c = &mut self.ws.connections[i];
        for s in saved {
            if c.tabs.iter().any(|t| t.name == s.name) {
                continue;
            }
            self.sql_text.insert(sql_key(id, &s.name), s.text);
            c.tabs.push(ObjectTab::new(ObjectKind::Sql, None, s.name));
        }
    }

    /// Reopens a saved connection tab: it
    /// connects, then gets its tabs back.
    pub fn restore(
        &mut self,
        mut cfg: ConnectionConfig,
        saved: crate::storage::store::SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if saved.database.is_some() {
            cfg.database = saved.database.clone();
        }
        self.waiting.insert(cfg.id, saved);
        self.connect(cfg, window, cx);
    }

    /// Brings the connection's tab forward, if it is open.
    pub fn show_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        if let Some(i) = self.ws.find(id) {
            self.ws.active = Some(i);
            cx.notify();
        }
    }

    /// The session changed (tabs, the window's bounds): written shortly,
    /// once, rather than on every frame of a resize.
    pub(super) fn remember_session(&mut self, cx: &mut Context<Self>) {
        let session = crate::storage::store::Session {
            bounds: self.bounds,
            panes: self.panes,
            ..self.ws.session(&self.waiting)
        };
        if self.session.as_ref() == Some(&session) {
            return;
        }
        self.session = Some(session);
        self._session_save = Some(cx.spawn(async |this, cx| {
            cx.background_executor().timer(SQL_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.write_session(cx));
        }));
    }

    /// Writes now what a debounced write still to come would lose (the
    /// window closing, the app quitting).
    pub(super) fn flush(&mut self, cx: &mut Context<Self>) {
        if self._sql_save.is_some() {
            self.save_sql(cx);
        }
        self.write_session(cx);
    }

    pub(super) fn write_session(&mut self, cx: &mut Context<Self>) {
        if self._session_save.take().is_none() {
            return;
        }
        let (Some(store), Some(session)) = (
            cx.try_global::<crate::storage::store::Store>().cloned(),
            self.session.clone(),
        ) else {
            return;
        };
        let saved = store.load_state().and_then(|l| {
            let mut state = l.value;
            state.session = session;
            store.save_state(&state)
        });
        if let Err(e) = saved {
            tracing::warn!("session not saved: {e:#}");
        }
    }

    /// Writes each restored connection's SQL tabs to `state.json`.
    pub(super) fn save_sql(&mut self, cx: &mut Context<Self>) {
        self._sql_save = None;
        let Some(store) = cx.try_global::<crate::storage::store::Store>().cloned() else {
            return;
        };
        let tabs: Vec<_> = self
            .ws
            .connections
            .iter()
            .filter(|c| self.sql_restored.contains(&c.cfg.id))
            .map(|c| {
                let saved = c
                    .tabs
                    .iter()
                    .filter(|t| t.kind == ObjectKind::Sql)
                    .map(|t| {
                        let key = sql_key(c.cfg.id, &t.name);
                        let text = match self.editors.get(&key) {
                            Some(e) => e.editor.read(cx).value().to_string(),
                            None => self.sql_text.get(&key).cloned().unwrap_or_default(),
                        };
                        crate::storage::store::SavedSql {
                            name: t.name.clone(),
                            text,
                        }
                    })
                    .collect();
                (c.cfg.id, saved)
            })
            .collect();
        let saved = store.load_state().and_then(|l| {
            let mut state = l.value;
            for (id, saved) in tabs {
                state.set_sql_tabs(id, saved);
            }
            store.save_state(&state)
        });
        if let Err(e) = saved {
            tracing::warn!("SQL tabs not saved: {e:#}");
        }
    }
}
