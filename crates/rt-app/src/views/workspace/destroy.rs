//! Truncate and drop: sending them through the safety gate and
//! what follows once they ran.

use super::*;

impl WorkspaceWindow {
    pub(super) fn truncate_table(
        &mut self,
        _: &TruncateTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.destroy(Destroy::Truncate, window, cx);
    }

    pub(super) fn drop_object(
        &mut self,
        _: &DropObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.destroy(Destroy::Drop, window, cx);
    }

    /// Truncate or drop the sidebar's selected object: its pending
    /// lines are asked about first; then the service asks (the SQL preview
    /// sheet, or refuses under Read only). After a drop its tabs close
    /// and the sidebar reads the catalog again; after a truncate its page
    /// is read again.
    pub fn destroy(&mut self, op: Destroy, window: &mut Window, cx: &mut Context<Self>) {
        let Some(o) = self.selected_object().cloned() else {
            return;
        };
        let kind = match (o.kind, op) {
            (rt_core::ObjectKind::Table, _) => TableKind::Table,
            (rt_core::ObjectKind::View, Destroy::Drop) => TableKind::View,
            (rt_core::ObjectKind::MaterializedView, Destroy::Drop) => TableKind::MaterializedView,
            _ => return,
        };
        let Some(c) = self.ws.current() else { return };
        let State::Connected { handle, .. } = c.state else {
            return;
        };
        let (id, connection) = (c.cfg.id, c.cfg.name.clone());
        let table = c.object_ref(o.schema.as_deref(), &o.name);
        let key = c.object_key(o.schema.as_deref(), &o.name);
        let again = op;
        if !self.go_on(
            Some(key.clone()),
            move |w, window, cx| w.destroy(again, window, cx),
            None,
            window,
            cx,
        ) {
            return;
        }
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let job = b.service.destroy(handle, table, kind, op);
        let events = b.watch(job);
        cx.spawn_in(window, async move |this, cx| {
            let result = fetch_events(&events, false, |e| {
                if let EventKind::ConfirmRequired {
                    statements, typed, ..
                } = e
                {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.ask(job, statements, typed, None, window, cx)
                    });
                }
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.asked_job_ended(job, window, cx);
                match result {
                    Ok(_) => this.destroyed(id, &o, &key, op, window, cx),
                    Err(DbError::Cancelled) => {}
                    Err(error) => {
                        let what = match op {
                            Destroy::Truncate => "truncate",
                            Destroy::Drop => "drop",
                        };
                        let failure = Failure::new(
                            format!("Couldn't {what} {}", o.name),
                            connection,
                            error,
                            cx,
                        );
                        this.raise_failure(failure, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// After a truncate or drop of `o` (`key` its table page).
    pub(super) fn destroyed(
        &mut self,
        id: ConnectionId,
        o: &DbObject,
        key: &str,
        op: Destroy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match op {
            Destroy::Truncate => {
                if self.tables.contains_key(key) {
                    self.load_page(key, 0, window, cx);
                }
            }
            Destroy::Drop => {
                let closed = match self.ws.find(id) {
                    Some(i) => {
                        self.ws.connections[i].close_object_tabs(o.schema.as_deref(), &o.name)
                    }
                    None => workspace::Closed::default(),
                };
                self.tables.remove(key);
                self.structures.remove(key);
                self.close(closed, cx);
                self.load_catalog(id, cx);
            }
        }
    }
}
